use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::ipc::MozcIpcClient;
use crate::proto::mozc::{commands, config as mcfg};
use crate::types::{
    ConfigField, ConfigFieldKind, ConfigSchema, CustomAction, SelectOption,
};

const MOZC_TOOL_CANDIDATES: &[&str] = &[
    "/usr/libexec/fcitx5-mozc/mozc_tool",
    "/usr/libexec/mozc/mozc_tool",
];

/// Request-level options synced to `mozc_server` via `SET_REQUEST` on each session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MozcRequestPrefs {
    pub page_size: u32,
    pub kana_modifier_insensitive_conversion: bool,
    pub space_on_alphanumeric: i32,
    pub language_aware_input: i32,
    pub update_input_mode_from_surrounding_text: bool,
}

impl Default for MozcRequestPrefs {
    fn default() -> Self {
        Self {
            page_size: 9,
            kana_modifier_insensitive_conversion: false,
            space_on_alphanumeric:
                commands::request::SpaceOnAlphanumeric::SpaceOrConvertKeepingComposition as i32,
            language_aware_input:
                commands::request::LanguageAwareInputBehavior::DefaultLanguageAwareBehavior as i32,
            update_input_mode_from_surrounding_text: true,
        }
    }
}

impl MozcRequestPrefs {
    pub fn from_converter_json(v: &serde_json::Value) -> Self {
        let mut prefs = Self::default();
        if let Some(ps) = v.get("page_size").and_then(|x| x.as_u64()) {
            prefs.page_size = (ps as u32).clamp(1, 9);
        }
        if let Some(b) = v
            .get("use_kana_modifier_insensitive_conversion")
            .and_then(|x| x.as_bool())
        {
            prefs.kana_modifier_insensitive_conversion = b;
        }
        if let Some(s) = v.get("space_on_alphanumeric").and_then(|x| x.as_str())
            && let Some(val) = commands::request::SpaceOnAlphanumeric::from_str_name(s)
        {
            prefs.space_on_alphanumeric = val as i32;
        }
        if let Some(s) = v.get("language_aware_input").and_then(|x| x.as_str())
            && let Some(val) = commands::request::LanguageAwareInputBehavior::from_str_name(s)
        {
            prefs.language_aware_input = val as i32;
        }
        if let Some(b) = v
            .get("update_input_mode_from_surrounding_text")
            .and_then(|x| x.as_bool())
        {
            prefs.update_input_mode_from_surrounding_text = b;
        }
        prefs
    }
}

/// Fetches the live `mozc.config.Config` if `.session.ipc` exists and responds.
pub fn fetch_live_config_if_running(client: &MozcIpcClient) -> Option<mcfg::Config> {
    if !client.session_ipc_path().exists() {
        return None;
    }
    fetch_live_config(client).ok()
}

/// Fetches `mozc.config.Config` via `GET_CONFIG`.
pub fn fetch_live_config(client: &MozcIpcClient) -> Result<mcfg::Config> {
    let input = commands::Input {
        r#type: commands::input::CommandType::GetConfig as i32,
        ..Default::default()
    };
    let out = client.call(&input)?;
    out.config
        .ok_or_else(|| anyhow::anyhow!("mozc GET_CONFIG returned no config payload"))
}

fn opt(value: &str, label: &str) -> SelectOption {
    SelectOption {
        value: value.to_string(),
        label: label.to_string(),
    }
}

fn mozc_field_scope(cat: &str, key: &str) -> Option<String> {
    if matches!(cat, "Dictionary" | "Privacy & Learning")
        || matches!(
            key,
            "use_history_suggest"
                | "use_dictionary_suggest"
                | "use_auto_dictionary_suggestion"
                | "check_default"
                | "verbose_level"
        )
    {
        Some("module".to_string())
    } else {
        None
    }
}

fn toggle_field(key: &str, label: &str, cat: &str, desc: &str, default: bool) -> ConfigField {
    ConfigField {
        key: key.to_string(),
        label: label.to_string(),
        description: Some(format!("[{cat}] {desc}")),
        scope: mozc_field_scope(cat, key),
        spec: ConfigFieldKind::Toggle { default },
    }
}

fn select_field(
    key: &str,
    label: &str,
    cat: &str,
    desc: &str,
    options: Vec<SelectOption>,
    default: String,
) -> ConfigField {
    let valid = options.iter().any(|o| o.value == default);
    let safe_default = if valid {
        default
    } else {
        options.first().map(|o| o.value.clone()).unwrap_or(default)
    };
    ConfigField {
        key: key.to_string(),
        label: label.to_string(),
        description: Some(format!("[{cat}] {desc}")),
        scope: mozc_field_scope(cat, key),
        spec: ConfigFieldKind::Select {
            options,
            default: safe_default,
        },
    }
}

fn int_field(
    key: &str,
    label: &str,
    cat: &str,
    desc: &str,
    min: i64,
    max: i64,
    step: i64,
    default: i64,
) -> ConfigField {
    ConfigField {
        key: key.to_string(),
        label: label.to_string(),
        description: Some(format!("[{cat}] {desc}")),
        scope: mozc_field_scope(cat, key),
        spec: ConfigFieldKind::IntRange {
            min,
            max,
            step,
            default: default.clamp(min, max),
        },
    }
}

fn find_char_form_rule<'a>(
    rules: &'a [mcfg::config::CharacterFormRule],
    group: &str,
) -> Option<&'a mcfg::config::CharacterFormRule> {
    rules.iter().find(|r| r.group.as_deref() == Some(group))
}

fn set_char_form_rule(
    rules: &mut Vec<mcfg::config::CharacterFormRule>,
    group: &str,
    preedit: Option<mcfg::config::CharacterForm>,
    conversion: Option<mcfg::config::CharacterForm>,
) {
    if let Some(existing) = rules.iter_mut().find(|r| r.group.as_deref() == Some(group)) {
        if let Some(p) = preedit {
            existing.preedit_character_form = Some(p as i32);
        }
        if let Some(c) = conversion {
            existing.conversion_character_form = Some(c as i32);
        }
    } else {
        rules.push(mcfg::config::CharacterFormRule {
            group: Some(group.to_string()),
            preedit_character_form: preedit.map(|v| v as i32),
            conversion_character_form: conversion.map(|v| v as i32),
        });
    }
}

