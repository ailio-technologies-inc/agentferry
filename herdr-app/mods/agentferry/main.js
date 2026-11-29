// agentferry in the Herdr app: which machine signs in, which follow it, and how long each login has left.
//
// One mod, four places (its `part` prop):
//   status   a status bar item: this machine's role and its first login's time left; a click opens the panel
//   sidebar  a sidebar section: each machine with an auth badge per harness, and its Claude Code and Codex agents
//            with the badge of their machine's login
//   panel    the dialog (mod.open, the palette, the status item): roles, accounts, machines, update, keepalive and
//            refresh state, and the actions: pair a machine, refresh now, remote sign-in
//   page     the same as a tab (tab.new {mod: "agentferry", props: {part: "page"}})
// The data comes from store.js (agentferry's long poll on every machine, through herdr-core).

import { View, div } from "gpui-kit";
import { v_flex, h_flex, InputState, Input } from "gpui-base";
import { theme, run, props, closeOverlay, shared, setShared, nextCommand, agents, spaces, layout, checking, window as appWindow } from "herdr";
import {
  machineView, harnessBadge, worse, agentHarness, HARNESS_NAMES, updateLine, keepaliveLine, refreshLine, loginLine,
  loginActive, supportsRefresh, role,
} from "./core/status.js";
import { mapMachines } from "./core/machines.js";
import {
  MOD, attach, detach, entry, localStatus, appMachines, lastAction, panel, pair, refresh, login, sendCode,
  allowRemoteAuth, recheck, command, settings, setSetting,
} from "./store.js";
import { icon, levelColor, dot, pill, button, label } from "./ui.js";

const INSTALL = "curl -fsSL https://raw.githubusercontent.com/ailio-technologies-inc/agentferry/main/install.sh | sh && ~/.local/bin/agentferry service install";
const SIGN_IN_ARGV = { claude: ["claude", "auth", "login"], codex: ["codex", "login"] };
const ROLE_TEXT = { source: "source", follower: "follower", both: "source and follower", none: "not paired" };

function find(node, id) {
  if (node?.id === id) return node;
  for (const c of node?.children ?? []) {
    const f = find(c, id);
    if (f) return f;
  }
  return null;
}

/** Everything a render needs, read once. */
function snapshot(now) {
  const local = localStatus();
  const machinesNow = appMachines();
  const remote = Object.fromEntries(machinesNow.map((m) => [m.name, entry(m.name)?.status ?? null]));
  const map = mapMachines(local, machinesNow, remote);
  const here = machineView(entry(null), now);
  const rows = map.rows.map((r) => ({ ...r, view: machineView(entry(r.name), now) }));
  return { local, here, rows, others: map.others, now };
}

export default class Agentferry extends View {
  init(p, cx) {
    const pr = p ?? props() ?? {};
    this.part = pr.part ?? (pr.overlay ? "panel" : "page");
    this.id = `${this.part}-${Math.random().toString(36).slice(2, 10)}`;
    this.folded = new Set();
    attach(this, cx);
    if (this.part === "panel") panel.open = true;
    if (this.part === "panel" || this.part === "page") {
      this.code = InputState.new({ placeholder: "Code from the sign-in page" });
      this.code.on("submit", (_e, cx) => this.submitCode(cx));
    }
    if (checking()) return;
    // Time left is counted here between the daemon's answers: redraw once a minute while the window shows.
    cx.timer.every(60_000, (cx) => { if (appWindow()?.visible !== false) cx.notify(); });
    if (this.part === "status" || this.part === "sidebar") {
      cx.spawn(async (cx) => {
        for (;;) {
          const c = await nextCommand();
          if (command(c, cx) === "open") run("mod.open", { name: MOD });
          cx.notify();
        }
      });
    }
  }

  async close() {
    detach(this);
    if (this.part === "panel") {
      panel.open = false;
      setShared(`${MOD}.focus`, null);
    }
    this.code?.release();
  }

  submitCode(cx) {
    sendCode(cx, this.code.value());
    this.code.set_value("");
  }

  render(cx) {
    shared(`${MOD}.rev`); // redraw when the data changes
    const t = theme();
    const now = Date.now();
    if (this.part === "status") return this.statusItem(t, now);
    if (this.part === "sidebar") return this.sidebar(t, now);
    return this.panelView(t, now, cx);
  }

