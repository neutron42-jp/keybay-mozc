use std::collections::HashMap;
use std::sync::Mutex;

use anyhow::Result;
use crate::types::{
    Candidate, CandidatePagingInfo, DeletionRange, InputMode, Intent, PreeditBuffer, RawKeyEvent,
    Segment, SessionIntentOutcome, SessionPhase, SessionState, StyledSpan, TranslitTarget,
};
use tracing::{debug, warn};

use crate::config::MozcRequestPrefs;
use crate::ipc::MozcIpcClient;
use crate::proto::mozc::commands;

#[derive(Debug, Clone)]
struct CachedSession {
    mozc_id: u64,
    last_active_mode: commands::CompositionMode,
    last_candidate_ids: Vec<i32>,
}

/// Manages per-`InputContext` sessions against `mozc_server` over IPC.
pub struct MozcSessionPool {
    client: MozcIpcClient,
    sessions: Mutex<HashMap<u64, CachedSession>>,
    request_prefs: Mutex<MozcRequestPrefs>,
}

impl MozcSessionPool {
    pub fn new(client: MozcIpcClient) -> Self {
        Self {
            client,
            sessions: Mutex::new(HashMap::new()),
            request_prefs: Mutex::new(MozcRequestPrefs::default()),
        }
    }

    pub fn client(&self) -> &MozcIpcClient {
        &self.client
    }

    pub fn set_page_size(&self, page_size: u32) {
        self.request_prefs.lock().expect("request_prefs lock").page_size = page_size.clamp(1, 9);
    }

    pub fn set_request_prefs(&self, prefs: MozcRequestPrefs) {
        *self.request_prefs.lock().expect("request_prefs lock") = prefs;
    }

    fn ensure_mozc_session(&self, session_id: u64) -> Result<CachedSession> {
        if let Some(existing) = self
            .sessions
            .lock()
            .expect("mozc sessions lock")
            .get(&session_id)
            .cloned()
        {
            return Ok(existing);
        }

        let input = commands::Input {
            r#type: commands::input::CommandType::CreateSession as i32,
            ..Default::default()
        };
        let out = self.client.call(&input)?;
        let mozc_id = out
            .id
            .ok_or_else(|| anyhow::anyhow!("mozc CREATE_SESSION returned no session id"))?;

        let prefs = self.request_prefs.lock().expect("request_prefs lock").clone();
        let req_input = commands::Input {
            r#type: commands::input::CommandType::SetRequest as i32,
            id: Some(mozc_id),
            request: Some(build_request(&prefs)),
            ..Default::default()
        };
        let _ = self.client.call(&req_input);

        // Initialize to Hiragana mode so session is ready for IME On/Off control.
        let init_cmd = commands::Input {
            r#type: commands::input::CommandType::SendCommand as i32,
            id: Some(mozc_id),
            command: Some(commands::SessionCommand {
                r#type: commands::session_command::CommandType::SwitchCompositionMode as i32,
                composition_mode: Some(commands::CompositionMode::Hiragana as i32),
                ..Default::default()
            }),
            ..Default::default()
        };
        let _ = self.client.call(&init_cmd);

        let cached = CachedSession {
            mozc_id,
            last_active_mode: commands::CompositionMode::Hiragana,
            last_candidate_ids: Vec::new(),
        };
        self.sessions
            .lock()
            .expect("mozc sessions lock")
            .insert(session_id, cached.clone());
        Ok(cached)
    }

    fn send_with_recreate(
        &self,
        session_id: u64,
        mut make_input: impl FnMut(&CachedSession) -> commands::Input,
    ) -> Result<commands::Output> {
        let cached = self.ensure_mozc_session(session_id)?;
        let input = make_input(&cached);
        let out = self.client.call(&input)?;
        if out.error_code == Some(commands::output::ErrorCode::SessionFailure as i32) {
            debug!(session_id, "mozc session expired; recreating");
            self.sessions
                .lock()
                .expect("mozc sessions lock")
                .remove(&session_id);
            let recreated = self.ensure_mozc_session(session_id)?;
            let retry_input = make_input(&recreated);
            return self.client.call(&retry_input);
        }
        Ok(out)
    }

    pub fn close_session(&self, session_id: u64) {
        let removed = self
            .sessions
            .lock()
            .expect("mozc sessions lock")
            .remove(&session_id);
        if let Some(sess) = removed {
            let input = commands::Input {
                r#type: commands::input::CommandType::DeleteSession as i32,
                id: Some(sess.mozc_id),
                ..Default::default()
            };
            let _ = self.client.call(&input);
        }
    }

    pub fn reset_session(&self, session_id: u64) -> Result<()> {
        let Some(sess) = self
            .sessions
            .lock()
            .expect("mozc sessions lock")
            .get(&session_id)
            .cloned()
        else {
            return Ok(());
        };
        let input = commands::Input {
            r#type: commands::input::CommandType::SendCommand as i32,
            id: Some(sess.mozc_id),
            command: Some(commands::SessionCommand {
                r#type: commands::session_command::CommandType::Revert as i32,
                ..Default::default()
            }),
            ..Default::default()
        };
        let _ = self.client.call(&input)?;
        Ok(())
    }