/// Builds the full `mozc.converter` ConfigSchema seeded with live `mozc_server` config values if available.
pub fn mozc_converter_schema(live: Option<&mcfg::Config>) -> ConfigSchema {
    let base = live.cloned().unwrap_or_default();

    let preedit_method = base
        .preedit_method
        .and_then(|v| mcfg::config::PreeditMethod::try_from(v).ok())
        .unwrap_or(mcfg::config::PreeditMethod::Roman)
        .as_str_name()
        .to_string();

    let session_keymap = base
        .session_keymap
        .and_then(|v| mcfg::config::SessionKeymap::try_from(v).ok())
        .unwrap_or(mcfg::config::SessionKeymap::Msime)
        .as_str_name()
        .to_string();

    let overlay_henkan_muhenkan = base
        .overlay_keymaps
        .contains(&(mcfg::config::SessionKeymap::OverlayHenkanMuhenkanToImeOnOff as i32));

    let punctuation_method = base
        .punctuation_method
        .and_then(|v| mcfg::config::PunctuationMethod::try_from(v).ok())
        .unwrap_or(mcfg::config::PunctuationMethod::ToutenKuten)
        .as_str_name()
        .to_string();

    let symbol_method = base
        .symbol_method
        .and_then(|v| mcfg::config::SymbolMethod::try_from(v).ok())
        .unwrap_or(mcfg::config::SymbolMethod::CornerBracketMiddleDot)
        .as_str_name()
        .to_string();

    let space_form = base
        .space_character_form
        .and_then(|v| mcfg::config::FundamentalCharacterForm::try_from(v).ok())
        .unwrap_or(mcfg::config::FundamentalCharacterForm::FundamentalInputMode)
        .as_str_name()
        .to_string();

    let selection_shortcut = base
        .selection_shortcut
        .and_then(|v| mcfg::config::SelectionShortcut::try_from(v).ok())
        .unwrap_or(mcfg::config::SelectionShortcut::Shortcut123456789)
        .as_str_name()
        .to_string();

    let shift_mode_switch = base
        .shift_key_mode_switch
        .and_then(|v| mcfg::config::ShiftKeyModeSwitch::try_from(v).ok())
        .unwrap_or(mcfg::config::ShiftKeyModeSwitch::AsciiInputMode)
        .as_str_name()
        .to_string();

    let numpad_form = base
        .numpad_character_form
        .and_then(|v| mcfg::config::NumpadCharacterForm::try_from(v).ok())
        .unwrap_or(mcfg::config::NumpadCharacterForm::NumpadHalfWidth)
        .as_str_name()
        .to_string();

    let auto_conv_mask = base.auto_conversion_key.unwrap_or(13);

    let yen_sign = base
        .yen_sign_character
        .and_then(|v| mcfg::config::YenSignCharacter::try_from(v).ok())
        .unwrap_or(mcfg::config::YenSignCharacter::YenSign)
        .as_str_name()
        .to_string();

    let history_level = base
        .history_learning_level
        .and_then(|v| mcfg::config::HistoryLearningLevel::try_from(v).ok())
        .unwrap_or(mcfg::config::HistoryLearningLevel::DefaultHistory)
        .as_str_name()
        .to_string();

    let char_form_val = |group: &str, is_preedit: bool, fallback: mcfg::config::CharacterForm| {
        find_char_form_rule(&base.character_form_rules, group)
            .and_then(|r| {
                if is_preedit {
                    r.preedit_character_form
                } else {
                    r.conversion_character_form
                }
            })
            .and_then(|v| mcfg::config::CharacterForm::try_from(v).ok())
            .unwrap_or(fallback)
            .as_str_name()
            .to_string()
    };

    let char_form_options = vec![
        opt("HALF_WIDTH", "Halfwidth (半角)"),
        opt("FULL_WIDTH", "Fullwidth (全角)"),
        opt("LAST_FORM", "Last Used Form"),
        opt("NO_CONVERSION", "Do Not Convert"),
    ];

    let fields = vec![
        // ---- General ----
        select_field(
            "preedit_method",
            "Input Method (Preedit)",
            "General",
            "Choose between Romaji input and direct Kana input inside mozc_server",
            vec![opt("ROMAN", "Romaji"), opt("KANA", "Kana")],
            preedit_method,
        ),
        select_field(
            "session_keymap",
            "Mozc Keymap Preset",
            "General",
            "Keymap style used inside mozc_server session handling",
            vec![
                opt("MSIME", "MS-IME"),
                opt("ATOK", "ATOK"),
                opt("KOTOERI", "Kotoeri (macOS)"),
                opt("CHROMEOS", "ChromeOS"),
                opt("MOBILE", "Mobile"),
                opt("CUSTOM", "Custom Keymap Table"),
                opt("NONE", "System Default (None)"),
            ],
            session_keymap,
        ),
        toggle_field(
            "overlay_henkan_muhenkan_ime",
            "Henkan / Muhenkan IME Overlay Keymap",
            "General",
            "Overlay Henkan = IME On and Muhenkan = IME Off on top of active Mozc keymap",
            overlay_henkan_muhenkan,
        ),
        select_field(
            "punctuation_method",
            "Punctuation Style",
            "General",
            "Characters inserted for Japanese comma/period keys",
            vec![
                opt("TOUTEN_KUTEN", "、。 (Touten / Kuten)"),
                opt("COMMA_PERIOD", "，． (Fullwidth Comma / Period)"),
                opt("TOUTEN_PERIOD", "、． (Touten / Fullwidth Period)"),
                opt("COMMA_KUTEN", "，。 (Fullwidth Comma / Kuten)"),
            ],
            punctuation_method,
        ),
        select_field(
            "symbol_method",
            "Symbol / Bracket Style",
            "General",
            "Characters inserted for bracket and slash keys",
            vec![
                opt("CORNER_BRACKET_MIDDLE_DOT", "「」 ・ (Corner Bracket / Middle Dot)"),
                opt("SQUARE_BRACKET_SLASH", "［］ ／ (Square Bracket / Slash)"),
                opt("CORNER_BRACKET_SLASH", "「」 ／ (Corner Bracket / Slash)"),
                opt("SQUARE_BRACKET_MIDDLE_DOT", "［］ ・ (Square Bracket / Middle Dot)"),
            ],
            symbol_method,
        ),
        select_field(
            "space_character_form",
            "Space Key Character Width",
            "General",
            "Width of space character inserted when composing",
            vec![
                opt("FUNDAMENTAL_INPUT_MODE", "Follow Input Mode"),
                opt("FUNDAMENTAL_FULL_WIDTH", "Always Fullwidth (全角)"),
                opt("FUNDAMENTAL_HALF_WIDTH", "Always Halfwidth (半角)"),
            ],
            space_form,
        ),
        select_field(
            "selection_shortcut",
            "Candidate Selection Shortcut",
            "General",
            "Direct key labels shown next to candidates",
            vec![
                opt("SHORTCUT_123456789", "1 - 9"),
                opt("SHORTCUT_ASDFGHJKL", "A S D F G H J K L"),
                opt("NO_SHORTCUT", "Disabled"),
            ],
            selection_shortcut,
        ),
        int_field(
            "page_size",
            "Candidates Per Page",
            "General",
            "Number of candidates displayed per candidate window page (Mozc Request)",
            1,
            9,
            1,
            9,
        ),
        toggle_field(
            "use_mode_indicator",
            "Show Mozc Mode Indicator",
            "General",
            "Enable Mozc native mode indicator preference",
            base.use_mode_indicator.unwrap_or(true),
        ),
        // ---- Input & Key Behavior ----
        select_field(
            "shift_key_mode_switch",
            "Input with Shift Key",
            "Input & Key Behavior",
            "Mode entered while typing uppercase alphabet with Shift",
            vec![
                opt("ASCII_INPUT_MODE", "Alphanumeric (MS-IME / ATOK style)"),
                opt("KATAKANA_INPUT_MODE", "Katakana (Kotoeri style)"),
                opt("OFF", "Off (Case-insensitive Hiragana)"),
            ],
            shift_mode_switch,
        ),
        select_field(
            "numpad_character_form",
            "Numpad Character Width",
            "Input & Key Behavior",
            "Fullwidth vs halfwidth handling for numeric keypad input",
            vec![
                opt("NUMPAD_HALF_WIDTH", "Always Halfwidth"),
                opt("NUMPAD_FULL_WIDTH", "Always Fullwidth"),
                opt("NUMPAD_INPUT_MODE", "Follow Input Mode"),
                opt("NUMPAD_DIRECT_INPUT", "Direct Input"),
            ],
            numpad_form,
        ),
        toggle_field(
            "use_auto_conversion",
            "Auto-Conversion on Trigger Keys",
            "Input & Key Behavior",
            "Automatically trigger conversion when typing enabled punctuation below",
            base.use_auto_conversion.unwrap_or(false),
        ),
        toggle_field(
            "auto_conversion_kuten",
            "Auto-Convert on 。 (Kuten)",
            "Input & Key Behavior",
            "Trigger auto-conversion when 。 is entered",
            (auto_conv_mask & (mcfg::config::AutoConversionKey::AutoConversionKuten as u32)) != 0,
        ),
        toggle_field(
            "auto_conversion_touten",
            "Auto-Convert on 、 (Touten)",
            "Input & Key Behavior",
            "Trigger auto-conversion when 、 is entered",
            (auto_conv_mask & (mcfg::config::AutoConversionKey::AutoConversionTouten as u32)) != 0,
        ),
        toggle_field(
            "auto_conversion_question_mark",
            "Auto-Convert on ？ (Question Mark)",
            "Input & Key Behavior",
            "Trigger auto-conversion when ？ is entered",
            (auto_conv_mask
                & (mcfg::config::AutoConversionKey::AutoConversionQuestionMark as u32))
                != 0,
        ),
        toggle_field(
            "auto_conversion_exclamation_mark",
            "Auto-Convert on ！ (Exclamation Mark)",
            "Input & Key Behavior",
            "Trigger auto-conversion when ！ is entered",
            (auto_conv_mask
                & (mcfg::config::AutoConversionKey::AutoConversionExclamationMark as u32))
                != 0,
        ),
        toggle_field(
            "auto_switch_composition_mode",
            "Auto-Switch Composition Mode",
            "Input & Key Behavior",
            "Automatically switch mode on matching context/application transitions",
            base.auto_switch_composition_mode.unwrap_or(true),
        ),
        toggle_field(
            "use_kana_modifier_insensitive_conversion",
            "Kana Modifier-Insensitive Conversion",
            "Input & Key Behavior",
            "Match voiced/semi-voiced/small kana without modifiers (e.g. かつこう → 学校)",
            base.use_kana_modifier_insensitive_conversion.unwrap_or(false),
        ),
        toggle_field(
            "use_typing_correction",
            "Romaji Typing Correction",
            "Input & Key Behavior",
            "Fix common adjacent-key typos automatically (e.g. sunkai → 深海)",
            base.use_typing_correction.unwrap_or(false),
        ),
        select_field(
            "yen_sign_character",
            "Yen Key Character",
            "Input & Key Behavior",
            "Interpret Yen key on JIS layout as Yen sign (¥) or backslash (\\)",
            vec![
                opt("YEN_SIGN", "Yen Sign (¥)"),
                opt("BACKSLASH", "Backslash (\\)"),
            ],
            yen_sign,
        ),
        toggle_field(
            "use_japanese_layout",
            "Force Japanese Keyboard Layout",
            "Input & Key Behavior",
            "Interpret layout rules as Japanese 106/109 keyboard inside Mozc",
            base.use_japanese_layout.unwrap_or(false),
        ),
        toggle_field(
            "use_keyboard_to_change_preedit_method",
            "Allow Romaji/Kana Hardware Toggle Key",
            "Input & Key Behavior",
            "Allow hardware Romaji key events to toggle Romaji/Kana preedit method",
            base.use_keyboard_to_change_preedit_method.unwrap_or(false),
        ),
        int_field(
            "composing_timeout_threshold_msec",
            "Key Toggle Timeout (ms)",
            "Input & Key Behavior",
            "Timeout before finalizing toggle-flick composition (0 disables timeout)",
            0,
            10000,
            100,
            base.composing_timeout_threshold_msec.unwrap_or(0) as i64,
        ),
        // ---- Character Form ----
        select_field(
            "char_form_katakana_conversion",
            "Katakana Conversion Form",
            "Character Form",
            "Fullwidth/halfwidth character form for Katakana (ア)",
            char_form_options.clone(),
            char_form_val("ア", false, mcfg::config::CharacterForm::FullWidth),
        ),
        select_field(
            "char_form_alpha_conversion",
            "Alphabet Conversion Form",
            "Character Form",
            "Conversion character form for Latin alphabet (A)",
            char_form_options.clone(),
            char_form_val("A", false, mcfg::config::CharacterForm::LastForm),
        ),
        select_field(
            "char_form_alpha_preedit",
            "Alphabet Preedit Form",
            "Character Form",
            "Preedit character form for Latin alphabet (A)",
            char_form_options.clone(),
            char_form_val("A", true, mcfg::config::CharacterForm::FullWidth),
        ),
        select_field(
            "char_form_number_conversion",
            "Number Conversion Form",
            "Character Form",
            "Conversion character form for digits (0)",
            char_form_options.clone(),
            char_form_val("0", false, mcfg::config::CharacterForm::LastForm),
        ),
        select_field(
            "char_form_number_preedit",
            "Number Preedit Form",
            "Character Form",
            "Preedit character form for digits (0)",
            char_form_options,
            char_form_val("0", true, mcfg::config::CharacterForm::FullWidth),
        ),
        // ---- Dictionary ----
        toggle_field(
            "use_date_conversion",
            "Date & Time Conversion",
            "Dictionary",
            "Convert keywords such as きょう or いま into formatted dates/times",
            base.use_date_conversion.unwrap_or(true),
        ),
        toggle_field(
            "use_single_kanji_conversion",
            "Single Kanji & Unicode Conversion",
            "Dictionary",
            "Include single kanji readings and Unicode variants",
            base.use_single_kanji_conversion.unwrap_or(true),
        ),
        toggle_field(
            "use_symbol_conversion",
            "Symbol Conversion",
            "Dictionary",
            "Convert readings like きごう or やじるし into symbols",
            base.use_symbol_conversion.unwrap_or(true),
        ),
        toggle_field(
            "use_number_conversion",
            "Number Formatting Conversion",
            "Dictionary",
            "Convert numerals to kanji numerals, circled numbers, etc.",
            base.use_number_conversion.unwrap_or(true),
        ),
        toggle_field(
            "use_emoticon_conversion",
            "Emoticon (Kaomoji) Conversion",
            "Dictionary",
            "Include kaomoji candidates for readings like かお or えがお",
            base.use_emoticon_conversion.unwrap_or(true),
        ),
        toggle_field(
            "use_calculator",
            "Built-in Calculator",
            "Dictionary",
            "Evaluate arithmetic expressions (e.g. 1+2=) as conversion candidates",
            base.use_calculator.unwrap_or(true),
        ),
        toggle_field(
            "use_t13n_conversion",
            "Katakana / Alphabet Transliteration",
            "Dictionary",
            "Include halfwidth/fullwidth transliteration candidates",
            base.use_t13n_conversion.unwrap_or(true),
        ),
        toggle_field(
            "use_zip_code_conversion",
            "Japanese Postal Code Lookup",
            "Dictionary",
            "Convert Japanese 7-digit postal codes into addresses",
            base.use_zip_code_conversion.unwrap_or(true),
        ),
        toggle_field(
            "use_spelling_correction",
            "Spelling / Usage Correction",
            "Dictionary",
            "Offer corrected readings/spellings when common mistakes are detected",
            base.use_spelling_correction.unwrap_or(true),
        ),
        toggle_field(
            "use_emoji_conversion",
            "Emoji Conversion",
            "Dictionary",
            "Convert Japanese words into matching Unicode emoji (e.g. いぬ → 🐶)",
            base.use_emoji_conversion.unwrap_or(false),
        ),
        toggle_field(
            "use_local_usage_dictionary",
            "Candidate Usage Information",
            "Dictionary",
            "Attach usage/homophone explanations in candidate metadata",
            base.information_list_config
                .as_ref()
                .and_then(|c| c.use_local_usage_dictionary)
                .unwrap_or(true),
        ),
        // ---- Suggest ----
        toggle_field(
            "use_history_suggest",
            "History-Based Suggestions",
            "Suggest",
            "Prioritize previously committed phrases while typing",
            base.use_history_suggest.unwrap_or(true),
        ),
        toggle_field(
            "use_dictionary_suggest",
            "Dictionary-Based Suggestions",
            "Suggest",
            "Show predictive prefix completions from system & user dictionaries",
            base.use_dictionary_suggest.unwrap_or(true),
        ),
        toggle_field(
            "use_realtime_conversion",
            "Realtime Clause Suggestions",
            "Suggest",
            "Run live multi-clause conversion preview during preedit",
            base.use_realtime_conversion.unwrap_or(true),
        ),
        int_field(
            "suggestions_size",
            "Maximum Suggestions Count",
            "Suggest",
            "Maximum number of predictive suggestions returned by Mozc",
            1,
            9,
            1,
            base.suggestions_size.unwrap_or(3) as i64,
        ),
        // ---- Privacy & Learning ----
        select_field(
            "history_learning_level",
            "User History Learning Level",
            "Privacy & Learning",
            "Control whether Mozc learns new conversions or only reads existing history",
            vec![
                opt("DEFAULT_HISTORY", "Enabled (Read & Learn)"),
                opt("READ_ONLY", "Read-Only (Do Not Learn New)"),
                opt("NO_HISTORY", "Disabled (Ignore History)"),
            ],
            history_level,
        ),
        toggle_field(
            "incognito_mode",
            "Secret / Incognito Mode",
            "Privacy & Learning",
            "Temporarily disable user dictionary, history usage, and learning",
            base.incognito_mode.unwrap_or(false),
        ),
        toggle_field(
            "presentation_mode",
            "Presentation Mode",
            "Privacy & Learning",
            "Temporarily suppress all suggestions (useful while screen sharing)",
            base.presentation_mode.unwrap_or(false),
        ),
        // ---- Advanced & Request ----
        toggle_field(
            "use_cascading_window",
            "Cascading Sub-Candidate Window",
            "Advanced & Request",
            "Prefer cascading window flag in Mozc config",
            base.use_cascading_window.unwrap_or(true),
        ),
        toggle_field(
            "check_default",
            "Check Default IME on Startup",
            "Advanced & Request",
            "Enable Mozc check_default config flag",
            base.check_default.unwrap_or(true),
        ),
        int_field(
            "verbose_level",
            "Server Log Verbosity Level",
            "Advanced & Request",
            "Mozc server vlog verbosity level (0 = default minimal)",
            0,
            10,
            1,
            base.verbose_level.unwrap_or(0) as i64,
        ),
        select_field(
            "space_on_alphanumeric",
            "Space in Alphanumeric Composition",
            "Advanced & Request",
            "Mozc Request policy for Space key inside alphanumeric preedit",
            vec![
                opt(
                    "SPACE_OR_CONVERT_KEEPING_COMPOSITION",
                    "Insert Space & Keep Composition",
                ),
                opt(
                    "SPACE_OR_CONVERT_COMMITTING_COMPOSITION",
                    "Insert Space & Commit Previous",
                ),
                opt("COMMIT", "Commit Composition + Space"),
            ],
            "SPACE_OR_CONVERT_KEEPING_COMPOSITION".to_string(),
        ),
        select_field(
            "language_aware_input",
            "Language-Aware Alphabet Recovery",
            "Advanced & Request",
            "Suggest English words when accidental hiragana is typed (e.g. てｓｔ → test)",
            vec![
                opt("DEFAULT_LANGUAGE_AWARE_BEHAVIOR", "Default"),
                opt("LANGUAGE_AWARE_SUGGESTION", "Add Language-Aware Suggestion"),
                opt("NO_LANGUAGE_AWARE_INPUT", "Disabled"),
            ],
            "DEFAULT_LANGUAGE_AWARE_BEHAVIOR".to_string(),
        ),
        toggle_field(
            "update_input_mode_from_surrounding_text",
            "Auto-Update Input Mode from Surrounding Text",
            "Advanced & Request",
            "Mozc Request flag for surrounding-text input mode updates",
            true,
        ),
    ];

    let custom_actions = vec![
        CustomAction {
            id: "open_config_dialog".into(),
            label: "Mozc Properties (Custom Keymap & Romaji Editor)".into(),
            description: Some(
                "Launch mozc_tool --mode=config_dialog to edit custom keymap/roman tables and inspect Mozc properties".into(),
            ),
            scope: Some("module".into()),
        },
        CustomAction {
            id: "open_dictionary_tool".into(),
            label: "Mozc Dictionary Tool".into(),
            description: Some("Open mozc_tool --mode=dictionary_tool to manage user dictionaries".into()),
            scope: Some("module".into()),
        },
        CustomAction {
            id: "open_word_register_dialog".into(),
            label: "Register Word in Mozc Dictionary".into(),
            description: Some("Open mozc_tool --mode=word_register_dialog to add a new word".into()),
            scope: Some("module".into()),
        },
        CustomAction {
            id: "open_about_dialog".into(),
            label: "About Mozc".into(),
            description: Some("Open mozc_tool --mode=about_dialog".into()),
            scope: Some("module".into()),
        },
        CustomAction {
            id: "clear_user_history".into(),
            label: "Clear Conversion History".into(),
            description: Some("Send CLEAR_USER_HISTORY to mozc_server".into()),
            scope: Some("module".into()),
        },
        CustomAction {
            id: "clear_user_prediction".into(),
            label: "Clear Prediction History".into(),
            description: Some("Send CLEAR_USER_PREDICTION to mozc_server".into()),
            scope: Some("module".into()),
        },
        CustomAction {
            id: "sync_data".into(),
            label: "Sync Dictionary & History to Disk".into(),
            description: Some("Flush mozc_server mutable history/dictionary state with SYNC_DATA".into()),
            scope: Some("module".into()),
        },
        CustomAction {
            id: "reload_server".into(),
            label: "Reload Mozc Config & Dictionaries".into(),
            description: Some("Send RELOAD_AND_WAIT to mozc_server".into()),
            scope: Some("module".into()),
        },
    ];

    ConfigSchema {
        plugin_id: "mozc.converter".into(),
        display_name: "Mozc Converter (mozc_server)".into(),
        description: Some(
            "Full mozc_server Config, Request preferences, and mozc_tool management while keeping Keybay Keymap/Layout modular".into(),
        ),
        fields,
        custom_actions,
    }
}