  // ---- status bar ---------------------------------------------------------------------------------------------

  statusItem(t, now) {
    const s = snapshot(now);
    const v = s.here;
    let text;
    let level = v.level;
    if (["loading", "missing", "down", "unreachable", "old", "failed"].includes(v.state)) text = v.state === "loading" ? "agentferry" : v.summary;
    else if (v.role === "none") text = "agentferry: not paired";
    else {
      const b = v.badges.find((x) => x.level === v.level) ?? v.badges[0];
      text = b ? `${b.harness} ${b.left ?? b.state}${b.warning ? ` · ${b.warning}` : ""}` : ROLE_TEXT[v.role];
      if (v.role === "source" || v.role === "both") {
        const f = s.local.followers ?? [];
        if (f.length) text += ` · ${f.filter((x) => x.connected).length}/${f.length} following`;
      } else if (s.local.host) text += ` · from ${s.local.host.label}`;
    }
    const trouble = s.rows.filter((r) => r.relation && (r.view.level === "error" || r.view.level === "warn"));
    for (const r of trouble) level = worse(level, r.view.level);
    if (trouble.length) text += ` · ${trouble.map((r) => r.name).join(", ")} ${trouble.length === 1 ? "needs" : "need"} a look`;
    const tip = [v.role !== "none" ? `This machine: ${ROLE_TEXT[v.role]}` : null, ...v.badges.map((b) => `${HARNESS_NAMES[b.harness] ?? b.harness}: ${b.text || b.state}${b.warning ? ` (${b.warning})` : ""}`),
      ...s.rows.map((r) => `${r.name}: ${r.view.summary}${r.view.warning ? ` (${r.view.warning})` : ""}`), "Click for agentferry"].filter(Boolean).join("\n");
    return h_flex().id("af-status").size_full().px(12).gap(7).items_center().justify_end()
      .bg(t.chrome).border_t(1).border_color(t.border).text_size(11.8).text_color(t.muted)
      .cursor_pointer().hover((st) => st.text_color(t.foreground)).tooltip(tip)
      .on_click(() => run("mod.open", { name: MOD }))
      .child(icon("ferry", 14).text_color(level === "ok" || level === "muted" ? t.dim : levelColor(t, level)))
      .child(div().truncate().child(text));
  }

  // ---- sidebar ------------------------------------------------------------------------------------------------

