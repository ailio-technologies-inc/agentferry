// Small pieces in the look of Herdr's own mods (prompt, agents, workspace-status), drawn with theme() colors.
import { div, svg } from "gpui-kit";
import { h_flex } from "gpui-base";

export const icon = (name, size = 13) => svg(`mods/agentferry/${name}.svg`).size(size).flex_none();

/** The color of a badge level: ok, warn, error, muted. */
export const levelColor = (t, level) => ({ ok: t.ansi2, warn: t.ansi3, error: t.blocked, muted: t.dim })[level] ?? t.dim;

export const dot = (t, level, size = 7) => div().size(size).rounded(size / 2).flex_none().bg(levelColor(t, level));

/** A tinted pill: "4h 1m", "stale". */
export const pill = (t, level, text) => div().flex_none().px(6).h(18).rounded(5).bg(levelColor(t, level) + "26")
  .text_size(10.5).font_semibold().text_color(levelColor(t, level)).flex().items_center().child(text);

export function button(t, id, text, action, { primary = false, disabled = false, tooltip = null, small = false } = {}) {
  let b = h_flex().id(id).h(small ? 24 : 30).px(small ? 9 : 13).items_center().flex_none().rounded(small ? 6 : 8)
    .border_1().border_color(primary ? t.solid : t.input).bg(primary ? t.solid : t.raised)
    .text_color(primary ? t.solid_foreground : t.foreground).text_size(small ? 11.5 : 12.5).font_medium()
    .child(text);
  if (disabled) b = b.opacity(0.45);
  else b = b.cursor_pointer().hover((s) => s.opacity(0.88)).on_click((e, cx) => { cx.stop_propagation(); action(e, cx); });
  if (tooltip) b = b.tooltip(tooltip);
  return b;
}

export const label = (t, text) => div().text_size(11.5).font_medium().text_color(t.dim).child(text);
