import type {
  CandidateListRender,
  HostContext,
  LayoutPlugin,
  RenderSnapshot,
  StateSnapshot,
} from '../../types/keybay';
import {
  buildCandidateLabels,
  buildPreeditRender,
  decideLayoutHint,
  formatCandidateCounter,
  getModeLabel,
  utf8ByteLen,
} from 'keybay/shared/layout';

export const manifest = {
  id: 'mozc.layout',
  name: 'Mozc Standard Layout',
  version: '0.1.0',
  provides: ['layout'],
  configSchema: {
    plugin_id: 'mozc.layout',
    display_name: 'Mozc Layout',
    description:
      'Mozc-style vertical candidates, [N/Total] counter header, inline annotations, and clean AuxDown',
    fields: [
      {
        key: 'layout_mode',
        label: 'Candidate List Orientation',
        spec: {
          kind: 'select',
          options: [
            { value: 'vertical', label: 'Vertical (fcitx5-mozc default)' },
            { value: 'horizontal', label: 'Horizontal' },
            { value: 'auto', label: 'Auto (Vertical when annotated or long)' },
          ],
          default: 'vertical',
        },
      },
      {
        key: 'preedit_mode',
        label: 'Preedit Display Target',
        spec: {
          kind: 'select',
          options: [
            { value: 'inline', label: 'Inline in Application (ClientPreedit)' },
            { value: 'popup', label: 'Input Panel Popup (Preedit)' },
          ],
          default: 'inline',
        },
      },
      {
        key: 'show_mode_popup',
        label: 'Show Mode Indicator at Cursor on IME On/Off',
        spec: { kind: 'toggle', default: true },
      },
      {
        key: 'mode_popup_ms',
        label: 'Mode Popup Duration (ms)',
        spec: { kind: 'int_range', min: 300, max: 5000, step: 100, default: 1200 },
      },
      {
        key: 'show_mode_aux',
        label: 'Show Mode Indicator While Composing',
        spec: { kind: 'toggle', default: false },
      },
      {
        key: 'show_meaning',
        label: 'Show Candidate Meaning in AuxDown',
        spec: { kind: 'toggle', default: true },
      },
    ],
  },
};

export function apply(ctx: HostContext): LayoutPlugin {
  const layoutMode = String(ctx.config.layout_mode ?? 'vertical');
  const preeditMode = String(ctx.config.preedit_mode ?? 'inline');
  const showModePopup = ctx.config.show_mode_popup !== false;
  const modePopupMs = Math.max(300, Math.min(5000, Number(ctx.config.mode_popup_ms ?? 1200)));
  const showModeAux = ctx.config.show_mode_aux === true;
  const showMeaning = ctx.config.show_meaning !== false;

  return {
    render(state: StateSnapshot): RenderSnapshot {
      const preeditRender = buildPreeditRender(state, { showSegmentFallback: true });
      if (
        preeditRender &&
        state.phase === 'Converting' &&
        state.segments.length > 1 &&
        preeditRender.spans.length === state.segments.length &&
        state.active_segment > 0 &&
        preeditRender.cursor_byte === 0
      ) {
        let activeStartByte = 0;
        for (let i = 0; i < state.active_segment && i < preeditRender.spans.length; i++) {
          activeStartByte += utf8ByteLen(preeditRender.spans[i].text);
        }
        preeditRender.cursor_byte = activeStartByte;
      }
      const hasPreedit = preeditRender !== null;

      const items = state.segment_candidates[state.active_segment] || [];
      const curIdx = state.selected_candidate[state.active_segment] ?? 0;
      const paging = state.candidate_paging;
      const pageSize = Math.max(1, Math.min(9, state.page_size || 9));

      let candidatesRender: CandidateListRender | null = null;
      if (items.length > 0) {
        candidatesRender = {
          items,
          cursor_index: paging?.unfocused ? null : curIdx,
          page_size: pageSize,
          layout_hint: decideLayoutHint(layoutMode, items),
          selection_labels: buildCandidateLabels(items.length, pageSize, 'backend', state, true),
          total_count: paging?.total_count ?? null,
          page_offset: paging?.page_offset ?? 0,
          has_prev: paging?.has_prev ?? null,
          has_next: paging?.has_next ?? null,
        };
      }

      let auxUp: string | null = null;
      let auxAutoHideMs = 0;
      const modeName = getModeLabel(state.mode);
      const counter = formatCandidateCounter(state);
      const segIndicator =
        state.phase === 'Converting' && state.segments.length > 1
          ? `${state.active_segment + 1}/${state.segments.length} ${state.segments[state.active_segment]?.reading ?? ''}`.trim()
          : '';

      if (segIndicator && counter && paging?.footer_label) {
        auxUp = `[${segIndicator} · ${paging.footer_label} ${counter}]`;
      } else if (segIndicator && counter) {
        auxUp = `[${segIndicator} · ${counter}]`;
      } else if (counter && paging?.footer_label) {
        auxUp = `[${paging.footer_label} ${counter}]`;
      } else if (counter) {
        auxUp = `[${counter}]`;
      } else if (segIndicator) {
        auxUp = `[${segIndicator}]`;
      } else if (state.prompt_hint && state.phase === 'Composing') {
        auxUp = `[${state.prompt_hint}]`;
      } else if (paging?.footer_label) {
        auxUp = `[${paging.footer_label}]`;
      } else if (showModeAux && state.phase !== 'Idle') {
        auxUp = `[${modeName}]`;
      } else if (showModePopup && !hasPreedit && ((state.mode_popup_ms ?? 0) > 0 || state.mode_changed)) {
        auxUp = modeName;
        auxAutoHideMs = (state.mode_popup_ms && state.mode_popup_ms > 0) ? state.mode_popup_ms : modePopupMs;
      }

      const auxDown = showMeaning && state.candidate_meaning ? state.candidate_meaning : null;

      return {
        consumed: true,
        client_preedit: preeditMode === 'inline' ? preeditRender : null,
        popup_preedit: preeditMode === 'popup' ? preeditRender : null,
        aux_up: auxUp,
        aux_down: auxDown,
        aux_auto_hide_ms: auxAutoHideMs,
        candidates: candidatesRender,
        epoch: state.epoch,
      };
    },
  };
}