  sidebar(t, now) {
    const s = snapshot(now);
    const narrow = (find(layout(), "sidebar")?.size?.px ?? Infinity) < 160;
    const allAgents = agents();
    const spaceMachine = new Map(spaces().map((sp) => [sp.id, sp.machine ?? null]));
    const machines = [{ name: null, title: "This computer", view: s.here, entry: entry(null) }, ...s.rows.map((r) => ({ name: r.name, title: r.name, view: r.view, entry: entry(r.name), row: r }))];

    if (narrow) {
      return v_flex().size_full().bg(t.chrome).border_t(1).border_color(t.border).items_center().pt(8).gap(6)
        .children(machines.map((m) => div().id(`afn-${m.name ?? "here"}`).tooltip(`${m.title}: ${m.view.summary}`)
          .on_click(() => run("mod.open", { name: MOD })).cursor_pointer().child(dot(t, m.view.level, 8))));
    }

    const rows = [];
    for (const m of machines) {
      const key = m.name ?? "";
      const rel = m.row ? (m.row.relation === "follower" ? `follows this machine${m.row.peer?.connected === false ? " · offline" : ""}` : m.row.relation === "source" ? "source of this machine" : null) : ROLE_TEXT[m.view.role];
      const sub = rel ?? (m.view.state === "ok" || m.view.state === "unpaired" ? "not paired with this machine" : m.view.summary);
      const open = !this.folded.has(key);
      const mine = allAgents.filter((a) => (spaceMachine.get(a.space) ?? null) === m.name && agentHarness(a));
      rows.push(
        h_flex().id(`afm-${key || "here"}`).px(8).min_h(38).py(4).flex_none().gap(9).items_center().rounded(8)
          .cursor_pointer().hover((st) => st.bg(t.hover))
          .tooltip([`${m.title}: ${m.view.summary}`, ...m.view.badges.map((b) => `${HARNESS_NAMES[b.harness] ?? b.harness}: ${b.text || b.state}${b.warning ? ` (${b.warning})` : ""}`), m.view.warning && !m.view.badges.length ? m.view.warning : null].filter(Boolean).join("\n"))
          .on_click((_e, cx) => {
            if (mine.length) open ? this.folded.add(key) : this.folded.delete(key);
            else run("mod.open", { name: MOD });
            cx.notify();
          })
          .child(icon(m.name ? "server" : "monitor", 14).text_color(t.dim))
          .child(v_flex().flex_1().min_w(0)
            .child(div().truncate().text_color(t.foreground).child(m.title))
            .child(div().truncate().text_size(11).text_color(t.dim).child(sub)))
          .children(m.view.badges.filter((b) => b.state !== "none").map((b) => pill(t, b.level, `${b.harness === "claude" ? "" : "codex "}${b.state === "ok" ? b.left ?? "ok" : b.state}`)))
          .when(!m.view.badges.length && m.view.state !== "unpaired", (el) => el.child(dot(t, m.view.level))),
      );
      if (!open) continue;
      for (const a of mine) {
        const h = agentHarness(a);
        const st = m.entry?.status;
        const b = st ? harnessBadge(st, h, m.entry.fetchedAt, now) : null;
        if (!b || b.state === "none" || b.state === "unpaired") continue;
        const name = a.tab_name && !/^\d+$/.test(a.tab_name) ? a.tab_name : `${a.space_name || a.program?.name || h}`;
        rows.push(
          h_flex().id(`afa-${a.address}`).pl(31).pr(8).h(26).flex_none().gap(8).items_center().rounded(7)
            .when(a.focused, (el) => el.bg(t.selected)).cursor_pointer().hover((st) => st.bg(t.hover))
            .tooltip(`${a.program?.name ?? HARNESS_NAMES[h]}: ${b.text}${b.warning ? ` (${b.warning})` : ""}`)
            .on_click(() => run("pane.focus", { pane: a.pane }))
            .child(div().flex_1().min_w(0).truncate().text_size(12).text_color(a.status === "idle" ? t.muted : t.foreground).child(name))
            .child(pill(t, b.level, b.state === "ok" ? b.left ?? "ok" : b.state)),
        );
      }
    }
    return v_flex().size_full().min_h(0).bg(t.chrome).border_t(1).border_color(t.border).text_size(13)
      .child(h_flex().px(16).h(41).pt(14).pb(5).flex_none().items_center().justify_between()
        .child(label(t, "Logins"))
        .child(div().id("af-open").text_color(t.dim).cursor_pointer().hover((st) => st.text_color(t.foreground))
          .tooltip("agentferry").on_click(() => run("mod.open", { name: MOD })).child(icon("ferry", 14))))
      .child(v_flex().id("af-list").flex_1().min_h(0).px(8).overflow_y_scrollbar().children(rows));
  }

  // ---- panel --------------------------------------------------------------------------------------------------