/// Applies JSON config fields to a mutable `mozc.config.Config` snapshot.
pub fn patch_mozc_config(cfg: &mut mcfg::Config, v: &serde_json::Value) {
    let Some(obj) = v.as_object() else {
        return;
    };

    if let Some(s) = obj.get("preedit_method").and_then(|x| x.as_str())
        && let Some(e) = mcfg::config::PreeditMethod::from_str_name(s)
    {
        cfg.preedit_method = Some(e as i32);
    }
    if let Some(s) = obj.get("session_keymap").and_then(|x| x.as_str())
        && let Some(e) = mcfg::config::SessionKeymap::from_str_name(s)
    {
        cfg.session_keymap = Some(e as i32);
    }
    if let Some(b) = obj
        .get("overlay_henkan_muhenkan_ime")
        .and_then(|x| x.as_bool())
    {
        let overlay_val = mcfg::config::SessionKeymap::OverlayHenkanMuhenkanToImeOnOff as i32;
        if b {
            if !cfg.overlay_keymaps.contains(&overlay_val) {
                cfg.overlay_keymaps.push(overlay_val);
            }
        } else {
            cfg.overlay_keymaps.retain(|&x| x != overlay_val);
        }
    }
    if let Some(s) = obj.get("punctuation_method").and_then(|x| x.as_str())
        && let Some(e) = mcfg::config::PunctuationMethod::from_str_name(s)
    {
        cfg.punctuation_method = Some(e as i32);
    }
    if let Some(s) = obj.get("symbol_method").and_then(|x| x.as_str())
        && let Some(e) = mcfg::config::SymbolMethod::from_str_name(s)
    {
        cfg.symbol_method = Some(e as i32);
    }
    if let Some(s) = obj.get("space_character_form").and_then(|x| x.as_str())
        && let Some(e) = mcfg::config::FundamentalCharacterForm::from_str_name(s)
    {
        cfg.space_character_form = Some(e as i32);
    }
    if let Some(s) = obj.get("selection_shortcut").and_then(|x| x.as_str())
        && let Some(e) = mcfg::config::SelectionShortcut::from_str_name(s)
    {
        cfg.selection_shortcut = Some(e as i32);
    }
    if let Some(b) = obj.get("use_mode_indicator").and_then(|x| x.as_bool()) {
        cfg.use_mode_indicator = Some(b);
    }

    if let Some(s) = obj.get("shift_key_mode_switch").and_then(|x| x.as_str())
        && let Some(e) = mcfg::config::ShiftKeyModeSwitch::from_str_name(s)
    {
        cfg.shift_key_mode_switch = Some(e as i32);
    }
    if let Some(s) = obj.get("numpad_character_form").and_then(|x| x.as_str())
        && let Some(e) = mcfg::config::NumpadCharacterForm::from_str_name(s)
    {
        cfg.numpad_character_form = Some(e as i32);
    }
    if let Some(b) = obj.get("use_auto_conversion").and_then(|x| x.as_bool()) {
        cfg.use_auto_conversion = Some(b);
    }

    // Rebuild bitmask if any auto_conversion_* bit was supplied.
    let mut mask = cfg.auto_conversion_key.unwrap_or(13);
    let bit_pairs = [
        (
            "auto_conversion_kuten",
            mcfg::config::AutoConversionKey::AutoConversionKuten as u32,
        ),
        (
            "auto_conversion_touten",
            mcfg::config::AutoConversionKey::AutoConversionTouten as u32,
        ),
        (
            "auto_conversion_question_mark",
            mcfg::config::AutoConversionKey::AutoConversionQuestionMark as u32,
        ),
        (
            "auto_conversion_exclamation_mark",
            mcfg::config::AutoConversionKey::AutoConversionExclamationMark as u32,
        ),
    ];
    let mut touched_mask = false;
    for (k, bit) in bit_pairs {
        if let Some(b) = obj.get(k).and_then(|x| x.as_bool()) {
            touched_mask = true;
            if b {
                mask |= bit;
            } else {
                mask &= !bit;
            }
        }
    }
    if touched_mask {
        cfg.auto_conversion_key = Some(mask);
    }

    if let Some(b) = obj
        .get("auto_switch_composition_mode")
        .and_then(|x| x.as_bool())
    {
        cfg.auto_switch_composition_mode = Some(b);
    }
    if let Some(b) = obj
        .get("use_kana_modifier_insensitive_conversion")
        .and_then(|x| x.as_bool())
    {
        cfg.use_kana_modifier_insensitive_conversion = Some(b);
    }
    if let Some(b) = obj.get("use_typing_correction").and_then(|x| x.as_bool()) {
        cfg.use_typing_correction = Some(b);
    }
    if let Some(s) = obj.get("yen_sign_character").and_then(|x| x.as_str())
        && let Some(e) = mcfg::config::YenSignCharacter::from_str_name(s)
    {
        cfg.yen_sign_character = Some(e as i32);
    }
    if let Some(b) = obj.get("use_japanese_layout").and_then(|x| x.as_bool()) {
        cfg.use_japanese_layout = Some(b);
    }
    if let Some(b) = obj
        .get("use_keyboard_to_change_preedit_method")
        .and_then(|x| x.as_bool())
    {
        cfg.use_keyboard_to_change_preedit_method = Some(b);
    }
    if let Some(n) = obj
        .get("composing_timeout_threshold_msec")
        .and_then(|x| x.as_i64())
    {
        cfg.composing_timeout_threshold_msec = Some(n.clamp(0, 10000) as i32);
    }

    // Character form rules
    if let Some(s) = obj
        .get("char_form_katakana_conversion")
        .and_then(|x| x.as_str())
        && let Some(e) = mcfg::config::CharacterForm::from_str_name(s)
    {
        set_char_form_rule(&mut cfg.character_form_rules, "ア", None, Some(e));
    }
    let alpha_pre = obj
        .get("char_form_alpha_preedit")
        .and_then(|x| x.as_str())
        .and_then(mcfg::config::CharacterForm::from_str_name);
    let alpha_conv = obj
        .get("char_form_alpha_conversion")
        .and_then(|x| x.as_str())
        .and_then(mcfg::config::CharacterForm::from_str_name);
    if alpha_pre.is_some() || alpha_conv.is_some() {
        set_char_form_rule(&mut cfg.character_form_rules, "A", alpha_pre, alpha_conv);
    }
    let num_pre = obj
        .get("char_form_number_preedit")
        .and_then(|x| x.as_str())
        .and_then(mcfg::config::CharacterForm::from_str_name);
    let num_conv = obj
        .get("char_form_number_conversion")
        .and_then(|x| x.as_str())
        .and_then(mcfg::config::CharacterForm::from_str_name);
    if num_pre.is_some() || num_conv.is_some() {
        set_char_form_rule(&mut cfg.character_form_rules, "0", num_pre, num_conv);
    }

    // Dictionary
    if let Some(b) = obj.get("use_date_conversion").and_then(|x| x.as_bool()) {
        cfg.use_date_conversion = Some(b);
    }
    if let Some(b) = obj
        .get("use_single_kanji_conversion")
        .and_then(|x| x.as_bool())
    {
        cfg.use_single_kanji_conversion = Some(b);
    }
    if let Some(b) = obj.get("use_symbol_conversion").and_then(|x| x.as_bool()) {
        cfg.use_symbol_conversion = Some(b);
    }
    if let Some(b) = obj.get("use_number_conversion").and_then(|x| x.as_bool()) {
        cfg.use_number_conversion = Some(b);
    }
    if let Some(b) = obj.get("use_emoticon_conversion").and_then(|x| x.as_bool()) {
        cfg.use_emoticon_conversion = Some(b);
    }
    if let Some(b) = obj.get("use_calculator").and_then(|x| x.as_bool()) {
        cfg.use_calculator = Some(b);
    }
    if let Some(b) = obj.get("use_t13n_conversion").and_then(|x| x.as_bool()) {
        cfg.use_t13n_conversion = Some(b);
    }
    if let Some(b) = obj.get("use_zip_code_conversion").and_then(|x| x.as_bool()) {
        cfg.use_zip_code_conversion = Some(b);
    }
    if let Some(b) = obj.get("use_spelling_correction").and_then(|x| x.as_bool()) {
        cfg.use_spelling_correction = Some(b);
    }
    if let Some(b) = obj.get("use_emoji_conversion").and_then(|x| x.as_bool()) {
        cfg.use_emoji_conversion = Some(b);
    }
    if let Some(b) = obj
        .get("use_local_usage_dictionary")
        .and_then(|x| x.as_bool())
    {
        let info = cfg
            .information_list_config
            .get_or_insert_with(Default::default);
        info.use_local_usage_dictionary = Some(b);
    }

    // Suggest
    if let Some(b) = obj.get("use_history_suggest").and_then(|x| x.as_bool()) {
        cfg.use_history_suggest = Some(b);
    }
    if let Some(b) = obj.get("use_dictionary_suggest").and_then(|x| x.as_bool()) {
        cfg.use_dictionary_suggest = Some(b);
    }
    if let Some(b) = obj.get("use_realtime_conversion").and_then(|x| x.as_bool()) {
        cfg.use_realtime_conversion = Some(b);
    }
    if let Some(n) = obj.get("suggestions_size").and_then(|x| x.as_u64()) {
        cfg.suggestions_size = Some((n as u32).clamp(1, 9));
    }

    // Privacy & Learning
    if let Some(s) = obj.get("history_learning_level").and_then(|x| x.as_str())
        && let Some(e) = mcfg::config::HistoryLearningLevel::from_str_name(s)
    {
        cfg.history_learning_level = Some(e as i32);
    }
    if let Some(b) = obj.get("incognito_mode").and_then(|x| x.as_bool()) {
        cfg.incognito_mode = Some(b);
    }
    if let Some(b) = obj.get("presentation_mode").and_then(|x| x.as_bool()) {
        cfg.presentation_mode = Some(b);
    }

    // Advanced
    if let Some(b) = obj.get("use_cascading_window").and_then(|x| x.as_bool()) {
        cfg.use_cascading_window = Some(b);
    }
    if let Some(b) = obj.get("check_default").and_then(|x| x.as_bool()) {
        cfg.check_default = Some(b);
    }
    if let Some(n) = obj.get("verbose_level").and_then(|x| x.as_i64()) {
        cfg.verbose_level = Some(n.clamp(0, 10) as i32);
    }
}

