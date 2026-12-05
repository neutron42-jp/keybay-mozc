use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SlotKind {
    Keymap,
    Preedit,
    Segmenter,
    Converter,
    Layout,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelectOption {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConfigFieldKind {
    Toggle { default: bool },
    IntRange { min: i64, max: i64, step: i64, default: i64 },
    FloatRange { min: f64, max: f64, step: f64, default: f64 },
    Select { options: Vec<SelectOption>, default: String },
    Text { default: String },
    FilePath { default: String },
    Keybind { default: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigField {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    pub spec: ConfigFieldKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomAction {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConfigSchema {
    pub plugin_id: String,
    pub display_name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub fields: Vec<ConfigField>,
    #[serde(default)]
    pub custom_actions: Vec<CustomAction>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginMetadata {
    pub id: String,
    pub name: String,
    pub version: String,
    pub provides: Vec<SlotKind>,
    pub config_schema: ConfigSchema,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    #[serde(rename = "super")]
    pub super_key: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawKeyEvent {
    pub keysym: u32,
    pub keycode: u32,
    pub modifiers: Modifiers,
    #[serde(rename = "isRelease")]
    pub is_release: bool,
    #[serde(rename = "isRepeat")]
    pub is_repeat: bool,
    #[serde(rename = "timestampMs")]
    pub timestamp_ms: u64,
    pub utf8: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreeditBuffer {
    pub raw: String,
    pub text: String,
    pub cursor_char: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value")]
pub enum PreeditOp {
    InsertChar(String),
    Backspace,
    Delete,
    MoveCursor(i32),
    CommitRaw,
    Clear,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segment {
    pub reading: String,
    pub start_byte: usize,
    pub end_byte: usize,
    pub locked: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Candidate {
    pub text: String,
    pub reading: String,
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meaning: Option<String>,
    pub source: String,
    pub score: f32,
    #[serde(default)]
    pub id: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommittedSegment {
    pub reading: String,
    pub surface: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConvertRequest {
    pub segments: Vec<Segment>,
    pub active_segment: usize,
    pub surrounding_text: Option<String>,
    pub surrounding_cursor: u32,
    pub epoch: u64,
    pub is_suggest: bool,
    #[serde(default)]
    pub mode: InputMode,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ConvertOutput {
    pub segment_candidates: Vec<Vec<Candidate>>,
    #[serde(default)]
    pub async_pending: bool,
    #[serde(default)]
    pub candidate_paging: Option<CandidatePagingInfo>,
    #[serde(default)]
    pub preedit_spans: Option<Vec<StyledSpan>>,
    #[serde(default)]
    pub preedit_cursor_byte: Option<usize>,
    #[serde(default)]
    pub live_commit_text: Option<String>,
    #[serde(default)]
    pub reading_preview: Option<ReadingPreview>,
    #[serde(default)]
    pub typed_keys: Option<String>,
    #[serde(default)]
    pub prompt_hint: Option<String>,
    #[serde(default)]
    pub candidate_meaning: Option<String>,
    #[serde(default)]
    pub page_size: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StyledSpan {
    pub text: String,
    pub highlight: bool,
    pub underline: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletionRange {
    pub offset: i32,
    pub length: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputMode {
    #[default]
    Hiragana,
    Katakana,
    HalfKatakana,
    FullAlpha,
    HalfAlpha,
    Direct,
    Custom(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TranslitTarget {
    Hiragana,
    Katakana,
    HalfKatakana,
    FullAlpha,
    HalfAlpha,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionPhase {
    #[default]
    Idle,
    Composing,
    Converting,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Intent {
    ImeOn,
    ImeOff,
    ImeToggle,
    InputChar { text: String },
    RawKey { key: RawKeyEvent },
    InsertSpace { #[serde(default)] halfwidth: bool },
    Backspace,
    Delete,
    MoveCursor { delta: i32 },
    CursorHome,
    CursorEnd,
    StartConvert,
    PredictAndConvert,
    NextCandidate,
    PrevCandidate,
    SelectCandidate { index: usize },
    SelectPageCandidate { page_index: usize },
    SelectCandidateById { id: i32 },
    NextPage,
    PrevPage,
    MoveSegment { delta: i32 },
    FocusFirstSegment,
    FocusLastSegment,
    ResizeSegment { delta: i32 },
    CommitAll,
    CommitFirstSegment,
    CommitRaw,
    CommitText { text: String },
    Cancel,
    ClearAll,
    Undo,
    Reconvert,
    Transliterate { target: TranslitTarget },
    SetMode { mode: InputMode },
    SetCustomState { data: serde_json::Value },
    MergeAsyncCandidates {
        epoch: u64,
        segment_idx: usize,
        candidates: Vec<Candidate>,
        replace: bool,
    },
    NoOp,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadingPreview {
    #[serde(default)]
    pub before: String,
    #[serde(default)]
    pub focus: String,
    #[serde(default)]
    pub after: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidatePagingInfo {
    pub total_count: Option<u32>,
    pub page_offset: u32,
    pub has_prev: Option<bool>,
    pub has_next: Option<bool>,
    pub footer_label: Option<String>,
    #[serde(default)]
    pub unfocused: bool,
    #[serde(default)]
    pub selection_labels: Vec<String>,
    #[serde(default)]
    pub numbered: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionState {
    pub session_id: u64,
    pub epoch: u64,
    pub phase: SessionPhase,
    pub mode: InputMode,
    pub preedit: PreeditBuffer,
    pub preedit_spans: Option<Vec<StyledSpan>>,
    pub preedit_cursor_byte: Option<usize>,
    pub segments: Vec<Segment>,
    pub locked_splits: Vec<usize>,
    pub active_segment: usize,
    pub segment_candidates: Vec<Vec<Candidate>>,
    pub selected_candidate: Vec<usize>,
    pub page_size: usize,
    #[serde(default)]
    pub candidate_paging: Option<CandidatePagingInfo>,
    #[serde(default)]
    pub reading_preview: Option<ReadingPreview>,
    #[serde(default)]
    pub typed_keys: Option<String>,
    #[serde(default)]
    pub prompt_hint: Option<String>,
    #[serde(default)]
    pub candidate_meaning: Option<String>,
    #[serde(default)]
    pub mode_popup_ms: Option<u32>,
    pub surrounding_text: Option<String>,
    pub surrounding_cursor: u32,
    pub surrounding_anchor: u32,
    pub custom_data: serde_json::Value,
}

impl SessionState {
    pub fn clear_composition(&mut self) {
        self.phase = SessionPhase::Idle;
        self.preedit = PreeditBuffer::default();
        self.preedit_spans = None;
        self.preedit_cursor_byte = None;
        self.segments.clear();
        self.locked_splits.clear();
        self.active_segment = 0;
        self.segment_candidates.clear();
        self.selected_candidate.clear();
        self.candidate_paging = None;
        self.reading_preview = None;
        self.typed_keys = None;
        self.prompt_hint = None;
        self.candidate_meaning = None;
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionIntentOutcome {
    pub consumed: bool,
    pub commit_text: Option<String>,
    pub deletion_range: Option<DeletionRange>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SessionIntentContextOwned {
    pub preedit_id: String,
    pub segmenter_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeModuleManifest {
    pub plugins: Vec<PluginMetadata>,
}
