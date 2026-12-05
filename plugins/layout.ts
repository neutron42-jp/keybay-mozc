import type { HostContext, LayoutPlugin, RenderSnapshot, StateSnapshot } from '../../types/keybay';
import { renderStandardLayout } from 'keybay/shared/layout';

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
      return renderStandardLayout(state, {
        layoutMode,
        preeditMode,
        labelStyle: 'backend',
        showModePopup,
        showModeAux,
        fallbackPopupMs: modePopupMs,
        showSegmentFallback: true,
        pagedHeader: true,
      });
    },
  };
}
