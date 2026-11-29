// What a machine's `agentferry status --json` means for the screen: its role, one badge per harness, a summary.
// Pure functions (no "herdr" import), shared by the views and the tests (herdr-app/test). They mirror
// `status --badge` in src/main.rs (badge_for) and human_left in src/util.rs, so the app and the CLI say the same.

export const HARNESSES = ["claude", "codex"];
export const HARNESS_NAMES = { claude: "Claude Code", codex: "Codex" };

/** "3h 58m", "2d 4h", "12m", "40s" or "expired", from a number of seconds left. */
export function humanLeft(secs) {
  const d = Math.floor(secs);
  if (!(d > 0)) return "expired";
  if (d >= 86400) return `${Math.floor(d / 86400)}d ${Math.floor((d % 86400) / 3600)}h`;
  if (d >= 3600) return `${Math.floor(d / 3600)}h ${Math.floor((d % 3600) / 60)}m`;
  if (d >= 60) return `${Math.floor(d / 60)}m`;
  return `${d}s`;
}

/** "3h 58m ago" style, for timestamps in the past (Unix ms). */
export function humanAgo(at, now) {
  if (!at) return "never";
  const s = Math.floor((now - at) / 1000);
  if (s < 60) return "just now";
  return `${humanLeft(s)} ago`;
}

/** Seconds left on a harness's credential now, measured on this computer's clock: the daemon's `time_left_secs` (on its
 *  own clock, when it answered) minus the time since, so a remote machine's clock skew doesn't matter. */
export function secondsLeft(h, fetchedAt, now) {
  if (typeof h.time_left_secs === "number") return h.time_left_secs - (now - fetchedAt) / 1000;
  if (typeof h.expires_at === "number") return (h.expires_at - now) / 1000;
  return null;
}

/** This machine's role: "source", "follower", "both" or "none". */
export function role(status) {
  if (!status) return "none";
  const src = (status.sources ?? []).length > 0;
  const fol = Boolean(status.host);
  return src && fol ? "both" : src ? "source" : fol ? "follower" : "none";
}

/** `level` drives the color: ok (done), warn (working), error (blocked), muted (dim). */
const LEVEL = { ok: "ok", offline: "warn", stale: "error", none: "muted", unpaired: "muted" };

/**
 * One harness's badge, as `agentferry status --badge <harness>` prints it:
 * { harness, state: ok|offline|stale|none|unpaired, account, left, text, warning, level }.
 * `text` is the token ("you@example.com · 3h 58m"), `warning` what is wrong ("source offline"), or "".
 */
export function harnessBadge(status, harness, fetchedAt, now) {
  const h = (status?.harnesses ?? []).find((x) => x.harness === harness);
  if (!h) {
    const state = !status || ((status.sources ?? []).length === 0 && !status.host) ? "unpaired" : "none";
    return { harness, state, account: null, left: null, text: "", warning: "", level: LEVEL[state], role: null };
  }
  const account = h.account_label ?? "-";
  const secs = secondsLeft(h, fetchedAt, now);
  let left = null;
  if (secs !== null) left = humanLeft(secs);
  else if (h.credential === "none") left = "no credential";
  const text = left ? `${account} · ${left}` : account;
  const connected = !status.host || status.host.connected;
  // The daemon's `fresh` was true when it answered; a credential that ran out since is stale now.
  const fresh = Boolean(h.fresh) && !(secs !== null && secs <= 0);
  let state = "ok";
  let warning = "";
  if (h.role === "follower" && !fresh && !connected) [state, warning] = ["stale", "auth stale · source offline"];
  else if (h.role === "follower" && !fresh) [state, warning] = ["stale", "auth stale"];
  else if (h.role === "follower" && !connected) [state, warning] = ["offline", "source offline"];
  else if (h.role === "source" && !fresh) [state, warning] = ["stale", "auth stale · sign in again"];
  return { harness, state, account, left, text, warning, level: LEVEL[state], role: h.role, credential: h.credential ?? null, secs };
}

const RANK = { error: 3, warn: 2, ok: 1, muted: 0 };
export const worse = (a, b) => (RANK[b] > RANK[a] ? b : a);

/**
 * A machine as the screen shows it, from one poll of it: `entry` is { status, error, fetchedAt } where error is null or
 * { kind: missing|down|unreachable|old|failed, message }.
 * Returns { state, level, role, label, version, badges: [harnessBadge], summary, warning }.
 */
