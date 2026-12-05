import type { HostContext, LayoutPlugin, RenderSnapshot, StateSnapshot } from '../../types/keybay';
import { buildPreeditRender, decideLayoutHint, getModeLabel } from 'keybay/shared/layout';

export const manifest = {
  id: 'mozc.layout',
  name: 'Mozc Standard Layout',
  version: '0.1.0',
  provides: ['layout'],
  configSchema: {
    plugin_id: 'mozc.layout',
    display_name: 'Mozc Layout',
    description: 'Reproduces Mozc preedit, candidate window, annotations, and footer (supports vertical/horizontal orientation)',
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
    ],
  },
};

export function apply(ctx: HostContext): LayoutPlugin {
  const layoutMode = String(ctx.config.layout_mode ?? 'vertical');
  const preeditMode = String(ctx.config.preedit_mode ?? 'inline');
  const showModePopup = ctx.config.show_mode_popup !== false;
  const modePopupMs = Math.max(300, Math.min(5000, Number(ctx.config.mode_popup_ms ?? 1200)));
  const showModeAux = ctx.config.show_mode_aux === true;

  return {
    render(state: StateSnapshot): RenderSnapshot {
      const preeditRender = buildPreeditRender(state);
      const hasPreedit = preeditRender !== null;

      const items = state.segment_candidates[state.active_segment] || [];
      const curIdx = state.selected_candidate[state.active_segment] ?? 0;
      const paging = state.candidate_paging;
      const shortcuts = Array.isArray(state.custom_data?.mozc_shortcuts)
        ? (state.custom_data.mozc_shortcuts as string[])
        : [];

      let candidatesRender = null;
      if (items.length > 0) {
        const labels = items.map((_, i) => {
          const sc = shortcuts[i];
          if (sc && sc.length > 0) return `${sc}. `;
          if (paging?.footer_label) return `${i + 1}. `;
          return '';
        });
        candidatesRender = {
          items,
          cursor_index: paging?.unfocused ? null : curIdx,
          page_size: state.page_size || 9,
          layout_hint: decideLayoutHint(layoutMode, items),
          selection_labels: labels,
          total_count: paging?.total_count ?? null,
          page_offset: paging?.page_offset ?? 0,
          has_prev: paging?.has_prev ?? null,
          has_next: paging?.has_next ?? null,
        };
      }

      let auxUp: string | null = null;
      let auxAutoHideMs = 0;
      const modeName = getModeLabel(state.mode);
      if (paging?.footer_label) {
        auxUp = `[${paging.footer_label}]`;
      } else if (showModeAux && state.phase !== 'Idle') {
        auxUp = `[${modeName}]`;
      } else if (showModePopup && state.mode_changed && !hasPreedit) {
        auxUp = modeName;
        auxAutoHideMs = modePopupMs;
      }

      return {
        consumed: true,
        client_preedit: preeditMode === 'inline' ? preeditRender : null,
        popup_preedit: preeditMode === 'popup' ? preeditRender : null,
        aux_up: auxUp,
        aux_down: null,
        aux_auto_hide_ms: auxAutoHideMs,
        candidates: candidatesRender,
        epoch: state.epoch,
      };
    },
  };
}
