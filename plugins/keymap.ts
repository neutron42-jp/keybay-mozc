import type { HostContext, InputMode, KeymapAction, KeymapPlugin, RawKeyEvent, StateSnapshot } from '../../types/keybay';
import {
  createModifierTracker,
  handleGlobalImeBindings,
  matchesCombo,
  parseComboList,
} from 'keybay/shared/keymap';

export const manifest = {
  id: 'mozc.keymap',
  name: 'Configurable Mozc Keymap',
  version: '0.1.0',
  provides: ['keymap'],
  configSchema: {
    plugin_id: 'mozc.keymap',
    display_name: 'Mozc Keymap',
    description: 'Separates key bindings (IME On/Off, conversion, commit, segment resize) from mozc_server',
    fields: [
      { key: 'shift_tap_action', label: 'Shift Single-Tap Action', spec: { kind: 'select', options: [
        { value: 'none', label: 'Disabled' },
        { value: 'ime_toggle', label: 'IME On / Off Toggle' },
        { value: 'ime_on', label: 'IME On' },
        { value: 'ime_off', label: 'IME Off' },
      ], default: 'none' } },
      { key: 'shift_tap_max_ms', label: 'Shift Tap Window (ms)', spec: { kind: 'int_range', min: 80, max: 600, step: 10, default: 250 } },
      { key: 'sands', label: 'SandS (Hold Space as Shift)', spec: { kind: 'toggle', default: false } },
      { key: 'label_select_keys', label: 'Direct Candidate Selection While Converting', spec: { kind: 'select', options: [
        { value: 'off', label: 'Disabled (Mozc default: type digits)' },
        { value: 'numbers', label: 'Select with 1-9 keys' },
        { value: 'asdf', label: 'Select with a,s,d,f,g,h,j,k,l' },
      ], default: 'off' } },
      { key: 'ime_on', label: 'IME On', spec: { kind: 'keybind', default: 'Henkan, Hiragana, Kanji' } },
      { key: 'ime_off', label: 'IME Off', spec: { kind: 'keybind', default: 'Muhenkan, Eisu_toggle' } },
      { key: 'ime_toggle', label: 'IME On / Off Toggle', spec: { kind: 'keybind', default: 'Zenkaku_Hankaku, Ctrl+Space' } },
      { key: 'mode_hiragana', label: 'Switch to Hiragana Mode', spec: { kind: 'keybind', default: 'Hiragana' } },
      { key: 'mode_katakana', label: 'Switch to Fullwidth Katakana Mode', spec: { kind: 'keybind', default: 'Katakana' } },
      { key: 'mode_half_katakana', label: 'Switch to Halfwidth Katakana Mode', spec: { kind: 'keybind', default: '' } },
      { key: 'mode_full_alpha', label: 'Switch to Fullwidth Alphanumeric Mode', spec: { kind: 'keybind', default: '' } },
      { key: 'mode_half_alpha', label: 'Switch to Halfwidth Alphanumeric Mode', spec: { kind: 'keybind', default: '' } },
      { key: 'convert', label: 'Start Conversion (Composing)', spec: { kind: 'keybind', default: 'Space, Henkan' } },
      { key: 'predict_and_convert', label: 'Predict and Convert (Tab)', spec: { kind: 'keybind', default: 'Tab' } },
      { key: 'commit', label: 'Commit', spec: { kind: 'keybind', default: 'Return, Ctrl+m' } },
      { key: 'commit_first_segment', label: 'Commit First Segment', spec: { kind: 'keybind', default: 'Ctrl+Down' } },
      { key: 'commit_raw', label: 'Commit Raw Reading', spec: { kind: 'keybind', default: '' } },
      { key: 'next_candidate', label: 'Next Candidate', spec: { kind: 'keybind', default: 'Space, Down, Henkan' } },
      { key: 'prev_candidate', label: 'Previous Candidate', spec: { kind: 'keybind', default: 'Shift+Space, Up, Shift+Tab' } },
      { key: 'next_page', label: 'Next Candidate Page', spec: { kind: 'keybind', default: 'Page_Down, Shift+Down' } },
      { key: 'prev_page', label: 'Previous Candidate Page', spec: { kind: 'keybind', default: 'Page_Up, Shift+Up' } },
      { key: 'segment_left', label: 'Move Segment Left', spec: { kind: 'keybind', default: 'Left' } },
      { key: 'segment_right', label: 'Move Segment Right', spec: { kind: 'keybind', default: 'Right' } },
      { key: 'segment_first', label: 'Move to First Segment', spec: { kind: 'keybind', default: 'Home' } },
      { key: 'segment_last', label: 'Move to Last Segment', spec: { kind: 'keybind', default: 'End' } },
      { key: 'segment_shrink', label: 'Shrink Segment', spec: { kind: 'keybind', default: 'Shift+Left' } },
      { key: 'segment_expand', label: 'Expand Segment', spec: { kind: 'keybind', default: 'Shift+Right' } },
      { key: 'cursor_left', label: 'Move Preedit Cursor Left', spec: { kind: 'keybind', default: 'Left' } },
      { key: 'cursor_right', label: 'Move Preedit Cursor Right', spec: { kind: 'keybind', default: 'Right' } },
      { key: 'cursor_home', label: 'Move Preedit Cursor Home', spec: { kind: 'keybind', default: 'Home' } },
      { key: 'cursor_end', label: 'Move Preedit Cursor End', spec: { kind: 'keybind', default: 'End' } },
      { key: 'backspace', label: 'Backspace', spec: { kind: 'keybind', default: 'BackSpace' } },
      { key: 'delete', label: 'Delete at Cursor', spec: { kind: 'keybind', default: 'Delete' } },
      { key: 'cancel', label: 'Cancel / Revert', spec: { kind: 'keybind', default: 'Escape' } },
      { key: 'undo', label: 'Undo Last Commit', spec: { kind: 'keybind', default: 'Ctrl+BackSpace' } },
      { key: 'reconvert', label: 'Reconvert Selected Text', spec: { kind: 'keybind', default: '' } },
      { key: 'convert_to_hiragana', label: 'Convert to Hiragana (F6)', spec: { kind: 'keybind', default: 'F6' } },
      { key: 'convert_to_katakana', label: 'Convert to Fullwidth Katakana (F7)', spec: { kind: 'keybind', default: 'F7' } },
      { key: 'convert_to_half_katakana', label: 'Convert to Halfwidth Katakana (F8)', spec: { kind: 'keybind', default: 'F8' } },
      { key: 'convert_to_full_alpha', label: 'Convert to Fullwidth Alphanumeric (F9)', spec: { kind: 'keybind', default: 'F9' } },
      { key: 'convert_to_half_alpha', label: 'Convert to Halfwidth Alphanumeric (F10)', spec: { kind: 'keybind', default: 'F10' } },
      { key: 'insert_half_space', label: 'Insert Halfwidth Space', spec: { kind: 'keybind', default: 'Ctrl+Space' } },
      { key: 'insert_full_space', label: 'Insert Fullwidth Space', spec: { kind: 'keybind', default: 'Ctrl+Shift+Space' } },
    ],
  },
};