/// Syncs `mozc.converter` settings to live `mozc_server` via `GET_CONFIG` -> patch -> `SET_CONFIG`.
/// Only pushes `SET_CONFIG` when `conv_json` contains keys (ignoring empty object) and preserves
/// untouched fields such as `general_config` and custom tables.
pub fn sync_config_to_server(client: &MozcIpcClient, conv_json: &serde_json::Value) -> Result<()> {
    let Some(obj) = conv_json.as_object() else {
        return Ok(());
    };
    if obj.is_empty() {
        return Ok(());
    }

    let mut current = match fetch_live_config(client) {
        Ok(c) => c,
        Err(e) => {
            warn!("mozc GET_CONFIG failed during sync (using default base): {e}");
            mcfg::Config::default()
        }
    };
    let before = current.clone();
    patch_mozc_config(&mut current, conv_json);

    if current == before {
        debug!("mozc config unchanged; skipping SET_CONFIG");
        return Ok(());
    }

    let input = commands::Input {
        r#type: commands::input::CommandType::SetConfig as i32,
        config: Some(current),
        ..Default::default()
    };
    let out = client.call(&input)?;
    if out.error_code == Some(commands::output::ErrorCode::SessionFailure as i32) {
        bail!("mozc_server rejected SET_CONFIG with SESSION_FAILURE");
    }
    Ok(())
}

