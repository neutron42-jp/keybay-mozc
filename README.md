# Keybay Mozc Module

Standalone **Mozc** module for [Keybay](https://github.com/neutron42-jp/keybay-core) connecting to an existing `mozc_server`, while exposing **Keymap**, **Preedit**, **Segmenter**, **Converter**, and **Layout** as independent hot-swappable Keybay slots.

## Requirements

- A working `mozc_server` installation (e.g., `fcitx5-mozc` or `mozc`)
- Rust toolchain (built automatically by `keybayctl import`)

## Import into Keybay

```bash
keybayctl import https://github.com/neutron42-jp/keybay-mozc.git
# or from a local clone:
keybayctl import /path/to/keybay-mozc
```

You can also add/update/remove it directly from the **Modules** button in `keybay-settings`.

## Provided Slots

| Slot | Plugin ID | Description |
|---|---|---|
| **Keymap** | `mozc.keymap` | Customizable Mozc-style keybindings (`plugins/keymap.ts`) |
| **Preedit** | `mozc.preedit` | `mozc_server` romaji / kana composition state |
| **Segmenter** | `mozc.segmenter` | `mozc_server` morphological bunsetsu segmentation |
| **Converter** | `mozc.converter` | Full `mozc_server` conversion, candidates, paging & live config sync |
| **Layout** | `mozc.layout` | Mozc-style preedit, candidate popup & cursor mode display (`plugins/layout.ts`) |

## Settings Split

- **Converter Slot Tab (`mozc.converter`)**: Key/width rules, `Dictionary` conversion toggles (date/time, calculator, emoji, single kanji, zip code, etc.), `Suggest` options, and `Advanced` behavior.
- **Module Settings (`Modules` -> `Settings`)**: `Privacy & Learning` (`history_learning_level`, `incognito_mode`, `presentation_mode`), startup/logging defaults, and Mozc maintenance tools (`mozc_tool` dialogs, sync, reload, clear history).