export function apply(ctx: HostContext): KeymapPlugin {
  const cfg = ctx.config;
  const labelMode = String(cfg.label_select_keys ?? 'off');
  const tracker = createModifierTracker(
    String(cfg.shift_tap_action ?? 'none'),
    Number(cfg.shift_tap_max_ms ?? 250),
    cfg.sands === true,
  );
  ctx.effect(() => tracker.reset());

  const b = {
    imeOn: parseComboList(cfg.ime_on ?? 'Henkan, Hiragana, Kanji'),
    imeOff: parseComboList(cfg.ime_off ?? 'Muhenkan, Eisu_toggle'),
    imeToggle: parseComboList(cfg.ime_toggle ?? 'Zenkaku_Hankaku, Ctrl+Space'),
    modeHiragana: parseComboList(cfg.mode_hiragana ?? 'Hiragana'),
    modeKatakana: parseComboList(cfg.mode_katakana ?? 'Katakana'),
    modeHalfKatakana: parseComboList(cfg.mode_half_katakana ?? ''),
    modeFullAlpha: parseComboList(cfg.mode_full_alpha ?? ''),
    modeHalfAlpha: parseComboList(cfg.mode_half_alpha ?? ''),
    convert: parseComboList(cfg.convert ?? 'Space, Henkan'),
    predictAndConvert: parseComboList(cfg.predict_and_convert ?? 'Tab'),
    commit: parseComboList(cfg.commit ?? 'Return, Ctrl+m'),
    commitFirstSegment: parseComboList(cfg.commit_first_segment ?? 'Ctrl+Down'),
    commitRaw: parseComboList(cfg.commit_raw ?? ''),
    nextCandidate: parseComboList(cfg.next_candidate ?? 'Space, Down, Henkan'),
    prevCandidate: parseComboList(cfg.prev_candidate ?? 'Shift+Space, Up, Shift+Tab'),
    nextPage: parseComboList(cfg.next_page ?? 'Page_Down, Shift+Down'),
    prevPage: parseComboList(cfg.prev_page ?? 'Page_Up, Shift+Up'),
    segmentLeft: parseComboList(cfg.segment_left ?? 'Left'),
    segmentRight: parseComboList(cfg.segment_right ?? 'Right'),
    segmentFirst: parseComboList(cfg.segment_first ?? 'Home'),
    segmentLast: parseComboList(cfg.segment_last ?? 'End'),
    segmentShrink: parseComboList(cfg.segment_shrink ?? 'Shift+Left'),
    segmentExpand: parseComboList(cfg.segment_expand ?? 'Shift+Right'),
    cursorLeft: parseComboList(cfg.cursor_left ?? 'Left'),
    cursorRight: parseComboList(cfg.cursor_right ?? 'Right'),
    cursorHome: parseComboList(cfg.cursor_home ?? 'Home'),
    cursorEnd: parseComboList(cfg.cursor_end ?? 'End'),
    backspace: parseComboList(cfg.backspace ?? 'BackSpace'),
    del: parseComboList(cfg.delete ?? 'Delete'),
    cancel: parseComboList(cfg.cancel ?? 'Escape'),
    undo: parseComboList(cfg.undo ?? 'Ctrl+BackSpace'),
    reconvert: parseComboList(cfg.reconvert ?? ''),
    toHiragana: parseComboList(cfg.convert_to_hiragana ?? 'F6'),
    toKatakana: parseComboList(cfg.convert_to_katakana ?? 'F7'),
    toHalfKatakana: parseComboList(cfg.convert_to_half_katakana ?? 'F8'),
    toFullAlpha: parseComboList(cfg.convert_to_full_alpha ?? 'F9'),
    toHalfAlpha: parseComboList(cfg.convert_to_half_alpha ?? 'F10'),
    insertHalfSpace: parseComboList(cfg.insert_half_space ?? 'Ctrl+Space'),
    insertFullSpace: parseComboList(cfg.insert_full_space ?? 'Ctrl+Shift+Space'),
  };

  function resolveLabelIndex(utf8: string): number {
    if (labelMode === 'numbers' && utf8.length === 1 && utf8 >= '1' && utf8 <= '9') {
      return Number(utf8) - 1;
    }
    if (labelMode === 'asdf') {
      const idx = 'asdfghjkl'.indexOf(utf8.toLowerCase());
      if (idx !== -1) return idx;
    }
    return -1;
  }

  function matchTable(
    key: RawKeyEvent,
    effectiveShift: boolean,
    rules: [typeof b.convert, KeymapAction['intents'] extends infer _ ? Record<string, unknown> : never][],
  ): KeymapAction | null {
    for (const [combos, intent] of rules) {
      if (matchesCombo(key, combos, effectiveShift)) {
        return { type: 'Consumed', intents: [intent as never] };
      }
    }
    return null;
  }

  const modeIntent = (mode: InputMode): KeymapAction => ({
    type: 'Consumed',
    intents: [{ type: 'SetMode', mode }],
  });

  return {
    handleKey(key: RawKeyEvent, state: StateSnapshot): KeymapAction {
      const pre = tracker.process(key, b.imeOn, b.imeOff, b.imeToggle);
      if (pre.action) return pre.action;
      const effectiveShift = pre.effectiveShift;

      const globalIme = handleGlobalImeBindings(
        key,
        state,
        effectiveShift,
        b.imeOn,
        b.imeOff,
        b.imeToggle,
      );
      if (globalIme) return globalIme;

      if (matchesCombo(key, b.modeHiragana, effectiveShift)) return modeIntent('Hiragana');
      if (matchesCombo(key, b.modeKatakana, effectiveShift)) return modeIntent('Katakana');
      if (matchesCombo(key, b.modeHalfKatakana, effectiveShift)) return modeIntent('HalfKatakana');
      if (matchesCombo(key, b.modeFullAlpha, effectiveShift)) return modeIntent('FullAlpha');
      if (matchesCombo(key, b.modeHalfAlpha, effectiveShift)) return modeIntent('HalfAlpha');

      if (state.mode === 'Direct') {
        if (matchesCombo(key, b.reconvert, effectiveShift)) {
          return { type: 'Consumed', intents: [{ type: 'Reconvert' }] };
        }
        return { type: 'PassThrough' };
      }

      if (state.phase === 'Converting') {
        const hit = matchTable(key, effectiveShift, [
          [b.commit, { type: 'CommitAll' }],
          [b.commitFirstSegment, { type: 'CommitFirstSegment' }],
          [b.commitRaw, { type: 'CommitRaw' }],
          [b.nextCandidate, { type: 'NextCandidate' }],
          [b.prevCandidate, { type: 'PrevCandidate' }],
          [b.nextPage, { type: 'NextPage' }],
          [b.prevPage, { type: 'PrevPage' }],
          [b.segmentShrink, { type: 'ResizeSegment', delta: -1 }],
          [b.segmentExpand, { type: 'ResizeSegment', delta: 1 }],
          [b.segmentLeft, { type: 'MoveSegment', delta: -1 }],
          [b.segmentRight, { type: 'MoveSegment', delta: 1 }],
          [b.segmentFirst, { type: 'FocusFirstSegment' }],
          [b.segmentLast, { type: 'FocusLastSegment' }],
          [b.predictAndConvert, { type: 'PredictAndConvert' }],
          [b.toHiragana, { type: 'Transliterate', target: 'Hiragana' }],
          [b.toKatakana, { type: 'Transliterate', target: 'Katakana' }],
          [b.toHalfKatakana, { type: 'Transliterate', target: 'HalfKatakana' }],
          [b.toFullAlpha, { type: 'Transliterate', target: 'FullAlpha' }],
          [b.toHalfAlpha, { type: 'Transliterate', target: 'HalfAlpha' }],
        ]);
        if (hit) return hit;

        if (matchesCombo(key, b.cancel, effectiveShift) || matchesCombo(key, b.backspace, effectiveShift)) {
          return { type: 'Consumed', intents: [{ type: 'Cancel' }] };
        }
        if (!key.modifiers.ctrl && !key.modifiers.alt) {
          const pageIdx = resolveLabelIndex(key.utf8);
          if (pageIdx >= 0) {
            return { type: 'Consumed', intents: [{ type: 'SelectPageCandidate', page_index: pageIdx }] };
          }
        }
      }

      if (state.phase === 'Composing') {
        const hit = matchTable(key, effectiveShift, [
          [b.convert, { type: 'StartConvert' }],
          [b.predictAndConvert, { type: 'PredictAndConvert' }],
          [b.commit, { type: 'CommitAll' }],
          [b.commitRaw, { type: 'CommitRaw' }],
          [b.toHiragana, { type: 'Transliterate', target: 'Hiragana' }],
          [b.toKatakana, { type: 'Transliterate', target: 'Katakana' }],
          [b.toHalfKatakana, { type: 'Transliterate', target: 'HalfKatakana' }],
          [b.toFullAlpha, { type: 'Transliterate', target: 'FullAlpha' }],
          [b.toHalfAlpha, { type: 'Transliterate', target: 'HalfAlpha' }],
          [b.cursorLeft, { type: 'MoveCursor', delta: -1 }],
          [b.cursorRight, { type: 'MoveCursor', delta: 1 }],
          [b.cursorHome, { type: 'CursorHome' }],
          [b.cursorEnd, { type: 'CursorEnd' }],
          [b.backspace, { type: 'Backspace' }],
          [b.del, { type: 'Delete' }],
          [b.cancel, { type: 'Cancel' }],
        ]);
        if (hit) return hit;

        // Treat accidental Shift+Space while composing (e.g. Shift rollover after !/?/A-Z)
        // as conversion whenever unmodified Space is bound to convert and Shift+Space isn't bound.
        if (
          effectiveShift &&
          key.keysym === 0x0020 &&
          !key.modifiers.ctrl &&
          !key.modifiers.alt &&
          !key.modifiers.super &&
          matchesCombo(key, b.convert, false)
        ) {
          return { type: 'Consumed', intents: [{ type: 'StartConvert' }] };
        }
      }

      if (state.phase === 'Idle') {
        const hit = matchTable(key, effectiveShift, [
          [b.undo, { type: 'Undo' }],
          [b.reconvert, { type: 'Reconvert' }],
          [b.insertFullSpace, { type: 'InsertSpace', halfwidth: false }],
          [b.insertHalfSpace, { type: 'InsertSpace', halfwidth: true }],
        ]);
        if (hit) return hit;
        if (key.keysym === 0x0020 && !key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.super) {
          return { type: 'Consumed', intents: [{ type: 'InsertSpace', halfwidth: false }] };
        }
      }

      if (!key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.super && key.utf8 && key.utf8.length > 0) {
        const code = key.utf8.codePointAt(0) ?? 0;
        if (code >= 0x21 && code !== 0x7f) {
          const ch = effectiveShift && key.utf8.length === 1 ? key.utf8.toUpperCase() : key.utf8;
          return { type: 'Consumed', intents: [{ type: 'InputChar', text: ch }] };
        }
      }

      if (state.phase === 'Idle') {
        return { type: 'PassThrough' };
      }

      // Unbound modified keys or Space should not fall into RawKey -> InputChar(' ').
      if (key.modifiers.ctrl || key.modifiers.alt || key.modifiers.super || key.keysym === 0x0020) {
        return { type: 'Consumed', intents: [{ type: 'NoOp' }] };
      }

      return {
        type: 'Consumed',
        intents: [{
          type: 'RawKey',
          key: {
            ...key,
            modifiers: { ...key.modifiers, shift: effectiveShift },
          },
        }],
      };
    },
  };
}