pub fn find_mozc_tool_bin() -> Option<&'static Path> {
    MOZC_TOOL_CANDIDATES
        .iter()
        .map(Path::new)
        .find(|p| p.is_file())
}

fn spawn_mozc_tool(mode: &str) -> Result<serde_json::Value> {
    let Some(tool_bin) = find_mozc_tool_bin() else {
        bail!("mozc_tool binary not found in /usr/libexec/fcitx5-mozc or /usr/libexec/mozc");
    };
    Command::new(tool_bin)
        .arg(format!("--mode={mode}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(serde_json::json!({
        "ok": true,
        "launched": tool_bin.display().to_string(),
        "mode": mode,
        "message": format!("Opened Mozc {mode}"),
    }))
}

/// Runs a declared `custom_action` from `mozc.converter`.
pub fn run_custom_action(
    client: &MozcIpcClient,
    action_id: &str,
    _payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    match action_id {
        "open_config_dialog" => spawn_mozc_tool("config_dialog"),
        "open_dictionary_tool" => spawn_mozc_tool("dictionary_tool"),
        "open_word_register_dialog" => spawn_mozc_tool("word_register_dialog"),
        "open_about_dialog" => spawn_mozc_tool("about_dialog"),
        "clear_user_history" => {
            client.call(&commands::Input {
                r#type: commands::input::CommandType::ClearUserHistory as i32,
                ..Default::default()
            })?;
            Ok(serde_json::json!({
                "ok": true,
                "command": "CLEAR_USER_HISTORY",
                "message": "Cleared Mozc user conversion history",
            }))
        }
        "clear_user_prediction" => {
            client.call(&commands::Input {
                r#type: commands::input::CommandType::ClearUserPrediction as i32,
                ..Default::default()
            })?;
            Ok(serde_json::json!({
                "ok": true,
                "command": "CLEAR_USER_PREDICTION",
                "message": "Cleared Mozc user prediction history",
            }))
        }
        "sync_data" => {
            client.call(&commands::Input {
                r#type: commands::input::CommandType::SyncData as i32,
                ..Default::default()
            })?;
            Ok(serde_json::json!({
                "ok": true,
                "command": "SYNC_DATA",
                "message": "Synced Mozc dictionaries and history to disk",
            }))
        }
        "reload_server" => {
            client.call(&commands::Input {
                r#type: commands::input::CommandType::ReloadAndWait as i32,
                ..Default::default()
            })?;
            Ok(serde_json::json!({
                "ok": true,
                "command": "RELOAD_AND_WAIT",
                "message": "Reloaded mozc_server configuration and dictionaries",
            }))
        }
        other => bail!("unknown mozc custom action '{other}'"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_has_all_mozc_fields_and_valid_defaults() {
        let schema = mozc_converter_schema(None);
        assert_eq!(schema.plugin_id, "mozc.converter");
        assert!(schema.fields.len() >= 45);
        assert_eq!(schema.custom_actions.len(), 8);

        for f in &schema.fields {
            if let ConfigFieldKind::Select { options, default } = &f.spec {
                assert!(
                    options.iter().any(|o| &o.value == default),
                    "invalid default '{}' for select field '{}'",
                    default,
                    f.key
                );
            }
        }
    }

    #[test]
    fn patch_preserves_custom_tables_and_untouched_rules() {
        let mut cfg = mcfg::Config {
            custom_keymap_table: Some(b"Composition\ta\tCommit".to_vec()),
            character_form_rules: vec![
                mcfg::config::CharacterFormRule {
                    group: Some("ア".to_string()),
                    preedit_character_form: Some(mcfg::config::CharacterForm::FullWidth as i32),
                    conversion_character_form: Some(mcfg::config::CharacterForm::FullWidth as i32),
                },
                mcfg::config::CharacterFormRule {
                    group: Some("(){}[]".to_string()),
                    preedit_character_form: Some(mcfg::config::CharacterForm::HalfWidth as i32),
                    conversion_character_form: Some(mcfg::config::CharacterForm::FullWidth as i32),
                },
            ],
            ..Default::default()
        };

        let json = serde_json::json!({
            "preedit_method": "KANA",
            "session_keymap": "ATOK",
            "overlay_henkan_muhenkan_ime": true,
            "use_emoji_conversion": true,
            "suggestions_size": 7,
            "auto_conversion_kuten": true,
            "auto_conversion_touten": false,
            "char_form_katakana_conversion": "HALF_WIDTH",
            "use_local_usage_dictionary": false,
            "history_learning_level": "READ_ONLY",
            "incognito_mode": true,
            "verbose_level": 2
        });

        patch_mozc_config(&mut cfg, &json);

        assert_eq!(
            cfg.custom_keymap_table.as_deref(),
            Some(b"Composition\ta\tCommit".as_slice())
        );
        assert_eq!(
            cfg.preedit_method,
            Some(mcfg::config::PreeditMethod::Kana as i32)
        );
        assert_eq!(
            cfg.session_keymap,
            Some(mcfg::config::SessionKeymap::Atok as i32)
        );
        assert!(cfg.overlay_keymaps.contains(
            &(mcfg::config::SessionKeymap::OverlayHenkanMuhenkanToImeOnOff as i32)
        ));
        assert_eq!(cfg.use_emoji_conversion, Some(true));
        assert_eq!(cfg.suggestions_size, Some(7));
        assert_eq!(
            cfg.history_learning_level,
            Some(mcfg::config::HistoryLearningLevel::ReadOnly as i32)
        );
        assert_eq!(cfg.incognito_mode, Some(true));
        assert_eq!(cfg.verbose_level, Some(2));
        assert_eq!(
            cfg.information_list_config
                .as_ref()
                .and_then(|c| c.use_local_usage_dictionary),
            Some(false)
        );

        let kata = find_char_form_rule(&cfg.character_form_rules, "ア").unwrap();
        assert_eq!(
            kata.conversion_character_form,
            Some(mcfg::config::CharacterForm::HalfWidth as i32)
        );
        let brackets = find_char_form_rule(&cfg.character_form_rules, "(){}[]").unwrap();
        assert_eq!(
            brackets.preedit_character_form,
            Some(mcfg::config::CharacterForm::HalfWidth as i32)
        );

        let mask = cfg.auto_conversion_key.unwrap();
        assert_ne!(
            mask & (mcfg::config::AutoConversionKey::AutoConversionKuten as u32),
            0
        );
        assert_eq!(
            mask & (mcfg::config::AutoConversionKey::AutoConversionTouten as u32),
            0
        );
    }

    #[test]
    fn live_mozc_config_roundtrip_and_restore() {
        let client = MozcIpcClient::new(None);
        if !client.session_ipc_path().exists() {
            return;
        }
        let original = fetch_live_config(&client).expect("GET_CONFIG from live mozc_server");
        let orig_emoji = original.use_emoji_conversion.unwrap_or(false);

        let toggle_patch = serde_json::json!({
            "use_emoji_conversion": !orig_emoji,
        });
        sync_config_to_server(&client, &toggle_patch).expect("SET_CONFIG toggled");

        let updated = fetch_live_config(&client).expect("GET_CONFIG after toggle");
        assert_eq!(updated.use_emoji_conversion, Some(!orig_emoji));

        // Restore exact original Config
        let restore_input = commands::Input {
            r#type: commands::input::CommandType::SetConfig as i32,
            config: Some(original.clone()),
            ..Default::default()
        };
        let restore_out = client.call(&restore_input).expect("restore SET_CONFIG");
        assert_ne!(
            restore_out.error_code,
            Some(commands::output::ErrorCode::SessionFailure as i32)
        );

        // Verify non-destructive maintenance actions
        run_custom_action(&client, "sync_data", &serde_json::json!({})).expect("sync_data");
        run_custom_action(&client, "reload_server", &serde_json::json!({})).expect("reload_server");
    }
}