  panelView(t, now, cx) {
    const s = snapshot(now);
    const local = s.local;
    const v = s.here;
    const p = props() ?? {};
    const focus = shared(`${MOD}.focus`);
    const act = lastAction();
    const busy = act?.state === "running";
    const muted = (text) => div().text_size(12).text_color(t.dim).child(text);
    const line = (text, color = t.muted) => div().text_size(12).text_color(color).child(text);
    const card = (id) => v_flex().id(id).p(12).gap(6).rounded(9).border_1().border_color(t.border).bg(t.surface);

    // This computer.
    const here = card("af-here")
      .child(h_flex().gap(8).items_center()
        .child(icon("monitor", 15).text_color(t.dim))
        .child(div().flex_1().font_semibold().child(`This computer${local ? ` · ${local.label}` : ""}`))
        .when(Boolean(local), (el) => el.child(muted(`agentferry ${local.version}`))))
      .when(!local, (el) => el.child(line(v.state === "loading" ? "Asking agentferry…" : `${v.summary}${v.warning ? `: ${v.warning}` : ""}`, levelColor(t, v.level)))
        .when(v.state === "missing", (el) => el.child(this.copyRow(t, "af-install-here", INSTALL))))
      .when(Boolean(local), (el) => el
        .child(line(`Role: ${ROLE_TEXT[role(local)]}${local.host ? ` · follows ${local.host.label} (${local.host.connected ? "connected" : "not connected"})` : ""}${(local.followers ?? []).length ? ` · ${local.followers.filter((f) => f.connected).length} of ${local.followers.length} followers connected` : ""}`))
        .children(v.badges.map((b) => h_flex().gap(8).items_center()
          .child(dot(t, b.level))
          .child(div().w(92).flex_none().text_size(12.5).child(HARNESS_NAMES[b.harness] ?? b.harness))
          .child(div().flex_1().min_w(0).truncate().text_size(12.5).text_color(t.foreground).child(b.state === "none" ? "no credential yet" : b.text))
          .when(Boolean(b.warning), (el) => el.child(pill(t, b.level, b.warning)))))
        .child(line(updateLine(local.update, now), t.dim))
        .when(Boolean(keepaliveLine(local.keepalive, now)), (el) => el.child(line(keepaliveLine(local.keepalive, now), t.dim)))
        .when(Boolean(refreshLine(local.refresh, now)), (el) => el.child(line(refreshLine(local.refresh, now), t.dim)))
        .when(Boolean(local.login), (el) => el.child(line(loginLine(local.login), loginActive(local.login) ? t.accent : t.dim)))
        .when(Boolean(local.remote_login), (el) => el.child(line(loginLine(local.remote_login), loginActive(local.remote_login) ? t.accent : t.dim)))
        .when(Boolean(entry(null)?.error), (el) => el.child(line(entry(null).error.message, t.blocked))));

    // A follower's sign-in shows a code to paste: it goes to the follower from here.
    const wantsCode = local?.remote_login && loginActive(local.remote_login) && local.remote_login.wants_code;
    const code = wantsCode && this.code ? card("af-code")
      .child(line(`The sign-in page for ${local.remote_login.peer} shows a code: paste it here, it goes to ${local.remote_login.peer}.`, t.foreground))
      .child(h_flex().gap(8)
        .child(Input.new(this.code).flex_1().h(32).px(10).rounded(8).border_1().border_color(t.input).bg(t.background).text_size(12.5).text_color(t.foreground))
        .child(button(t, "af-send-code", "Send", (_e, cx) => this.submitCode(cx), { primary: true }))) : null;

    // Machines.
    const machineCards = s.rows.map((r) => this.machineCard(t, r, local, focus, now, cx));
    const noMachines = s.rows.length === 0 ? card("af-nomachines")
      .child(line("No other machines in Herdr yet. Add one (Settings → Machines), and it shows here with its logins; pair it from here.", t.muted))
      .child(h_flex().child(button(t, "af-add-machine", "Add a machine…", () => run("app.settings", { section: "machines" }), { small: true }))) : null;
    const others = s.others.length ? card("af-others")
      .child(label(t, "Paired, not in Herdr"))
      .children(s.others.map((o) => h_flex().gap(8).items_center()
        .child(dot(t, o.connected ? "ok" : "warn"))
        .child(div().flex_1().text_size(12.5).child(o.label))
        .child(muted(`${o.relation === "source" ? "source" : "follower"} · ${o.connected ? "connected" : "not connected"}`)))) : null;

    // The last action's outcome.
    const result = act && now - act.at < 10 * 60_000 ? h_flex().gap(8).items_center().px(2)
      .child(dot(t, act.state === "ok" ? "ok" : act.state === "error" ? "error" : "warn"))
      .child(div().flex_1().min_w(0).text_size(12).text_color(act.state === "error" ? t.blocked : t.muted).child(act.message))
      .when(Boolean(act.canForce) && act.state === "error", (el) => el.child(button(t, "af-force", "Sign in there anyway", (_e, cx) => login(cx, act.machine, act.harness, true), { small: true, tooltip: "agentferry login --force: a sign-in there replaces what it follows for this harness until the source sends a new one" })))
      .when(Boolean(act.manual), (el) => el.child(button(t, "af-copy-manual", "Copy command", (_e, cx) => cx.write_to_clipboard(act.manual), { small: true }))) : null;

    const banner = focus?.view === "pair" ? "Pair a machine: pick one below. This computer becomes its source." :
      focus?.view === "login" ? (focus.machine
        ? `Sign in on ${focus.machine}${focus.harness ? ` (${HARNESS_NAMES[focus.harness]})` : ""}: the page opens in the browser on the source.`
        : `${focus.harness ? HARNESS_NAMES[focus.harness] : "An agent"} on this computer stopped on a sign-in error.`) : null;

    const refreshable = supportsRefresh(local);
    const actions = h_flex().gap(8).items_center()
      .child(button(t, "af-refresh", "Refresh now", (_e, cx) => refresh(cx), {
        primary: true, disabled: !local || !refreshable || busy,
        tooltip: !local ? "agentferry is not answering here" : refreshable ? "agentferry refresh: a fresh token for every follower now" : `Needs agentferry 0.4.0 (this one is ${local.version}): agentferry update`,
      }))
      .child(button(t, "af-recheck", "Check again", (_e, cx) => recheck(cx), { tooltip: "Ask every machine's agentferry now" }))
      .child(div().flex_1())
      .child(div().id("af-notify").text_size(11.5).text_color(t.dim).cursor_pointer().hover((st) => st.text_color(t.foreground))
        .tooltip("A notification when a Claude Code or Codex agent stops on a sign-in error")
        .on_click(() => setSetting("notify", !settings().notify))
        .child(`Sign-in alerts: ${settings().notify ? "on" : "off"}`));

    // A sign-in for an agent on this computer: on a source, the harness's own sign-in in a new tab; on a follower,
    // agentferry login (the page opens on its source).
    const hereSignIn = focus?.view === "login" && !focus.machine && focus.harness && local ? (
      local.host && !(local.sources ?? []).includes(focus.harness)
        ? button(t, "af-login-here", "Sign in through the source", (_e, cx) => login(cx, null, focus.harness), { small: true, primary: true })
        : button(t, "af-login-local", "Sign in here", () => run("tab.new", { name: "sign in", argv: SIGN_IN_ARGV[focus.harness] ?? SIGN_IN_ARGV.claude }), {
          small: true, primary: true, tooltip: `Runs ${(SIGN_IN_ARGV[focus.harness] ?? SIGN_IN_ARGV.claude).join(" ")} in a new tab; agentferry sends the new login to every follower`,
        })) : null;

    const body = v_flex().gap(10)
      .when(Boolean(banner), (el) => el.child(h_flex().gap(8).items_center().px(10).py(7).rounded(8).bg(t.accent + "1f")
        .child(div().flex_1().text_size(12).text_color(t.foreground).child(banner))
        .when(Boolean(hereSignIn), (el) => el.child(hereSignIn))))
      .child(here)
      .when(Boolean(code), (el) => el.child(code))
      .child(actions)
      .when(Boolean(result), (el) => el.child(result))
      .child(label(t, "Machines"))
      .children(machineCards)
      .when(Boolean(noMachines), (el) => el.child(noMachines))
      .when(Boolean(others), (el) => el.child(others));

    return v_flex().id("af-panel").size_full().min_h(0).bg(this.part === "panel" ? t.popover : t.background).text_color(t.foreground).text_size(13)
      .child(h_flex().px(18).pt(16).pb(10).gap(9).items_center().flex_none()
        .child(icon("ferry", 18).text_color(levelColor(t, v.level === "muted" ? "muted" : v.level)))
        .child(div().flex_1().text_size(15).font_semibold().child("agentferry"))
        .when(this.part === "panel", (el) => el.child(div().id("af-close").text_size(11).text_color(t.dim).cursor_pointer().on_click(() => closeOverlay(p.overlay)).child("Esc"))))
      .child(v_flex().id("af-body").flex_1().min_h(0).px(18).pb(18).overflow_y_scrollbar().child(body));
  }