export function machineView(entry, now) {
  if (!entry || (!entry.status && !entry.error)) {
    return { state: "loading", level: "muted", role: "none", badges: [], summary: "checking…", warning: "" };
  }
  if (entry.error && !entry.status) {
    const summary = {
      missing: "agentferry not installed",
      down: "agentferry not running",
      unreachable: "machine unreachable",
      old: "agentferry too old",
    }[entry.error.kind] ?? "status failed";
    return { state: entry.error.kind, level: entry.error.kind === "missing" ? "muted" : "warn", role: "none", badges: [], summary, warning: entry.error.message ?? "" };
  }
  const s = entry.status;
  const names = [...new Set([...(s.harnesses ?? []).map((h) => h.harness), ...(s.sources ?? [])])];
  const badges = names.map((n) => harnessBadge(s, n, entry.fetchedAt, now));
  const r = role(s);
  let level = badges.reduce((l, b) => worse(l, b.level), badges.length ? "ok" : "muted");
  let warning = badges.map((b) => b.warning).find(Boolean) ?? "";
  // A poll that failed after one that worked: show what we had, marked as old.
  if (entry.error) {
    level = worse(level, "warn");
    warning = warning || "status out of date";
  }
  const summary = r === "none" ? "not paired" : badges.map((b) => `${b.harness} ${b.left ?? b.state}`).join(" · ");
  return { state: r === "none" ? "unpaired" : "ok", level, role: r, label: s.label, version: s.version, nodeId: s.node_id, badges, summary, warning, status: s };
}

/** Whether this agentferry has `agentferry refresh` (0.4.0): its status says so, or its version is new enough. */
export function supportsRefresh(status) {
  if (!status) return false;
  if (status.refresh !== undefined) return true;
  return versionAtLeast(status.version, "0.4.0");
}

export function versionAtLeast(v, min) {
  const p = (x) => String(x ?? "").replace(/^v/, "").split(/[.-]/).slice(0, 3).map((n) => parseInt(n, 10) || 0);
  const [a, b] = [p(v), p(min)];
  for (let i = 0; i < 3; i++) if (a[i] !== b[i]) return a[i] > b[i];
  return true;
}

/** What `agentferry refresh` printed when the binary has no such command (an agentferry older than 0.4.0). */
export const isMissingCommand = (stderr) => /unrecognized subcommand|unexpected argument|invalid subcommand/i.test(stderr ?? "");

/** The harness an agent runs, from what it reports (`app`, OSC 7501) or its program: claude, codex, or null. */
export function agentHarness(agent) {
  const keys = [agent?.app, agent?.program?.key].map((k) => String(k ?? "").toLowerCase());
  if (keys.some((k) => k === "claude" || k === "claude-code" || k.startsWith("claude"))) return "claude";
  if (keys.some((k) => k === "codex" || k.startsWith("codex"))) return "codex";
  return null;
}

/** One line on the update state: "0.3.0, up to date · auto-update on", "0.4.0 available". */
export function updateLine(u, now) {
  if (!u) return "updates: off";
  const parts = [];
  if (u.latest && u.latest !== u.current && versionAtLeast(u.latest, u.current)) parts.push(`${u.latest} available`);
  else if (u.latest) parts.push("up to date");
  else parts.push("not checked yet");
  parts.push(`auto-update ${u.auto_update ? "on" : "off"}`);
  if (u.last_check) parts.push(`checked ${humanAgo(u.last_check, now)}`);
  if (u.last_error) parts.push(`last check failed: ${u.last_error}`);
  return parts.join(" · ");
}

/** One line on the source keepalive. */
export function keepaliveLine(k, now) {
  if (!k) return null;
  if (!k.enabled) return "keepalive: off";
  if (!k.last_run_at) return "keepalive: on, not run yet";
  return `keepalive: on · last run ${humanAgo(k.last_run_at, now)}${k.last_result ? ` (${k.last_result})` : ""}`;
}

/** One line on refresh on sync (agentferry 0.4.0 and newer). */
export function refreshLine(r, now) {
  if (!r) return null;
  const head = r.running ? "refresh: running now" : `refresh on sync: ${r.on_sync ? "on" : "off"}`;
  if (!r.last) return head;
  const l = r.last;
  return `${head} · last ${humanAgo(l.at, now)} (${l.trigger}): ${l.ok ? "ok" : "failed"}${l.message && !l.ok ? `, ${l.message}` : ""}`;
}

/** A sign-in in progress or just over (status.login / status.remote_login), for one line. */
export function loginLine(l) {
  if (!l) return null;
  const where = l.site ? ` on ${l.site}` : "";
  const what = {
    starting: "starting",
    waiting: "waiting for the source",
    opened: l.wants_code ? `page open${where}: paste the code it shows` : `page open${where}`,
    done: "signed in",
    failed: "failed",
    refused: "refused by the source",
  }[l.state] ?? l.state;
  return `${HARNESS_NAMES[l.harness] ?? l.harness} sign-in (${l.peer}): ${what}${l.message ? ` (${l.message})` : ""}`;
}

/** Whether a sign-in is still going (not done, failed or refused). */
export const loginActive = (l) => Boolean(l) && !["done", "failed", "refused"].includes(l.state);
