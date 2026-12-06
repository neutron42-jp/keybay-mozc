use std::collections::HashMap;
use std::sync::Mutex;

use anyhow::Result;
use crate::types::{
    Candidate, CandidatePagingInfo, CommittedSegment, ConvertOutput, ConvertRequest,
    DeletionRange, InputMode, Intent, PreeditBuffer, PreeditOp, RawKeyEvent, Segment,
    SessionIntentOutcome, SessionPhase, SessionState, StyledSpan, TranslitTarget,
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
        let out = self.client.call(&input)?;
        if is_session_failure(&out) {
            self.sessions
                .lock()
                .expect("mozc sessions lock")
                .remove(&session_id);
        }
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

            let active_reading = state
                .segments
                .get(state.active_segment)
                .map(|s| s.reading.clone())
                .unwrap_or_default();
            let extracted = extract_mozc_cw_candidates(cw, &active_reading, 0);
            cand_ids = extracted.ids;
            let shortcuts = extracted.shortcuts;
            let local_cursor = extracted.focused_local.unwrap_or(0);
            let page_items = extracted.candidates;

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

            let raw_footer = cw
                .footer
                .as_ref()
                .and_then(|f| f.label.clone().or_else(|| f.sub_label.clone()));
            let unfocused = cw.focused_index.is_none();
            state.prompt_hint = if unfocused { raw_footer.clone() } else { None };
            let footer_label = if unfocused { None } else { raw_footer };

            state.candidate_paging = Some(CandidatePagingInfo {
                total_count: Some(total_count),
                page_offset,
                has_prev: Some(has_prev),
                has_next: Some(has_next),
                footer_label,
                unfocused,
                selection_labels: shortcuts,
                numbered: None,
            });
        } else {
            state.segment_candidates.clear();
            state.selected_candidate.clear();
            state.candidate_paging = None;
            state.prompt_hint = None;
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

    /// Open-pipeline `PreeditSlot::apply_edit` backed by `mozc_server`'s romaji/kana table.
    pub fn apply_preedit_edit(&self, state: &PreeditBuffer, op: PreeditOp) -> Result<PreeditBuffer> {
        const PREEDIT_SCRATCH_ID: u64 = 0xFFFF_FFFF_0000_0002u64;
        let mut next = state.clone();
        match op {
            PreeditOp::Clear => return Ok(PreeditBuffer::default()),
            PreeditOp::CommitRaw => {
                if next.raw.is_empty() {
                    return Ok(next);
                }
                let flushed = self.flush_raw_romaji(PREEDIT_SCRATCH_ID, &next.raw)?;
                splice_text_at_cursor(&mut next, &flushed);
                next.raw.clear();
                return Ok(next);
            }
            PreeditOp::MoveCursor(delta) => {
                if !next.raw.is_empty() {
                    let flushed = self.flush_raw_romaji(PREEDIT_SCRATCH_ID, &next.raw)?;
                    splice_text_at_cursor(&mut next, &flushed);
                    next.raw.clear();
                }
                let max = next.text.chars().count() as isize;
                next.cursor_char = (next.cursor_char as isize + delta as isize).clamp(0, max) as usize;
                return Ok(next);
            }
            PreeditOp::Backspace => {
                if !next.raw.is_empty() {
                    next.raw.pop();
                    return Ok(next);
                }
                if next.cursor_char > 0 {
                    let remove_idx = next.cursor_char - 1;
                    let byte_start = char_to_byte_idx(&next.text, remove_idx);
                    let byte_end = char_to_byte_idx(&next.text, next.cursor_char);
                    next.text.replace_range(byte_start..byte_end, "");
                    next.cursor_char = remove_idx;
                }
                return Ok(next);
            }
            PreeditOp::Delete => {
                if !next.raw.is_empty() {
                    let flushed = self.flush_raw_romaji(PREEDIT_SCRATCH_ID, &next.raw)?;
                    splice_text_at_cursor(&mut next, &flushed);
                    next.raw.clear();
                }
                let len = next.text.chars().count();
                if next.cursor_char < len {
                    let byte_start = char_to_byte_idx(&next.text, next.cursor_char);
                    let byte_end = char_to_byte_idx(&next.text, next.cursor_char + 1);
                    next.text.replace_range(byte_start..byte_end, "");
                }
                return Ok(next);
            }
            PreeditOp::InsertChar(s) => {
                if s.is_empty() {
                    return Ok(next);
                }
                if !s.is_ascii() {
                    if !next.raw.is_empty() {
                        let flushed = self.flush_raw_romaji(PREEDIT_SCRATCH_ID, &next.raw)?;
                        splice_text_at_cursor(&mut next, &flushed);
                        next.raw.clear();
                    }
                    splice_text_at_cursor(&mut next, &s);
                    return Ok(next);
                }
                let seq = format!("{}{}", next.raw, s);
                let produced = self.run_mozc_key_seq(PREEDIT_SCRATCH_ID, &seq)?;
                let (confirmed, pending_raw) = split_confirmed_and_pending_romaji(&produced);
                if !confirmed.is_empty() {
                    splice_text_at_cursor(&mut next, &confirmed);
                }
                next.raw = pending_raw;
                return Ok(next);
            }
        }
    }

    fn sync_session_prefs(&self, session_id: u64) -> Result<CachedSession> {
        let mut sess = self.ensure_mozc_session(session_id)?;
        let prefs = self.request_prefs.lock().expect("request_prefs lock").clone();
        let make_req = |mozc_id: u64| commands::Input {
            r#type: commands::input::CommandType::SetRequest as i32,
            id: Some(mozc_id),
            request: Some(build_request(&prefs)),
            ..Default::default()
        };
        if let Ok(out) = self.client.call(&make_req(sess.mozc_id))
            && is_session_failure(&out)
        {
            debug!(session_id, "mozc scratch session expired on SetRequest; recreating");
            self.sessions
                .lock()
                .expect("mozc sessions lock")
                .remove(&session_id);
            sess = self.ensure_mozc_session(session_id)?;
            let _ = self.client.call(&make_req(sess.mozc_id));
        }
        Ok(sess)
    }

    fn update_comp_and_space_fresh(
        &self,
        scratch_id: u64,
        reading: &str,
        context: Option<commands::Context>,
    ) -> Result<(CachedSession, commands::Output)> {
        let _ = self.reset_session(scratch_id);
        let sess = self.sync_session_prefs(scratch_id)?;
        let out = self.update_comp_and_space(sess.mozc_id, reading, context.clone())?;
        if is_session_failure(&out) {
            debug!(scratch_id, "mozc scratch session expired during conversion; recreating");
            self.sessions
                .lock()
                .expect("mozc sessions lock")
                .remove(&scratch_id);
            let fresh = self.sync_session_prefs(scratch_id)?;
            let retried = self.update_comp_and_space(fresh.mozc_id, reading, context)?;
            return Ok((fresh, retried));
        }
        Ok((sess, out))
    }

    fn run_mozc_key_seq(&self, session_id: u64, seq: &str) -> Result<String> {
        let _ = self.reset_session(session_id);
        let sess = self.sync_session_prefs(session_id)?;
        let mut committed = String::new();
        let mut last_preedit = String::new();
        for ch in seq.chars() {
            let mut key = char_to_mozc_key(&ch.to_string());
            if ch.is_ascii_uppercase() {
                key.modifier_keys.push(commands::key_event::ModifierKey::Shift as i32);
            }
            let input = commands::Input {
                r#type: commands::input::CommandType::SendKey as i32,
                id: Some(sess.mozc_id),
                key: Some(key),
                ..Default::default()
            };
            let out = self.client.call(&input)?;
            if let Some(res) = out.result {
                committed.push_str(&res.value);
            }
            last_preedit = out
                .preedit
                .map(|p| p.segment.into_iter().map(|s| s.value).collect())
                .unwrap_or_default();
        }
        let _ = self.reset_session(session_id);
        Ok(format!("{committed}{last_preedit}"))
    }

    fn flush_raw_romaji(&self, session_id: u64, raw: &str) -> Result<String> {
        if raw.eq_ignore_ascii_case("n") {
            return Ok("ん".to_string());
        }
        let produced = self.run_mozc_key_seq(session_id, raw)?;
        // Trim only trailing single-'n' -> 'ん'; keep other letters as produced.
        if produced == "ｎ" || produced == "n" {
            Ok("ん".to_string())
        } else {
            Ok(produced)
        }
    }

    /// Open-pipeline `SegmenterSlot::segment` using `mozc_server`'s morphological analyzer
    /// while preserving prefix `locked_splits`.
    pub fn segment_text(
        &self,
        text: &str,
        _cursor_byte: usize,
        locked_splits: &[usize],
    ) -> Result<Vec<Segment>> {
        if text.is_empty() {
            return Ok(Vec::new());
        }
        let mut segments = Vec::new();
        let mut valid_splits: Vec<usize> = locked_splits
            .iter()
            .copied()
            .filter(|&b| b > 0 && b < text.len() && text.is_char_boundary(b))
            .collect();
        valid_splits.sort_unstable();
        valid_splits.dedup();

        let mut offset = 0usize;
        for split in &valid_splits {
            segments.push(Segment {
                reading: text[offset..*split].to_string(),
                start_byte: offset,
                end_byte: *split,
                locked: true,
            });
            offset = *split;
        }

        let tail = &text[offset..];
        if tail.is_empty() {
            return Ok(segments);
        }

        const SEG_SCRATCH_ID: u64 = 0xFFFF_FFFF_0000_0003u64;
        let (_, out) = self.update_comp_and_space_fresh(SEG_SCRATCH_ID, tail, None)?;
        let _ = self.reset_session(SEG_SCRATCH_ID);

        if let Some(pre) = out.preedit {
            let mut local_off = 0usize;
            let mut parsed = Vec::new();
            let mut matched = true;
            for seg in pre.segment {
                let key = seg.key.unwrap_or_default();
                let cand_slice = if !key.is_empty()
                    && tail.is_char_boundary(local_off + key.len())
                    && &tail[local_off..local_off + key.len()] == key
                {
                    key.len()
                } else {
                    // Map by character count if Mozc normalized characters
                    let char_cnt = key.chars().count();
                    if char_cnt == 0 {
                        matched = false;
                        break;
                    }
                    tail[local_off..]
                        .char_indices()
                        .nth(char_cnt)
                        .map(|(b, _)| b)
                        .unwrap_or(tail.len() - local_off)
                };
                if cand_slice == 0 {
                    matched = false;
                    break;
                }
                parsed.push(Segment {
                    reading: tail[local_off..local_off + cand_slice].to_string(),
                    start_byte: offset + local_off,
                    end_byte: offset + local_off + cand_slice,
                    locked: false,
                });
                local_off += cand_slice;
            }
            if matched && local_off == tail.len() && !parsed.is_empty() {
                segments.extend(parsed);
                return Ok(segments);
            }
        }

        segments.push(Segment {
            reading: tail.to_string(),
            start_byte: offset,
            end_byte: text.len(),
            locked: false,
        });
        Ok(segments)
    }

    fn update_comp_and_space(
        &self,
        mozc_id: u64,
        reading: &str,
        context: Option<commands::Context>,
    ) -> Result<commands::Output> {
        // Sending resolved non-ASCII kana via SendKey(key_string) avoids mozc_server's
        // ~11ms UpdateComposition composition-graph pass while yielding identical Space segments.
        if !reading.is_empty() && !reading.chars().any(|c| c.is_ascii()) {
            let sk = commands::Input {
                r#type: commands::input::CommandType::SendKey as i32,
                id: Some(mozc_id),
                context: context.clone(),
                key: Some(commands::KeyEvent {
                    key_string: Some(reading.to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            if let Ok(sk_out) = self.client.call(&sk)
                && sk_out.preedit.as_ref().is_some_and(|p| {
                    p.segment.iter().map(|s| s.value.as_str()).collect::<String>() == reading
                })
            {
                let conv = commands::Input {
                    r#type: commands::input::CommandType::SendKey as i32,
                    id: Some(mozc_id),
                    context,
                    key: Some(commands::KeyEvent {
                        special_key: Some(commands::key_event::SpecialKey::Space as i32),
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                return self.client.call(&conv);
            }
            let _ = self.client.call(&commands::Input {
                r#type: commands::input::CommandType::SendCommand as i32,
                id: Some(mozc_id),
                command: Some(commands::SessionCommand {
                    r#type: commands::session_command::CommandType::Revert as i32,
                    ..Default::default()
                }),
                ..Default::default()
            });
        }
        let upd = commands::Input {
            r#type: commands::input::CommandType::SendCommand as i32,
            id: Some(mozc_id),
            context: context.clone(),
            command: Some(commands::SessionCommand {
                r#type: commands::session_command::CommandType::UpdateComposition as i32,
                composition_events: vec![commands::session_command::CompositionEvent {
                    composition_string: Some(reading.to_string()),
                    probability: Some(1.0),
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        let _ = self.client.call(&upd)?;
        let conv = commands::Input {
            r#type: commands::input::CommandType::SendKey as i32,
            id: Some(mozc_id),
            context,
            key: Some(commands::KeyEvent {
                special_key: Some(commands::key_event::SpecialKey::Space as i32),
                ..Default::default()
            }),
            ..Default::default()
        };
        self.client.call(&conv)
    }

    fn collect_segment_candidates_multi_page(
        &self,
        mozc_id: u64,
        initial_out: &commands::Output,
        reading: &str,
        fallback_surface: Option<&str>,
        max_cands: usize,
    ) -> (Vec<Candidate>, Vec<String>, Option<String>) {
        let mut owned_out: Option<commands::Output> = None;
        if initial_out.candidate_window.is_none() {
            let space2 = commands::Input {
                r#type: commands::input::CommandType::SendKey as i32,
                id: Some(mozc_id),
                key: Some(commands::KeyEvent {
                    special_key: Some(commands::key_event::SpecialKey::Space as i32),
                    ..Default::default()
                }),
                ..Default::default()
            };
            if let Ok(o2) = self.client.call(&space2) {
                let up = commands::Input {
                    r#type: commands::input::CommandType::SendKey as i32,
                    id: Some(mozc_id),
                    key: Some(commands::KeyEvent {
                        special_key: Some(commands::key_event::SpecialKey::Up as i32),
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                if let Ok(o3) = self.client.call(&up)
                    && o3.candidate_window.is_some()
                {
                    owned_out = Some(o3);
                } else {
                    owned_out = Some(o2);
                }
            }
        }
        let first_cw_ref = owned_out
            .as_ref()
            .and_then(|o| o.candidate_window.as_ref())
            .or(initial_out.candidate_window.as_ref());

        let mut candidates = Vec::new();
        let mut shortcuts = Vec::new();
        let mut seen_start = None;
        let mut footer_label = None;

        let Some(first_cw) = first_cw_ref else {
            return (
                fallback_candidates_for_segment(reading, fallback_surface),
                Vec::new(),
                None,
            );
        };

        let mut cur_cw = first_cw.clone();
        loop {
            footer_label = footer_label.or_else(|| {
                cur_cw
                    .footer
                    .as_ref()
                    .and_then(|f| f.label.clone().or_else(|| f.sub_label.clone()))
            });
            let first_idx = cur_cw.candidate.first().map(|c| c.index);
            if seen_start == first_idx && seen_start.is_some() {
                break;
            }
            if seen_start.is_none() {
                seen_start = first_idx;
            }
            let base = candidates.len();
            let ex = extract_mozc_cw_candidates(&cur_cw, reading, base);
            candidates.extend(ex.candidates);
            shortcuts.extend(ex.shortcuts);
            let total_size = cur_cw.size as usize;
            let last_idx = cur_cw.candidate.last().map(|c| c.index as usize + 1).unwrap_or(0);
            if candidates.len() >= max_cands || last_idx >= total_size || cur_cw.candidate.is_empty() {
                break;
            }
            let next_page = commands::Input {
                r#type: commands::input::CommandType::SendKey as i32,
                id: Some(mozc_id),
                key: Some(commands::KeyEvent {
                    special_key: Some(commands::key_event::SpecialKey::PageDown as i32),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let Ok(next_out) = self.client.call(&next_page) else {
                break;
            };
            let Some(next_cw) = next_out.candidate_window else {
                break;
            };
            if next_cw.candidate.first().map(|c| c.index) <= first_idx {
                break;
            }
            cur_cw = next_cw;
        }

        if candidates.is_empty() {
            candidates = fallback_candidates_for_segment(reading, fallback_surface);
        }
        (candidates, shortcuts, footer_label)
    }

    /// Open-pipeline `ConverterSlot::convert`: preserves annotations, shortcuts, multi-page
    /// candidates, and sentence-level conversion across arbitrary segmenters.
    pub fn convert_request(&self, req: &ConvertRequest) -> Result<ConvertOutput> {
        if req.segments.is_empty() {
            return Ok(ConvertOutput::default());
        }
        let prefs = self.request_prefs.lock().expect("request_prefs lock").clone();
        let page_size = prefs.page_size.clamp(1, 9) as usize;
        const CONV_SCRATCH_ID: u64 = 0xFFFF_FFFF_0000_0001u64;
        let _ = self.reset_session(CONV_SCRATCH_ID);
        let sess = self.sync_session_prefs(CONV_SCRATCH_ID)?;

        let (base_prec, base_follow) = match &req.surrounding_text {
            Some(text) => {
                let chars: Vec<char> = text.chars().collect();
                let cur = (req.surrounding_cursor as usize).min(chars.len());
                (
                    chars[..cur].iter().collect::<String>(),
                    chars[cur..].iter().collect::<String>(),
                )
            }
            None => (String::new(), String::new()),
        };
        let base_ctx = if req.surrounding_text.is_some() {
            Some(commands::Context {
                preceding_text: Some(base_prec.clone()),
                following_text: Some(base_follow.clone()),
                ..Default::default()
            })
        } else {
            None
        };

        let full_reading: String = req.segments.iter().map(|s| s.reading.as_str()).collect();
        if req.is_suggest {
            if full_reading.is_ascii() {
                return Ok(ConvertOutput {
                    segment_candidates: vec![Vec::new(); req.segments.len()],
                    page_size: Some(page_size),
                    ..Default::default()
                });
            }
            // SendKey with full kana string triggers mozc_server's realtime prediction
            // even on multi-clause readings (UpdateComposition alone skips multi-clause prediction).
            let sk = commands::Input {
                r#type: commands::input::CommandType::SendKey as i32,
                id: Some(sess.mozc_id),
                context: base_ctx,
                key: Some(commands::KeyEvent {
                    key_string: Some(full_reading.clone()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let sk_out = self.client.call(&sk)?;
            let _ = self.reset_session(CONV_SCRATCH_ID);

            let mut seg_cands = vec![Vec::new(); req.segments.len()];
            let mut paging = None;
            let mut prompt_hint = None;
            if let Some(cw) = sk_out.candidate_window
                && !cw.candidate.is_empty()
            {
                let ex = extract_mozc_cw_candidates(&cw, &full_reading, 0);
                let unfocused = cw.focused_index.is_none();
                let raw_footer = cw
                    .footer
                    .as_ref()
                    .and_then(|f| f.label.clone().or_else(|| f.sub_label.clone()));
                prompt_hint = if unfocused { raw_footer.clone() } else { None };
                let footer_label = if unfocused { None } else { raw_footer };
                if let Some(slot0) = seg_cands.first_mut() {
                    *slot0 = ex.candidates;
                }
                paging = Some(CandidatePagingInfo {
                    total_count: None,
                    page_offset: 0,
                    has_prev: None,
                    has_next: None,
                    footer_label,
                    unfocused,
                    selection_labels: ex.shortcuts,
                    numbered: None,
                });
            }
            return Ok(ConvertOutput {
                segment_candidates: seg_cands,
                candidate_paging: paging,
                prompt_hint,
                page_size: Some(page_size),
                ..Default::default()
            });
        }
        let (sess, first_out) =
            self.update_comp_and_space_fresh(CONV_SCRATCH_ID, &full_reading, base_ctx.clone())?;
        let boundaries_match = first_out.preedit.as_ref().is_some_and(|pre| {
            pre.segment.len() == req.segments.len()
                && pre
                    .segment
                    .iter()
                    .zip(req.segments.iter())
                    .all(|(ms, rs)| ms.key.as_deref().unwrap_or("") == rs.reading)
        });

        let mut all_cands = Vec::with_capacity(req.segments.len());
        let mut active_shortcuts = Vec::new();
        let mut active_footer = None;

        if boundaries_match {
            let mut cur_out = first_out;
            for i in 0..req.segments.len() {
                let surface = cur_out
                    .preedit
                    .as_ref()
                    .and_then(|p| p.segment.get(i))
                    .map(|s| s.value.clone());
                let (cands, shortcuts, footer) = self.collect_segment_candidates_multi_page(
                    sess.mozc_id,
                    &cur_out,
                    &req.segments[i].reading,
                    surface.as_deref(),
                    45,
                );
                if i == req.active_segment {
                    active_shortcuts = shortcuts;
                    active_footer = footer;
                }
                all_cands.push(cands);
                if i + 1 < req.segments.len() {
                    let right = commands::Input {
                        r#type: commands::input::CommandType::SendKey as i32,
                        id: Some(sess.mozc_id),
                        key: Some(commands::KeyEvent {
                            special_key: Some(commands::key_event::SpecialKey::Right as i32),
                            ..Default::default()
                        }),
                        ..Default::default()
                    };
                    cur_out = self.client.call(&right)?;
                }
            }
        } else {
            // Segment boundaries came from another segmenter or manual resize; convert each
            // segment sequentially using prior segments' top surfaces as Mozc preceding_text.
            let mut prec = base_prec;
            for (i, seg) in req.segments.iter().enumerate() {
                let ctx = Some(commands::Context {
                    preceding_text: Some(prec.clone()),
                    following_text: Some(base_follow.clone()),
                    ..Default::default()
                });
                let (s2, seg_out) =
                    self.update_comp_and_space_fresh(CONV_SCRATCH_ID, &seg.reading, ctx)?;
                let surface0 = seg_out
                    .preedit
                    .as_ref()
                    .and_then(|p| p.segment.first())
                    .map(|s| s.value.clone());
                let rest_surface: String = seg_out
                    .preedit
                    .as_ref()
                    .filter(|p| p.segment.len() > 1)
                    .map(|p| {
                        p.segment[1..]
                            .iter()
                            .map(|s| s.value.as_str())
                            .collect()
                    })
                    .unwrap_or_default();
                let (mut cands, shortcuts, footer) = self.collect_segment_candidates_multi_page(
                    s2.mozc_id,
                    &seg_out,
                    &seg.reading,
                    surface0.as_deref(),
                    36,
                );
                if !rest_surface.is_empty() {
                    for c in &mut cands {
                        c.text.push_str(&rest_surface);
                    }
                }
                if let Some(top) = cands.first() {
                    prec.push_str(&top.text);
                } else {
                    prec.push_str(&seg.reading);
                }
                if i == req.active_segment {
                    active_shortcuts = shortcuts;
                    active_footer = footer;
                }
                all_cands.push(cands);
            }
        }
        let _ = self.reset_session(CONV_SCRATCH_ID);

        Ok(ConvertOutput {
            segment_candidates: all_cands,
            async_pending: false,
            candidate_paging: Some(CandidatePagingInfo {
                total_count: None,
                page_offset: 0,
                has_prev: None,
                has_next: None,
                footer_label: active_footer,
                unfocused: false,
                selection_labels: active_shortcuts,
                numbered: None,
            }),
            page_size: Some(page_size),
            ..Default::default()
        })
    }

    pub fn convert_segments_stateless(&self, segments: &[Segment]) -> Result<Vec<Vec<Candidate>>> {
        let out = self.convert_request(&ConvertRequest {
            segments: segments.to_vec(),
            active_segment: 0,
            surrounding_text: None,
            surrounding_cursor: 0,
            epoch: 0,
            is_suggest: false,
            mode: InputMode::Hiragana,
        })?;
        Ok(out.segment_candidates)
    }

    /// Commits chosen candidates in a scratch session so `mozc_server` learns user history.
    pub fn on_commit_segments(&self, committed: &[CommittedSegment]) -> Result<()> {
        if committed.is_empty() {
            return Ok(());
        }
        // Skip learning when nothing was converted (raw kana/alpha commit).
        if committed.iter().all(|c| c.reading == c.surface) {
            return Ok(());
        }
        const LEARN_SCRATCH_ID: u64 = 0xFFFF_FFFF_0000_0004u64;
        let _ = self.reset_session(LEARN_SCRATCH_ID);
        let sess = self.sync_session_prefs(LEARN_SCRATCH_ID)?;
        for seg in committed {
            if seg.reading.is_empty() {
                continue;
            }
            let out = self.update_comp_and_space(sess.mozc_id, &seg.reading, None)?;
            let matched_id = out
                .candidate_window
                .as_ref()
                .and_then(|cw| cw.candidate.iter().find(|c| c.value == seg.surface))
                .and_then(|c| c.id);
            if let Some(cid) = matched_id {
                let sel = commands::Input {
                    r#type: commands::input::CommandType::SendCommand as i32,
                    id: Some(sess.mozc_id),
                    command: Some(commands::SessionCommand {
                        r#type: commands::session_command::CommandType::SelectCandidate as i32,
                        id: Some(cid),
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                let _ = self.client.call(&sel);
            }
            let commit_cmd = commands::Input {
                r#type: commands::input::CommandType::SendCommand as i32,
                id: Some(sess.mozc_id),
                command: Some(commands::SessionCommand {
                    r#type: commands::session_command::CommandType::Submit as i32,
                    ..Default::default()
                }),
                ..Default::default()
            };
            let _ = self.client.call(&commit_cmd);
        }
        let _ = self.reset_session(LEARN_SCRATCH_ID);
        Ok(())
    }
}

struct ExtractedCw {
    candidates: Vec<Candidate>,
    shortcuts: Vec<String>,
    ids: Vec<i32>,
    focused_local: Option<usize>,
}

fn extract_mozc_cw_candidates(
    cw: &commands::CandidateWindow,
    reading: &str,
    score_base: usize,
) -> ExtractedCw {
    let mut usage_map: HashMap<i32, (String, String)> = HashMap::new();
    if let Some(usages) = &cw.usages {
        for info in &usages.information {
            if let (Some(id), Some(desc)) = (info.id, &info.description) {
                usage_map.insert(id, (info.title.clone().unwrap_or_default(), desc.clone()));
            }
        }
    }
    let mut candidates = Vec::with_capacity(cw.candidate.len());
    let mut shortcuts = Vec::with_capacity(cw.candidate.len());
    let mut ids = Vec::with_capacity(cw.candidate.len());
    let mut focused_local = None;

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
                let short_desc: String = if desc.chars().count() > 16 {
                    let prefix: String = desc.chars().take(15).collect();
                    format!("{prefix}…")
                } else {
                    desc.clone()
                };
                comment_parts.push(format!("[{short_desc}]"));
            }
            if let Some(sc) = &ann.shortcut {
                shortcut = sc.clone();
            }
        } else {
            text.push_str(&cand.value);
        }

        let meaning = cand
            .information_id
            .and_then(|info_id| usage_map.get(&info_id))
            .and_then(|(title, desc)| format_mozc_usage(title, desc));

        if cw.focused_index == Some(cand.index) {
            focused_local = Some(i);
        }
        if let Some(cid) = cand.id {
            ids.push(cid);
        }
        shortcuts.push(shortcut);
        candidates.push(Candidate {
            text,
            reading: reading.to_string(),
            comment: if comment_parts.is_empty() {
                None
            } else {
                Some(comment_parts.join(" "))
            },
            meaning,
            source: "mozc".to_string(),
            score: 1.0 - ((score_base + i) as f32 * 0.001),
            id: cand.id,
        });
    }
    ExtractedCw {
        candidates,
        shortcuts,
        ids,
        focused_local,
    }
}

fn format_mozc_usage(title: &str, desc: &str) -> Option<String> {
    let clean_desc: String = desc.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean_desc.is_empty() {
        return None;
    }
    let clean_title: String = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let raw = if clean_title.is_empty() || clean_desc.starts_with(&clean_title) {
        clean_desc
    } else {
        format!("{clean_title}: {clean_desc}")
    };
    const MAX_LINE_CHARS: usize = 26;
    const MAX_LINES: usize = 3;
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut cur_len = 0usize;
    let chars: Vec<char> = raw.chars().collect();
    for (idx, &ch) in chars.iter().enumerate() {
        cur.push(ch);
        cur_len += 1;
        let at_punct = matches!(ch, '。' | '、' | '.' | ',' | '」' | ')');
        if (cur_len >= MAX_LINE_CHARS || (cur_len >= MAX_LINE_CHARS - 6 && at_punct))
            && idx + 1 < chars.len()
        {
            if lines.len() + 1 >= MAX_LINES {
                cur.push('…');
                lines.push(cur);
                return Some(lines.join("\n"));
            }
            lines.push(std::mem::take(&mut cur));
            cur_len = 0;
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    Some(lines.join("\n"))
}

fn char_to_byte_idx(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

fn splice_text_at_cursor(buf: &mut PreeditBuffer, insert: &str) {
    let byte_pos = char_to_byte_idx(&buf.text, buf.cursor_char);
    buf.text.insert_str(byte_pos, insert);
    buf.cursor_char += insert.chars().count();
}

fn split_confirmed_and_pending_romaji(produced: &str) -> (String, String) {
    let chars: Vec<char> = produced.chars().collect();
    let mut split = chars.len();
    while split > 0 {
        let c = chars[split - 1];
        if c.is_ascii_lowercase() || ('\u{FF41}'..='\u{FF5A}').contains(&c) {
            split -= 1;
        } else {
            break;
        }
    }
    let confirmed: String = chars[..split].iter().collect();
    let pending_raw: String = chars[split..]
        .iter()
        .map(|&c| {
            if ('\u{FF41}'..='\u{FF5A}').contains(&c) {
                char::from_u32((c as u32) - 0xFF41 + 'a' as u32).unwrap_or(c)
            } else {
                c
            }
        })
        .collect();
    (confirmed, pending_raw)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_pipeline_preedit_segmenter_converter_work_independently() {
        let pool = MozcSessionPool::new(MozcIpcClient::new(None));
        if pool.ensure_mozc_session(9901).is_err() {
            return;
        }
        let _ = pool.close_session(9901);

        // 1) Preedit: type "nihongo." via apply_preedit_edit
        let mut buf = PreeditBuffer::default();
        for ch in ["n", "i", "h", "o", "n", "g", "o", "."] {
            buf = pool
                .apply_preedit_edit(&buf, PreeditOp::InsertChar(ch.into()))
                .unwrap();
        }
        assert_eq!(buf.text, "にほんご。");
        assert!(buf.raw.is_empty());

        // 1b) Pending 'n' + 'k' -> 'ん' + raw 'k', then CommitRaw on trailing 'n'.
        let mut nbuf = PreeditBuffer::default();
        nbuf = pool.apply_preedit_edit(&nbuf, PreeditOp::InsertChar("n".into())).unwrap();
        assert_eq!(nbuf.raw, "n");
        let nbuf_k = pool.apply_preedit_edit(&nbuf, PreeditOp::InsertChar("k".into())).unwrap();
        assert_eq!(nbuf_k.text, "ん");
        assert_eq!(nbuf_k.raw, "k");
        let nbuf_commit = pool.apply_preedit_edit(&nbuf, PreeditOp::CommitRaw).unwrap();
        assert_eq!(nbuf_commit.text, "ん");

        // 2) Segmenter: segments multi-clause reading & respects locked_splits.
        let reading = "きょうはいいてんきです";
        let segs = pool.segment_text(reading, 0, &[]).unwrap();
        assert!(segs.len() >= 2, "expected multi-segment split, got {segs:?}");
        assert_eq!(segs.iter().map(|s| s.reading.as_str()).collect::<String>(), reading);

        let locked = vec!["きょうは".len()];
        let segs_locked = pool.segment_text(reading, 0, &locked).unwrap();
        assert_eq!(segs_locked[0].reading, "きょうは");
        assert!(segs_locked[0].locked);

        // 3) Converter: prediction while composing (including multi-clause readings)
        //    + full multi-segment conversion + single-segment whole-sentence fallback.
        let suggest_long = pool
            .convert_request(&ConvertRequest {
                segments: vec![Segment {
                    reading: "きょうはいいてんきなのでさんぽにいきたい".into(),
                    start_byte: 0,
                    end_byte: "きょうはいいてんきなのでさんぽにいきたい".len(),
                    locked: false,
                }],
                active_segment: 0,
                surrounding_text: None,
                surrounding_cursor: 0,
                epoch: 0,
                is_suggest: true,
                mode: InputMode::Hiragana,
            })
            .unwrap();
        assert!(
            suggest_long.segment_candidates[0]
                .iter()
                .any(|c| c.text.contains("天気")),
            "expected realtime kanji suggestion for long sentence, got {:?}",
            suggest_long.segment_candidates[0]
        );
        let suggest_out = pool
            .convert_request(&ConvertRequest {
                segments: vec![Segment {
                    reading: "きょうは".into(),
                    start_byte: 0,
                    end_byte: "きょうは".len(),
                    locked: false,
                }],
                active_segment: 0,
                surrounding_text: None,
                surrounding_cursor: 0,
                epoch: 0,
                is_suggest: true,
                mode: InputMode::Hiragana,
            })
            .unwrap();
        assert!(!suggest_out.segment_candidates[0].is_empty(), "expected mozc suggest candidates");
        assert_eq!(suggest_out.candidate_paging.as_ref().map(|p| p.unfocused), Some(true));

        let out = pool
            .convert_request(&ConvertRequest {
                segments: segs.clone(),
                active_segment: 0,
                surrounding_text: None,
                surrounding_cursor: 0,
                epoch: 1,
                is_suggest: false,
                mode: InputMode::Hiragana,
            })
            .unwrap();
        assert!(
            out.segment_candidates[0].iter().any(|c| c.text.contains("今日")),
            "segs={segs:?} cands0={:?}",
            out.segment_candidates[0]
        );
        assert!(
            out.segment_candidates[1].len() > 1,
            "expected candidates for 2nd segment too, got {:?}",
            out.segment_candidates[1]
        );
        assert!(out.candidate_paging.is_some());
        assert_eq!(
            out.candidate_paging.as_ref().and_then(|p| p.total_count),
            None,
            "multi-page converter output should let KeybayCandidateList paginate by page_size"
        );
        let hashi_out = pool
            .convert_request(&ConvertRequest {
                segments: vec![Segment {
                    reading: "はし".into(),
                    start_byte: 0,
                    end_byte: "はし".len(),
                    locked: false,
                }],
                active_segment: 0,
                surrounding_text: None,
                surrounding_cursor: 0,
                epoch: 2,
                is_suggest: false,
                mode: InputMode::Hiragana,
            })
            .unwrap();
        assert_eq!(hashi_out.page_size, Some(9));
        let hashi_cands = &hashi_out.segment_candidates[0];
        assert!(hashi_cands.len() > 9, "expected multi-page candidates for はし");
        for c in hashi_cands {
            if let Some(comment) = &c.comment {
                assert!(
                    comment.chars().count() <= 20,
                    "inline Candidate.comment unexpectedly huge for {}: {:?}",
                    c.text,
                    comment
                );
            }
            if let Some(meaning) = &c.meaning {
                assert!(meaning.lines().count() <= 3, "meaning too tall: {meaning:?}");
            }
        }
        pool.on_commit_segments(&[CommittedSegment {
            reading: "きょうは".into(),
            surface: "今日は".into(),
        }])
        .unwrap();
    }

    #[test]
    fn extract_usage_dictionary_moves_to_meaning_not_inline_comment() {
        let cw = commands::CandidateWindow {
            candidate: vec![commands::candidate_window::Candidate {
                index: 0,
                value: "橋".to_string(),
                id: Some(1),
                information_id: Some(7),
                annotation: Some(commands::Annotation {
                    description: Some("名".to_string()),
                    shortcut: Some("1".to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            usages: Some(commands::InformationList {
                information: vec![commands::Information {
                    id: Some(7),
                    title: Some("橋".to_string()),
                    description: Some(
                        "川などの両岸を結んで渡るようにした構築物。「―をかける」".to_string(),
                    ),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        let ex = extract_mozc_cw_candidates(&cw, "はし", 0);
        assert_eq!(ex.candidates.len(), 1);
        let c = &ex.candidates[0];
        assert_eq!(c.comment.as_deref(), Some("[名]"));
        let meaning = c.meaning.as_deref().expect("usage should go to meaning");
        assert!(meaning.contains("川などの両岸"));
        assert!(meaning.lines().count() <= 3);
        assert!(meaning.lines().all(|l| l.chars().count() <= 27));
    }

    #[test]
    fn fallback_candidates_preserve_converted_preedit_surface() {
        let cands = fallback_candidates_for_segment("きょう", Some("今日"));
        assert_eq!(cands.len(), 2);
        assert_eq!(cands[0].text, "今日");
        assert_eq!(cands[1].text, "きょう");

        let raw_only = fallback_candidates_for_segment("きょう", Some("きょう"));
        assert_eq!(raw_only.len(), 1);
        assert_eq!(raw_only[0].text, "きょう");
    }

    #[test]
    fn detects_mozc_session_failure_error_code() {
        let expired = commands::Output {
            error_code: Some(commands::output::ErrorCode::SessionFailure as i32),
            ..Default::default()
        };
        assert!(is_session_failure(&expired));
        assert!(!is_session_failure(&commands::Output::default()));
    }
}

fn is_session_failure(out: &commands::Output) -> bool {
    out.error_code == Some(commands::output::ErrorCode::SessionFailure as i32)
}

fn fallback_candidates_for_segment(
    reading: &str,
    fallback_surface: Option<&str>,
) -> Vec<Candidate> {
    let mut out = Vec::new();
    if let Some(surface) = fallback_surface.filter(|s| !s.is_empty()) {
        out.push(Candidate {
            text: surface.to_string(),
            reading: reading.to_string(),
            comment: None,
            meaning: None,
            source: "mozc".to_string(),
            score: 1.0,
            id: None,
        });
    }
    if out.first().map(|c| c.text.as_str()) != Some(reading) {
        out.push(Candidate {
            text: reading.to_string(),
            reading: reading.to_string(),
            comment: None,
            meaning: None,
            source: "mozc".to_string(),
            score: 0.1,
            id: None,
        });
    }
    out
}