  copyRow(t, id, text) {
    return h_flex().gap(8).items_center()
      .child(div().flex_1().min_w(0).truncate().text_size(11.5).text_color(t.muted).tooltip(text).child(text))
      .child(button(t, id, "Copy", (_e, cx) => cx.write_to_clipboard(text), { small: true }));
  }

  machineCard(t, r, local, focus, now, cx) {
    const v = r.view;
    const own = entry(r.name)?.status ?? null;
    const id = `af-m-${r.name}`;
    const focused = focus?.machine === r.name;
    const relation = r.relation === "follower" ? `follows this machine · ${r.peer.connected ? "connected" : "not connected"}`
      : r.relation === "source" ? `this machine follows it · ${r.peer.connected ? "connected" : "not connected"}`
        : own ? (role(own) === "none" ? "not paired" : `paired elsewhere (${ROLE_TEXT[role(own)]}${own.host ? ` of ${own.host.label}` : ""})`) : null;
    // A machine reached with a command (--via: fly, wsl) has no ssh host worth showing.
    const host = r.machine?.host && !r.machine.via && r.machine.host !== r.name ? r.machine.host : null;
    const canPair = !r.relation && Boolean(own) && Boolean(local) && !local.host;
    const peer = r.peer;
    const allowed = local?.remote_auth || peer?.remote_auth;
    const harnesses = v.badges.length ? v.badges : [];

    let c = v_flex().id(id).p(12).gap(6).rounded(9).border_1().border_color(focused ? t.accent : t.border).bg(t.surface)
      .child(h_flex().gap(8).items_center()
        .child(icon("server", 15).text_color(t.dim))
        .child(div().font_semibold().child(r.name))
        .when(Boolean(host), (el) => el.child(div().text_size(11.5).text_color(t.dim).child(host)))
        .child(div().flex_1())
        .when(Boolean(own), (el) => el.child(div().text_size(11.5).text_color(t.dim).child(`agentferry ${own.version}`))))
      .when(Boolean(relation), (el) => el.child(div().text_size(12).text_color(t.muted).child(relation)))
      .when(!own, (el) => el.child(div().text_size(12).text_color(levelColor(t, v.level)).child(`${v.summary}${v.warning ? `: ${v.warning}` : ""}`)));
    if (v.state === "missing") c = c.child(this.copyRow(t, `${id}-install`, INSTALL));
    if (v.state === "down") c = c.child(this.copyRow(t, `${id}-svc`, "agentferry service install"));
    c = c.children(harnesses.map((b) => h_flex().gap(8).items_center()
      .child(dot(t, b.level))
      .child(div().w(92).flex_none().text_size(12.5).child(HARNESS_NAMES[b.harness] ?? b.harness))
      .child(div().flex_1().min_w(0).truncate().text_size(12.5).text_color(t.foreground).child(b.state === "none" ? "not ferried" : b.text))
      .when(Boolean(b.warning), (el) => el.child(pill(t, b.level, b.warning)))
      .when(r.relation === "follower" && allowed, (el) => el.child(button(t, `${id}-login-${b.harness}`, "Sign in", (_e, cx) => login(cx, r.name, b.harness), {
        small: true, primary: focused && focus?.harness === b.harness,
        tooltip: `agentferry login ${b.harness} on ${r.name}: its sign-in page opens in this machine's browser`,
      })))));
    if (own?.login) c = c.child(div().text_size(12).text_color(loginActive(own.login) ? t.accent : t.dim).child(loginLine(own.login)));
    const buttons = [];
    if (canPair) buttons.push(button(t, `${id}-pair`, "Pair with this machine", (_e, cx) => pair(cx, r.name), {
      primary: focus?.view === "pair", tooltip: `agentferry pair here, then agentferry follow <ticket> on ${r.name}`,
    }));
    if (r.relation === "follower" && peer && !allowed) buttons.push(button(t, `${id}-allow`, "Allow sign-in from it", (_e, cx) => allowRemoteAuth(cx, peer, r.name), {
      tooltip: `agentferry remote-auth allow: ${r.name} may open its sign-in pages in this machine's browser (only https pages on known sign-in sites)`,
    }));
    if (r.relation === "follower" && allowed && !harnesses.some((b) => b.harness === "codex")) buttons.push(button(t, `${id}-login-codex`, "Sign in Codex", (_e, cx) => login(cx, r.name, "codex"), { small: true }));
    if (buttons.length) c = c.child(h_flex().gap(8).pt(2).children(buttons));
    if (focused && focus?.view === "login" && r.relation !== "follower") {
      c = c.child(div().text_size(12).text_color(t.dim).child(r.relation ? "This machine follows it: sign in there." : "Pair it first: remote sign-in works through the source."));
    }
    return c;
  }
}