    pub fn handle_intent(
        &self,
        session_id: u64,
        state: &mut SessionState,
        intent: &Intent,
    ) -> Result<SessionIntentOutcome> {
        if matches!(intent, Intent::NoOp) {
            return Ok(SessionIntentOutcome {
                consumed: true,
                commit_text: None,
                deletion_range: None,
            });
        }
        if let Intent::SetCustomState { data } = intent {
            if let (Some(dst), Some(src)) = (state.custom_data.as_object_mut(), data.as_object()) {
                for (k, v) in src {
                    dst.insert(k.clone(), v.clone());
                }
            } else {
                state.custom_data = data.clone();
            }
            return Ok(SessionIntentOutcome {
                consumed: true,
                commit_text: None,
                deletion_range: None,
            });
        }
        if let Intent::CommitText { text } = intent {
            state.epoch += 1;
            return Ok(SessionIntentOutcome {
                consumed: true,
                commit_text: Some(text.clone()),
                deletion_range: None,
            });
        }

        // Special handling for multi-step cursor movement if |delta| > 1
        if let Intent::MoveCursor { delta } = intent {
            let steps = delta.unsigned_abs().max(1);
            let special = if *delta < 0 {
                commands::key_event::SpecialKey::Left
            } else {
                commands::key_event::SpecialKey::Right
            };
            let mut last_outcome = SessionIntentOutcome::default();
            for _ in 0..steps {
                let out = self.send_key_to_mozc(
                    session_id,
                    state,
                    commands::KeyEvent {
                        special_key: Some(special as i32),
                        ..Default::default()
                    },
                )?;
                last_outcome = self.apply_output(session_id, state, out)?;
            }
            return Ok(last_outcome);
        }

        if let Intent::ResizeSegment { delta } = intent {
            let steps = delta.unsigned_abs().max(1);
            let special = if *delta < 0 {
                commands::key_event::SpecialKey::Left
            } else {
                commands::key_event::SpecialKey::Right
            };
            let mut last_outcome = SessionIntentOutcome::default();
            for _ in 0..steps {
                let out = self.send_key_to_mozc(
                    session_id,
                    state,
                    commands::KeyEvent {
                        special_key: Some(special as i32),
                        modifier_keys: vec![commands::key_event::ModifierKey::Shift as i32],
                        ..Default::default()
                    },
                )?;
                last_outcome = self.apply_output(session_id, state, out)?;
            }
            return Ok(last_outcome);
        }

        if let Intent::MoveSegment { delta } = intent {
            let steps = delta.unsigned_abs().max(1);
            let special = if *delta < 0 {
                commands::key_event::SpecialKey::Left
            } else {
                commands::key_event::SpecialKey::Right
            };
            let mut last_outcome = SessionIntentOutcome::default();
            for _ in 0..steps {
                let out = self.send_key_to_mozc(
                    session_id,
                    state,
                    commands::KeyEvent {
                        special_key: Some(special as i32),
                        ..Default::default()
                    },
                )?;
                last_outcome = self.apply_output(session_id, state, out)?;
            }
            return Ok(last_outcome);
        }

        let cached = self.ensure_mozc_session(session_id)?;
        let out = match intent {
            Intent::ImeOn => self.send_command_to_mozc(
                session_id,
                commands::SessionCommand {
                    r#type: commands::session_command::CommandType::TurnOnIme as i32,
                    composition_mode: Some(cached.last_active_mode as i32),
                    ..Default::default()
                },
            )?,
            Intent::ImeOff => self.send_command_to_mozc(
                session_id,
                commands::SessionCommand {
                    r#type: commands::session_command::CommandType::TurnOffIme as i32,
                    composition_mode: Some(cached.last_active_mode as i32),
                    ..Default::default()
                },
            )?,
            Intent::ImeToggle => {
                if state.mode == InputMode::Direct {
                    self.send_command_to_mozc(
                        session_id,
                        commands::SessionCommand {
                            r#type: commands::session_command::CommandType::TurnOnIme as i32,
                            composition_mode: Some(cached.last_active_mode as i32),
                            ..Default::default()
                        },
                    )?
                } else {
                    self.send_command_to_mozc(
                        session_id,
                        commands::SessionCommand {
                            r#type: commands::session_command::CommandType::TurnOffIme as i32,
                            composition_mode: Some(cached.last_active_mode as i32),
                            ..Default::default()
                        },
                    )?
                }
            }
            Intent::SetMode { mode } => {
                if *mode == InputMode::Direct {
                    self.send_command_to_mozc(
                        session_id,
                        commands::SessionCommand {
                            r#type: commands::session_command::CommandType::TurnOffIme as i32,
                            composition_mode: Some(cached.last_active_mode as i32),
                            ..Default::default()
                        },
                    )?
                } else {
                    self.send_command_to_mozc(
                        session_id,
                        commands::SessionCommand {
                            r#type: commands::session_command::CommandType::SwitchCompositionMode
                                as i32,
                            composition_mode: Some(to_mozc_mode(mode) as i32),
                            ..Default::default()
                        },
                    )?
                }
            }
            Intent::InputChar { text } => {
                let kev = char_to_mozc_key(text);
                self.send_key_to_mozc(session_id, state, kev)?
            }
            Intent::RawKey { key } => {
                if let Some(kev) = raw_key_to_mozc(key) {
                    self.send_key_to_mozc(session_id, state, kev)?
                } else {
                    return Ok(SessionIntentOutcome {
                        consumed: false,
                        commit_text: None,
                        deletion_range: None,
                    });
                }
            }
            Intent::InsertSpace { halfwidth } => {
                let mods = if *halfwidth {
                    vec![commands::key_event::ModifierKey::Ctrl as i32]
                } else {
                    Vec::new()
                };
                self.send_key_to_mozc(
                    session_id,
                    state,
                    commands::KeyEvent {
                        special_key: Some(commands::key_event::SpecialKey::Space as i32),
                        modifier_keys: mods,
                        ..Default::default()
                    },
                )?
            }
            Intent::Backspace => self.send_key_to_mozc(
                session_id,
                state,
                commands::KeyEvent {
                    special_key: Some(commands::key_event::SpecialKey::Backspace as i32),
                    ..Default::default()
                },
            )?,
            Intent::Delete => self.send_key_to_mozc(
                session_id,
                state,
                commands::KeyEvent {
                    special_key: Some(commands::key_event::SpecialKey::Del as i32),
                    ..Default::default()
                },
            )?,
            Intent::CursorHome | Intent::FocusFirstSegment => self.send_key_to_mozc(
                session_id,
                state,
                commands::KeyEvent {
                    special_key: Some(commands::key_event::SpecialKey::Home as i32),
                    ..Default::default()
                },
            )?,
            Intent::CursorEnd | Intent::FocusLastSegment => self.send_key_to_mozc(
                session_id,
                state,
                commands::KeyEvent {
                    special_key: Some(commands::key_event::SpecialKey::End as i32),
                    ..Default::default()
                },
            )?,
            Intent::StartConvert => self.send_key_to_mozc(
                session_id,
                state,
                commands::KeyEvent {
                    special_key: Some(commands::key_event::SpecialKey::Space as i32),
                    ..Default::default()
                },
            )?,
            Intent::PredictAndConvert => self.send_key_to_mozc(
                session_id,
                state,
                commands::KeyEvent {
                    special_key: Some(commands::key_event::SpecialKey::Tab as i32),
                    ..Default::default()
                },
            )?,
            Intent::NextCandidate => self.send_key_to_mozc(
                session_id,
                state,
                commands::KeyEvent {
                    special_key: Some(commands::key_event::SpecialKey::Down as i32),
                    ..Default::default()
                },
            )?,
            Intent::PrevCandidate => self.send_key_to_mozc(
                session_id,
                state,
                commands::KeyEvent {
                    special_key: Some(commands::key_event::SpecialKey::Up as i32),
                    ..Default::default()
                },
            )?,
            Intent::NextPage => self.send_command_to_mozc(
                session_id,
                commands::SessionCommand {
                    r#type: commands::session_command::CommandType::ConvertNextPage as i32,
                    ..Default::default()
                },
            )?,
            Intent::PrevPage => self.send_command_to_mozc(
                session_id,
                commands::SessionCommand {
                    r#type: commands::session_command::CommandType::ConvertPrevPage as i32,
                    ..Default::default()
                },
            )?,
            Intent::SelectCandidateById { id } => self.send_command_to_mozc(
                session_id,
                commands::SessionCommand {
                    r#type: commands::session_command::CommandType::SelectCandidate as i32,
                    id: Some(*id),
                    ..Default::default()
                },
            )?,
            Intent::SelectPageCandidate { page_index } | Intent::SelectCandidate { index: page_index } => {
                if let Some(&cand_id) = cached.last_candidate_ids.get(*page_index) {
                    self.send_command_to_mozc(
                        session_id,
                        commands::SessionCommand {
                            r#type: commands::session_command::CommandType::SelectCandidate as i32,
                            id: Some(cand_id),
                            ..Default::default()
                        },
                    )?
                } else {
                    return Ok(SessionIntentOutcome {
                        consumed: true,
                        commit_text: None,
                        deletion_range: None,
                    });
                }
            }
            Intent::CommitAll => self.send_command_to_mozc(
                session_id,
                commands::SessionCommand {
                    r#type: commands::session_command::CommandType::Submit as i32,
                    ..Default::default()
                },
            )?,
            Intent::CommitFirstSegment => self.send_key_to_mozc(
                session_id,
                state,
                commands::KeyEvent {
                    special_key: Some(commands::key_event::SpecialKey::Down as i32),
                    modifier_keys: vec![commands::key_event::ModifierKey::Ctrl as i32],
                    ..Default::default()
                },
            )?,
            Intent::CommitRaw => self.send_command_to_mozc(
                session_id,
                commands::SessionCommand {
                    r#type: commands::session_command::CommandType::CommitRawText as i32,
                    ..Default::default()
                },
            )?,
            Intent::Cancel | Intent::ClearAll => self.send_command_to_mozc(
                session_id,
                commands::SessionCommand {
                    r#type: commands::session_command::CommandType::Revert as i32,
                    ..Default::default()
                },
            )?,
            Intent::Undo => self.send_command_to_mozc(
                session_id,
                commands::SessionCommand {
                    r#type: commands::session_command::CommandType::Undo as i32,
                    ..Default::default()
                },
            )?,
            Intent::Reconvert => {
                let selection = extract_surrounding_selection(state);
                if let Some(sel) = selection {
                    let mut out = self.send_command_to_mozc(
                        session_id,
                        commands::SessionCommand {
                            r#type: commands::session_command::CommandType::ConvertReverse as i32,
                            text: Some(sel.text),
                            ..Default::default()
                        },
                    )?;
                    out.deletion_range = Some(commands::DeletionRange {
                        offset: Some(sel.delete_offset),
                        length: Some(sel.delete_length as i32),
                    });
                    out
                } else {
                    self.send_key_to_mozc(
                        session_id,
                        state,
                        commands::KeyEvent {
                            special_key: Some(commands::key_event::SpecialKey::Henkan as i32),
                            ..Default::default()
                        },
                    )?
                }
            }
            Intent::Transliterate { target } => {
                let sk = match target {
                    TranslitTarget::Hiragana => commands::key_event::SpecialKey::F6,
                    TranslitTarget::Katakana => commands::key_event::SpecialKey::F7,
                    TranslitTarget::HalfKatakana => commands::key_event::SpecialKey::F8,
                    TranslitTarget::FullAlpha => commands::key_event::SpecialKey::F9,
                    TranslitTarget::HalfAlpha => commands::key_event::SpecialKey::F10,
                };
                self.send_key_to_mozc(
                    session_id,
                    state,
                    commands::KeyEvent {
                        special_key: Some(sk as i32),
                        ..Default::default()
                    },
                )?
            }
            Intent::MoveCursor { .. }
            | Intent::ResizeSegment { .. }
            | Intent::MoveSegment { .. }
            | Intent::NoOp
            | Intent::SetCustomState { .. }
            | Intent::CommitText { .. }
            | Intent::MergeAsyncCandidates { .. } => unreachable!(),
        };

        self.apply_output(session_id, state, out)
    }

    fn send_key_to_mozc(
        &self,
        session_id: u64,
        state: &SessionState,
        key: commands::KeyEvent,
    ) -> Result<commands::Output> {
        let context = build_mozc_context(state);
        self.send_with_recreate(session_id, |sess| commands::Input {
            r#type: commands::input::CommandType::SendKey as i32,
            id: Some(sess.mozc_id),
            key: Some(key.clone()),
            context: context.clone(),
            ..Default::default()
        })
    }

    fn send_command_to_mozc(
        &self,
        session_id: u64,
        command: commands::SessionCommand,
    ) -> Result<commands::Output> {
        self.send_with_recreate(session_id, |sess| commands::Input {
            r#type: commands::input::CommandType::SendCommand as i32,
            id: Some(sess.mozc_id),
            command: Some(command.clone()),
            ..Default::default()
        })
    }

    fn apply_output(
        &self,
        session_id: u64,
        state: &mut SessionState,
        out: commands::Output,
    ) -> Result<SessionIntentOutcome> {
        state.epoch += 1;

        // Sync mode from Output::status or Output::mode
        if let Some(status) = &out.status {
            let activated = status.activated.unwrap_or(true);
            let mozc_mode = status
                .mode
                .and_then(|m| commands::CompositionMode::try_from(m).ok())
                .unwrap_or(commands::CompositionMode::Hiragana);
            if !activated || mozc_mode == commands::CompositionMode::Direct {
                state.mode = InputMode::Direct;
            } else {
                state.mode = from_mozc_mode(mozc_mode);
                if let Some(s) = self
                    .sessions
                    .lock()
                    .expect("mozc sessions lock")
                    .get_mut(&session_id)
                {
                    s.last_active_mode = mozc_mode;
                }
            }
        } else if let Some(m) = out.mode
            && let Ok(cm) = commands::CompositionMode::try_from(m)
        {
            state.mode = from_mozc_mode(cm);
            if cm != commands::CompositionMode::Direct
                && let Some(s) = self
                    .sessions
                    .lock()
                    .expect("mozc sessions lock")
                    .get_mut(&session_id)
            {
                s.last_active_mode = cm;
            }
        }

        // Handle Mozc callback (e.g. UNDO or CONVERT_REVERSE)
        if let Some(cb) = &out.callback
            && let Some(sc) = &cb.session_command
            && let Ok(ct) = commands::session_command::CommandType::try_from(sc.r#type)
        {
            match ct {
                commands::session_command::CommandType::Undo => {
                    let cb_out = self.send_command_to_mozc(
                        session_id,
                        commands::SessionCommand {
                            r#type: commands::session_command::CommandType::Undo as i32,
                            ..Default::default()
                        },
                    )?;
                    return self.apply_output(session_id, state, cb_out);
                }
                commands::session_command::CommandType::ConvertReverse => {
                    if let Some(sel) = extract_surrounding_selection(state) {
                        let mut cb_out = self.send_command_to_mozc(
                            session_id,
                            commands::SessionCommand {
                                r#type: commands::session_command::CommandType::ConvertReverse
                                    as i32,
                                text: Some(sel.text),
                                ..Default::default()
                            },
                        )?;
                        cb_out.deletion_range = Some(commands::DeletionRange {
                            offset: Some(sel.delete_offset),
                            length: Some(sel.delete_length as i32),
                        });
                        return self.apply_output(session_id, state, cb_out);
                    }
                }
                _ => {}
            }
        }

        let consumed = out.consumed.unwrap_or(false);
        let commit_text = out
            .result
            .as_ref()
            .filter(|r| r.r#type == commands::result::ResultType::String as i32)
            .map(|r| r.value.clone());
        let deletion_range = out.deletion_range.as_ref().and_then(|dr| {
            let offset = dr.offset.unwrap_or(0);
            let length = dr.length.unwrap_or(0);
            if offset <= 0 && offset + length >= 0 && length > 0 {
                Some(DeletionRange {
                    offset,
                    length: length as u32,
                })
            } else {
                None
            }
        });

        if !consumed {
            // Only clear composition if Mozc explicitly returned a commit result or preedit update;
            // an ignored/unconsumed key must not wipe active preedit or candidate window.
            if commit_text.is_some() && out.preedit.is_none() && out.candidate_window.is_none() {
                state.clear_composition();
            }
            return Ok(SessionIntentOutcome {
                consumed: false,
                commit_text,
                deletion_range,
            });
        }

        // Update preedit & segments from Mozc Output::preedit
        if let Some(pre) = &out.preedit {
            let mut full_text = String::new();
            let mut spans = Vec::with_capacity(pre.segment.len());
            let mut segs = Vec::with_capacity(pre.segment.len());
            let mut highlight_idx = None;

            for (i, seg) in pre.segment.iter().enumerate() {
                let start = full_text.len();
                full_text.push_str(&seg.value);
                let end = full_text.len();

                let ann = commands::preedit::segment::Annotation::try_from(seg.annotation)
                    .unwrap_or(commands::preedit::segment::Annotation::Underline);
                let highlight = ann == commands::preedit::segment::Annotation::Highlight;
                let underline = ann == commands::preedit::segment::Annotation::Underline;
                if highlight && highlight_idx.is_none() {
                    highlight_idx = Some(i);
                }
                spans.push(StyledSpan {
                    text: seg.value.clone(),
                    highlight,
                    underline,
                });
                segs.push(Segment {
                    reading: seg.key.clone().unwrap_or_else(|| seg.value.clone()),
                    start_byte: start,
                    end_byte: end,
                    locked: false,
                });
            }

            let cursor_chars = pre.highlighted_position.unwrap_or(pre.cursor) as usize;
            let cursor_byte = full_text
                .char_indices()
                .nth(cursor_chars)
                .map(|(b, _)| b)
                .unwrap_or(full_text.len());

            state.preedit = PreeditBuffer {
                raw: String::new(),
                text: full_text,
                cursor_char: pre.cursor as usize,
            };
            state.preedit_spans = Some(spans);
            state.preedit_cursor_byte = Some(cursor_byte);
            state.segments = segs;
            state.active_segment = highlight_idx.unwrap_or(0);
            let cw_focused = out
                .candidate_window
                .as_ref()
                .and_then(|cw| cw.focused_index)
                .is_some();
            state.phase = if highlight_idx.is_some() || cw_focused {
                SessionPhase::Converting
            } else if !state.preedit.text.is_empty() {
                SessionPhase::Composing
            } else {
                SessionPhase::Idle
            };
        } else {
            state.clear_composition();
        }

        // Update candidates & paging from Mozc Output::candidate_window
        let mut cand_ids = Vec::new();
        if let Some(cw) = &out.candidate_window {
            let mut usage_map: HashMap<i32, (String, String)> = HashMap::new();
            if let Some(usages) = &cw.usages {
                for info in &usages.information {
                    if let (Some(id), Some(desc)) = (info.id, &info.description) {
                        usage_map.insert(
                            id,
                            (info.title.clone().unwrap_or_default(), desc.clone()),
                        );
                    }
                }
            }

            let page_offset = cw.candidate.first().map(|c| c.index).unwrap_or(0);
            let total_count = cw.size;
            let has_prev = cw.candidate.first().map(|c| c.index > 0).unwrap_or(false);
            let has_next = cw
                .candidate
                .last()
                .map(|c| c.index + 1 < cw.size)
                .unwrap_or(false);

            let mut page_items = Vec::with_capacity(cw.candidate.len());
            let mut shortcuts = Vec::with_capacity(cw.candidate.len());
            let mut local_cursor = 0usize;
            let active_reading = state
                .segments
                .get(state.active_segment)
                .map(|s| s.reading.clone())
                .unwrap_or_default();

            for (i, cand) in cw.candidate.iter().enumerate() {
                let mut text = String::new();
                let mut comment_parts = Vec::new();
                let mut shortcut = String::new();
                if let Some(ann) = &cand.annotation {
                    if let Some(prefix) = &ann.prefix {
                        text.push_str(prefix);
                    }
                    text.push_str(&cand.value);
                    if let Some(suffix) = &ann.suffix {
                        text.push_str(suffix);
                    }
                    if let Some(desc) = &ann.description
                        && !desc.is_empty()
                    {
                        comment_parts.push(format!("[{desc}]"));
                    }
                    if let Some(sc) = &ann.shortcut {
                        shortcut = sc.clone();
                    }
                } else {
                    text.push_str(&cand.value);
                }

                if let Some(info_id) = cand.information_id
                    && let Some((title, desc)) = usage_map.get(&info_id)
                {
                    if !desc.is_empty() {
                        comment_parts.push(format!("{title}: {desc}"));
                    }
                }

                if cw.focused_index == Some(cand.index) {
                    local_cursor = i;
                }
                if let Some(cid) = cand.id {
                    cand_ids.push(cid);
                }
                shortcuts.push(shortcut);
                page_items.push(Candidate {
                    text,
                    reading: active_reading.clone(),
                    comment: if comment_parts.is_empty() {
                        None
                    } else {
                        Some(comment_parts.join(" "))
                    },
                    source: "mozc".to_string(),
                    score: 1.0 - (i as f32 * 0.001),
                    id: cand.id,
                });
            }

            let seg_len = state.segments.len().max(1);
            if state.segments.is_empty() && !page_items.is_empty() && cw.focused_index.is_some() {
                state.phase = SessionPhase::Converting;
            }
            state.segment_candidates = vec![Vec::new(); seg_len];
            state.selected_candidate = vec![0; seg_len];
            if state.active_segment < seg_len {
                state.segment_candidates[state.active_segment] = page_items;
                state.selected_candidate[state.active_segment] = local_cursor;
            }

            let footer_label = cw.footer.as_ref().and_then(|f| {
                let mut parts = Vec::new();
                if let Some(lbl) = &f.label {
                    parts.push(lbl.clone());
                } else if let Some(sub) = &f.sub_label {
                    parts.push(sub.clone());
                }
                if f.index_visible.unwrap_or(false)
                    && let Some(focused) = cw.focused_index
                {
                    parts.push(format!("{}/{}", focused + 1, cw.size));
                }
                if parts.is_empty() {
                    None
                } else {
                    Some(parts.join(" "))
                }
            });

            state.candidate_paging = Some(CandidatePagingInfo {
                total_count: Some(total_count),
                page_offset,
                has_prev: Some(has_prev),
                has_next: Some(has_next),
                footer_label,
                unfocused: cw.focused_index.is_none(),
                selection_labels: shortcuts,
                numbered: None,
            });
        } else {
            state.segment_candidates.clear();
            state.selected_candidate.clear();
            state.candidate_paging = None;
        }

        if let Some(s) = self
            .sessions
            .lock()
            .expect("mozc sessions lock")
            .get_mut(&session_id)
        {
            s.last_candidate_ids = cand_ids;
        }

        Ok(SessionIntentOutcome {
            consumed: true,
            commit_text,
            deletion_range,
        })
    }

    /// Standalone conversion fallback when `mozc.converter` is used alongside a
    /// non-Mozc `Preedit` / `Segmenter` slot.
    pub fn convert_segments_stateless(
        &self,
        segments: &[Segment],
    ) -> Result<Vec<Vec<Candidate>>> {
        if segments.is_empty() {
            return Ok(Vec::new());
        }
        let scratch_id = 0xFFFF_FFFF_0000_0001u64;
        let _ = self.reset_session(scratch_id);
        let mut all = Vec::with_capacity(segments.len());
        for seg in segments {
            let sess = self.ensure_mozc_session(scratch_id)?;
            let upd = commands::Input {
                r#type: commands::input::CommandType::SendCommand as i32,
                id: Some(sess.mozc_id),
                command: Some(commands::SessionCommand {
                    r#type: commands::session_command::CommandType::UpdateComposition as i32,
                    composition_events: vec![commands::session_command::CompositionEvent {
                        composition_string: Some(seg.reading.clone()),
                        probability: Some(1.0),
                    }],
                    ..Default::default()
                }),
                ..Default::default()
            };
            let _ = self.client.call(&upd);

            let conv = commands::Input {
                r#type: commands::input::CommandType::SendKey as i32,
                id: Some(sess.mozc_id),
                key: Some(commands::KeyEvent {
                    special_key: Some(commands::key_event::SpecialKey::Space as i32),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let out = self.client.call(&conv)?;
            let mut cands = Vec::new();
            if let Some(cw) = out.candidate_window {
                for (i, c) in cw.candidate.into_iter().enumerate() {
                    cands.push(Candidate {
                        text: c.value,
                        reading: seg.reading.clone(),
                        comment: c.annotation.and_then(|a| a.description),
                        source: "mozc".to_string(),
                        score: 1.0 - (i as f32 * 0.01),
                        id: c.id,
                    });
                }
            }
            if cands.is_empty() {
                cands.push(Candidate {
                    text: seg.reading.clone(),
                    reading: seg.reading.clone(),
                    comment: None,
                    source: "mozc".to_string(),
                    score: 0.1,
                    id: None,
                });
            }
            all.push(cands);
            let _ = self.reset_session(scratch_id);
        }
        Ok(all)
    }

    /// Extract editable hiragana reading for generic Correction plugins.
    pub fn extract_editable_reading(
        &self,
        session_id: u64,
        state: &SessionState,
    ) -> Result<Option<String>> {
        if state.preedit.text.is_empty()
            || state.mode == InputMode::Direct
            || state.preedit.text.is_ascii()
        {
            return Ok(None);
        }
        let reading = if !state.segments.is_empty() {
            state
                .segments
                .iter()
                .map(|s| s.reading.as_str())
                .collect::<String>()
        } else {
            state.preedit.text.clone()
        };
        if reading.is_empty() {
            return Ok(None);
        }
        let _ = self.reset_session(session_id);
        Ok(Some(reading))
    }
}

impl Drop for MozcSessionPool {
    fn drop(&mut self) {
        let ids: Vec<u64> = self
            .sessions
            .lock()
            .expect("mozc sessions lock")
            .keys()
            .copied()
            .collect();
        for sid in ids {
            self.close_session(sid);
        }
    }
}

fn build_request(prefs: &MozcRequestPrefs) -> commands::Request {
    use commands::request::AdditionalRenderableCharacterGroup as G;
    commands::Request {
        candidate_page_size: Some(prefs.page_size.clamp(1, 9) as i32),
        kana_modifier_insensitive_conversion: Some(prefs.kana_modifier_insensitive_conversion),
        space_on_alphanumeric: Some(prefs.space_on_alphanumeric),
        language_aware_input: Some(prefs.language_aware_input),
        update_input_mode_from_surrounding_text: Some(prefs.update_input_mode_from_surrounding_text),
        additional_renderable_character_groups: vec![
            G::KanaSupplement60 as i32,
            G::KanaSupplementAndKanaExtendedA100 as i32,
            G::KanaExtendedA140 as i32,
            G::Emoji121 as i32,
            G::Emoji130 as i32,
            G::Emoji131 as i32,
            G::Emoji140 as i32,
            G::Emoji150 as i32,
            G::Emoji151 as i32,
        ],
        ..Default::default()
    }
}

fn build_mozc_context(state: &SessionState) -> Option<commands::Context> {
    let text = state.surrounding_text.as_ref()?;
    let chars: Vec<char> = text.chars().collect();
    let cur = (state.surrounding_cursor as usize).min(chars.len());
    let preceding: String = chars[..cur].iter().collect();
    let following: String = chars[cur..].iter().collect();
    Some(commands::Context {
        preceding_text: Some(preceding),
        following_text: Some(following),
        ..Default::default()
    })
}

struct SurroundingSelection {
    text: String,
    delete_offset: i32,
    delete_length: u32,
}

fn extract_surrounding_selection(state: &SessionState) -> Option<SurroundingSelection> {
    let text = state.surrounding_text.as_ref()?;
    let cur = state.surrounding_cursor as i32;
    let anc = state.surrounding_anchor as i32;
    if cur == anc {
        return None;
    }
    let chars: Vec<char> = text.chars().collect();
    let lo = (cur.min(anc)).max(0) as usize;
    let hi = (cur.max(anc)).min(chars.len() as i32) as usize;
    if lo >= hi {
        return None;
    }
    let selected: String = chars[lo..hi].iter().collect();
    let len = (hi - lo) as u32;
    let rel = cur - anc;
    let offset = if rel > 0 { -(len as i32) } else { 0 };
    Some(SurroundingSelection {
        text: selected,
        delete_offset: offset,
        delete_length: len,
    })
}

fn to_mozc_mode(mode: &InputMode) -> commands::CompositionMode {
    match mode {
        InputMode::Direct => commands::CompositionMode::Direct,
        InputMode::Hiragana => commands::CompositionMode::Hiragana,
        InputMode::Katakana => commands::CompositionMode::FullKatakana,
        InputMode::HalfKatakana => commands::CompositionMode::HalfKatakana,
        InputMode::FullAlpha => commands::CompositionMode::FullAscii,
        InputMode::HalfAlpha => commands::CompositionMode::HalfAscii,
        InputMode::Custom(_) => commands::CompositionMode::Hiragana,
    }
}

fn from_mozc_mode(mode: commands::CompositionMode) -> InputMode {
    match mode {
        commands::CompositionMode::Direct => InputMode::Direct,
        commands::CompositionMode::Hiragana => InputMode::Hiragana,
        commands::CompositionMode::FullKatakana => InputMode::Katakana,
        commands::CompositionMode::HalfKatakana => InputMode::HalfKatakana,
        commands::CompositionMode::FullAscii => InputMode::FullAlpha,
        commands::CompositionMode::HalfAscii => InputMode::HalfAlpha,
        _ => InputMode::Hiragana,
    }
}

fn char_to_mozc_key(text: &str) -> commands::KeyEvent {
    let mut chars = text.chars();
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        if ch == ' ' {
            return commands::KeyEvent {
                special_key: Some(commands::key_event::SpecialKey::Space as i32),
                ..Default::default()
            };
        }
        let code = ch as u32;
        if (0x21..=0x7e).contains(&code) {
            return commands::KeyEvent {
                key_code: Some(code),
                ..Default::default()
            };
        }
    }
    commands::KeyEvent {
        key_string: Some(text.to_string()),
        ..Default::default()
    }
}

fn raw_key_to_mozc(key: &RawKeyEvent) -> Option<commands::KeyEvent> {
    use commands::key_event::{ModifierKey, SpecialKey};
    if key.is_release {
        return None;
    }

    let mut mods = Vec::new();
    if key.modifiers.shift {
        mods.push(ModifierKey::Shift as i32);
    }
    if key.modifiers.ctrl {
        mods.push(ModifierKey::Ctrl as i32);
    }
    if key.modifiers.alt {
        mods.push(ModifierKey::Alt as i32);
    }

    let special = match key.keysym {
        0x0020 => Some(SpecialKey::Space),
        0xff0d | 0xff8d => Some(SpecialKey::Enter),
        0xff51 => Some(SpecialKey::Left),
        0xff52 => Some(SpecialKey::Up),
        0xff53 => Some(SpecialKey::Right),
        0xff54 => Some(SpecialKey::Down),
        0xff1b => Some(SpecialKey::Escape),
        0xffff => Some(SpecialKey::Del),
        0xff08 => Some(SpecialKey::Backspace),
        0xff63 => Some(SpecialKey::Insert),
        0xff23 => Some(SpecialKey::Henkan),
        0xff22 => Some(SpecialKey::Muhenkan),
        0xff25 | 0xff27 => Some(SpecialKey::Kana),
        0xff26 => Some(SpecialKey::Katakana),
        0xff28 | 0xff29 | 0xff2a => Some(SpecialKey::Hankaku),
        0xff30 => Some(SpecialKey::Eisu),
        0xff50 => Some(SpecialKey::Home),
        0xff57 => Some(SpecialKey::End),
        0xff09 | 0xff89 => Some(SpecialKey::Tab),
        0xff55 => Some(SpecialKey::PageUp),
        0xff56 => Some(SpecialKey::PageDown),
        0xffbe => Some(SpecialKey::F1),
        0xffbf => Some(SpecialKey::F2),
        0xffc0 => Some(SpecialKey::F3),
        0xffc1 => Some(SpecialKey::F4),
        0xffc2 => Some(SpecialKey::F5),
        0xffc3 => Some(SpecialKey::F6),
        0xffc4 => Some(SpecialKey::F7),
        0xffc5 => Some(SpecialKey::F8),
        0xffc6 => Some(SpecialKey::F9),
        0xffc7 => Some(SpecialKey::F10),
        0xffc8 => Some(SpecialKey::F11),
        0xffc9 => Some(SpecialKey::F12),
        _ => None,
    };

    if let Some(sk) = special {
        return Some(commands::KeyEvent {
            special_key: Some(sk as i32),
            modifier_keys: mods,
            ..Default::default()
        });
    }

    if (0x20..=0x7e).contains(&key.keysym) {
        return Some(commands::KeyEvent {
            key_code: Some(key.keysym),
            modifier_keys: mods,
            ..Default::default()
        });
    }

    if !key.utf8.is_empty() {
        return Some(commands::KeyEvent {
            key_string: Some(key.utf8.clone()),
            modifier_keys: mods,
            ..Default::default()
        });
    }

    warn!(keysym = key.keysym, "unmapped raw key for mozc");
    None
}
