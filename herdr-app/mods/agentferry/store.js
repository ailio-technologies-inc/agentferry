// The mod's data: every machine's `agentferry status --json`, kept current with the daemon's long poll
// (`status --json --wait 50`: it answers as soon as a credential, a connection or a sign-in changes, else after 50 s),
// run on each machine through herdr-core (the herdr module's exec with `on`). No polling of our own.
//
// One copy of the mod does the fetching (a lease: whichever copy shows first; another takes over within 30 s if it
// goes) and also watches agents for sign-in errors. The data lives here, in module scope, which every copy of the mod
// shares; a change bumps the shared key "agentferry.rev" so every copy redraws. Account labels never go to shared.json.

import {
  exec as execArgv, hc, agents, spaces, machines as liveMachines, shared, setShared, notify, checking,
} from "herdr";
import { agentHarness, HARNESS_NAMES, isMissingCommand, supportsRefresh } from "./core/status.js";
import { parseTicket } from "./core/machines.js";
import { looksLikeAuthError, stoppedNow } from "./core/signin.js";

export const MOD = "agentferry";
const WAIT_SECS = 50;
const LEASE_MS = 30_000;
const NOTIFY_EVERY_MS = 10 * 60_000;

const S = {
  owner: null, // the copy that fetches
  beat: 0,
  gen: 0, // bumped when the owner changes: old loops end
  data: {}, // machine name ("" here) -> { status, error, fetchedAt }
  hosts: [], // `hc machine ls --json` machines
  hostsAt: 0,
  loops: new Set(),
  bins: {}, // machine -> the agentferry that worked there
  agentStatus: null,
  notified: {},
  action: null, // the last action: { kind, machine, harness, state: running|ok|error, message, at, next? }
  panelOpen: false,
  lastCommand: { name: null, at: 0 },
};

export const DEFAULTS = { notify: true, bin: null, waitSecs: WAIT_SECS };
export function settings() {
  const s = shared(`${MOD}.settings`);
  return { ...DEFAULTS, ...(s && typeof s === "object" ? s : {}) };
}
export function setSetting(key, value) {
  setShared(`${MOD}.settings`, { ...settings(), [key]: value });
}

/** Redraw every copy (and any other mod reading the key). */
function bump() {
  setShared(`${MOD}.rev`, Date.now());
}

export const entry = (machine) => S.data[machine ?? ""] ?? null;
export const localStatus = () => entry(null)?.status ?? null;
export const hosts = () => S.hosts;
export const lastAction = () => S.action;
export const panel = { set open(v) { S.panelOpen = v; }, get open() { return S.panelOpen; } };

// Every machine Herdr knows (not temporary ones), with what `hc machine ls` says of it.
export function appMachines() {
  const byName = new Map(S.hosts.map((h) => [h.name, h]));
  const names = liveMachines().map((m) => m.name).filter(Boolean);
  for (const h of S.hosts) if (!h.temporary && !names.includes(h.name)) names.push(h.name);
  return names.map((n) => byName.get(n) ?? { name: n });
}

/** Runs agentferry on a machine (null: here): `agentferry` on its PATH, else ~/.local/bin or ~/.cargo/bin. */
export async function af(machine, args, timeout = 30_000) {
  const on = machine || null;
  const key = on ?? "";
  const custom = !on && settings().bin;
  const tries = S.bins[key] ? [S.bins[key]] : custom ? [custom] : ["agentferry", "~/.local/bin/agentferry", "~/.cargo/bin/agentferry"];
  let last = null;
  for (const bin of tries) {
    let r;
    try {
      r = bin.startsWith("~/")
        ? await execArgv("sh", ["-c", `exec "$HOME/${bin.slice(2)}" "$@"`, "agentferry", ...args], { on, timeout })
        : await execArgv(bin, args, { on, timeout });
    } catch (e) {
      const msg = String(e?.message ?? e);
      last = { kind: /unreachable|connect|offline|machine|ssh|timed? ?out/i.test(msg) && !/not found|no such file|ENOENT/i.test(msg) ? "unreachable" : "missing", message: msg };
      if (last.kind === "unreachable") throw Object.assign(new Error(msg), { kind: "unreachable" });
      continue;
    }
    if (bin.startsWith("~/") && r.code === 127) {
      last = { kind: "missing", message: r.stderr.trim() };
      continue;
    }
    S.bins[key] = bin;
    return r;
  }
  throw Object.assign(new Error(last?.message ?? "agentferry not found"), { kind: last?.kind ?? "missing" });
}

/** One status of a machine; `wait`: long poll. Records it and redraws. */
async function fetchStatus(machine, wait) {
  const key = machine ?? "";
  const prev = S.data[key];
  const args = ["status", "--json", ...(wait ? ["--wait", String(settings().waitSecs)] : [])];
  let next;
  try {
    const r = await af(machine, args, (wait ? settings().waitSecs + 40 : 30) * 1000);
    if (r.code === 0) {
      next = { status: JSON.parse(r.stdout), error: null, fetchedAt: Date.now() };
    } else {
      const text = (r.stderr || r.stdout).trim();
      const kind = /not running|connection refused|no such file or directory.*sock|daemon/i.test(text) ? "down"
        : /unexpected argument '--wait'|unexpected argument '--json'/.test(text) ? "old" : "failed";
      next = { status: prev?.status ?? null, error: { kind, message: text.split("\n")[0] }, fetchedAt: prev?.fetchedAt ?? Date.now() };
      if (kind === "down") next.status = null;
    }
  } catch (e) {
    next = { status: e.kind === "unreachable" ? prev?.status ?? null : null, error: { kind: e.kind ?? "failed", message: String(e?.message ?? e) }, fetchedAt: prev?.fetchedAt ?? Date.now() };
  }
  S.data[key] = next;
  bump();
  return next;
}

/** The fetch loop for one machine: long polls while this copy owns the lease and Herdr still has the machine. */
function startLoop(machine, cx) {
  const key = machine ?? "";
  if (S.loops.has(key)) return;
  S.loops.add(key);
  const gen = S.gen;
  cx.spawn(async (cx) => {
    let first = true;
    try {
      while (S.gen === gen && (machine === null || appMachines().some((m) => m.name === machine))) {
        const host = S.hosts.find((h) => h.name === machine);
        if (machine && host?.state && host.state !== "connected") {
          S.data[key] = { status: null, error: { kind: "unreachable", message: `${machine} is ${host.state}` }, fetchedAt: Date.now() };
          bump();
          await cx.sleep(30_000);
          continue;
        }
        const r = await fetchStatus(machine, !first);
        first = false;
        if (r.error?.kind === "old") {
          // An agentferry without `status --wait` (before 0.3.0): ask once a minute instead.
          await cx.sleep(60_000);
          first = true;
        } else if (r.error) {
          await cx.sleep(60_000);
          first = true;
        }
      }
    } finally {
      S.loops.delete(key);
    }
  });
}

async function refreshHosts() {
  try {
    const r = await hc(["machine", "ls", "--json"]);
    const v = JSON.parse(r.stdout || "{}");
    S.hosts = (v.machines ?? []).filter((m) => !m.temporary);
  } catch {
    // Keep the last list.
  }
  S.hostsAt = Date.now();
}

/**
 * Every copy calls this from init. The first to come becomes the fetcher; the others stand by and take over if it
 * goes quiet. `view.id` names the copy.
 */
export function attach(view, cx) {
  if (checking()) return;
  const tick = (cx) => {
    const now = Date.now();
    if (S.owner && S.owner !== view.id && now - S.beat < LEASE_MS) return;
    if (S.owner !== view.id) {
      S.owner = view.id;
      S.gen += 1;
      S.agentStatus = null;
      S.loops.clear();
    }
    S.beat = now;
    const names = new Set(liveMachines().map((m) => m.name).filter(Boolean));
    const known = new Set(S.hosts.map((h) => h.name));
    if (now - S.hostsAt > 5 * 60_000 || [...names].some((n) => !known.has(n))) {
      cx.spawn(async (cx) => {
        await refreshHosts();
        for (const m of [null, ...appMachines().map((m) => m.name)]) startLoop(m, cx);
      });
    }
    for (const m of [null, ...appMachines().map((m) => m.name)]) startLoop(m, cx);
    watchAgents(cx);
  };
  tick(cx);
  cx.timer.every(10_000, (cx) => tick(cx));
  cx.timer.every(3_000, (cx) => { if (S.owner === view.id) watchAgents(cx); });
}

export function detach(view) {
  if (S.owner === view.id) {
    S.owner = null;
    S.beat = 0;
    S.gen += 1;
  }
}

// Agents that stop on a sign-in error: look at the screen of a Claude Code or Codex terminal when it stops, and post
// one notification (per terminal, at most every 10 minutes) that opens remote sign-in.
function watchAgents(cx) {
  const list = agents();
  const first = S.agentStatus === null;
  const prev = S.agentStatus ?? {};
  S.agentStatus = Object.fromEntries(list.map((a) => [a.address, a.status]));
  if (first || !settings().notify) return;
  for (const a of list) {
    const harness = agentHarness(a);
    if (!harness || !stoppedNow(prev[a.address], a.status)) continue;
    cx.spawn(async () => {
      let text = "";
      try {
        text = (await hc(["read", a.address, "--lines", "60"])).stdout;
      } catch {
        return;
      }
      if (!looksLikeAuthError(text)) return;
      const now = Date.now();
      if (now - (S.notified[a.address] ?? 0) < NOTIFY_EVERY_MS) return;
      S.notified[a.address] = now;
      const machine = spaces().find((s) => s.id === a.space)?.machine ?? null;
      setShared(`${MOD}.focus`, { view: "login", machine, harness, terminal: a.address, at: now });
      notify({
        title: `${HARNESS_NAMES[harness]}${machine ? ` on ${machine}` : ""} needs to sign in`,
        body: "Click to sign in with the browser on your main machine (agentferry).",
        level: "warning",
        timeout: 20_000,
        action: { name: "mod.open", args: { name: MOD } },
      });
    });
  }
}

/** Fetch these machines now (after an action), besides their long polls. */
export function recheck(cx, list) {
  const all = list ?? [null, ...appMachines().map((m) => m.name)];
  cx.spawn(async () => {
    await refreshHosts();
    await Promise.all(all.map((m) => fetchStatus(m, false)));
  });
}

function setAction(a) {
  S.action = { ...a, at: Date.now() };
  bump();
}

const firstLine = (r) => (r.stderr || r.stdout || "").trim().split("\n").filter(Boolean).pop() ?? "";

/** Pair: `agentferry pair` here, then `agentferry follow <ticket>` on the machine. */
export function pair(cx, machine) {
  setAction({ kind: "pair", machine, state: "running", message: `Getting a ticket here…` });
  cx.spawn(async (cx) => {
    try {
      const p = await af(null, ["pair"]);
      const ticket = parseTicket(p.stdout);
      if (p.code !== 0 || !ticket) return setAction({ kind: "pair", machine, state: "error", message: `agentferry pair failed here: ${firstLine(p) || "no ticket"}` });
      setAction({ kind: "pair", machine, state: "running", message: `Following this machine on ${machine}…` });
      const f = await af(machine, ["follow", ticket], 60_000);
      if (f.code !== 0) return setAction({ kind: "pair", machine, state: "error", message: `On ${machine}: ${firstLine(f)}`, manual: `agentferry follow ${ticket}` });
      setAction({ kind: "pair", machine, state: "ok", message: `${machine} now follows this machine.` });
    } catch (e) {
      setAction({ kind: "pair", machine, state: "error", message: e.kind === "missing" ? `agentferry is not installed on ${machine ?? "this machine"}` : String(e.message ?? e) });
    }
    recheck(cx, [null, machine]);
  });
}

/** Refresh now (agentferry 0.4.0): on a source, Claude Code refreshes its token; on a follower, it asks the source. */
export function refresh(cx) {
  const local = localStatus();
  if (local && !supportsRefresh(local)) {
    return setAction({ kind: "refresh", state: "error", message: `agentferry ${local.version} has no refresh: update it (agentferry update) to 0.4.0 or newer.` });
  }
  setAction({ kind: "refresh", state: "running", message: "Refreshing…" });
  cx.spawn(async (cx) => {
    try {
      const r = await af(null, ["refresh", "--json"], 300_000);
      if (isMissingCommand(r.stderr)) return setAction({ kind: "refresh", state: "error", message: "This agentferry has no refresh: update it to 0.4.0 or newer." });
      let rep = null;
      try { rep = JSON.parse(r.stdout); } catch { /* text */ }
      const ok = r.code === 0 && rep?.ok !== false;
      setAction({ kind: "refresh", state: ok ? "ok" : "error", message: rep?.message || firstLine(r) || (ok ? "Refreshed." : "Refresh failed.") });
    } catch (e) {
      setAction({ kind: "refresh", state: "error", message: String(e.message ?? e) });
    }
    recheck(cx);
  });
}

/** Remote sign-in: `agentferry login <harness> --no-wait` on the machine; its page opens in the source's browser. */
export function login(cx, machine, harness, force = false) {
  setAction({ kind: "login", machine, harness, state: "running", message: `Starting the ${HARNESS_NAMES[harness]} sign-in on ${machine ?? "this machine"}…` });
  cx.spawn(async (cx) => {
    try {
      const r = await af(machine, ["login", harness, "--no-wait", ...(force ? ["--force"] : [])], 60_000);
      if (r.code === 0) {
        setAction({ kind: "login", machine, harness, state: "ok", message: `The sign-in page opens in the browser on the source. Approve it there.` });
      } else {
        const msg = firstLine(r);
        setAction({ kind: "login", machine, harness, state: "error", message: msg, canForce: /--force/.test(msg) });
      }
    } catch (e) {
      setAction({ kind: "login", machine, harness, state: "error", message: String(e.message ?? e) });
    }
    recheck(cx, [null, machine]);
  });
}

/** On the source: the code a follower's sign-in page showed (`agentferry login-code`). */
export function sendCode(cx, code) {
  const c = String(code ?? "").trim();
  if (!c) return;
  setAction({ kind: "code", state: "running", message: "Sending the code…" });
  cx.spawn(async (cx) => {
    try {
      const r = await af(null, ["login-code", c]);
      setAction({ kind: "code", state: r.code === 0 ? "ok" : "error", message: firstLine(r) || (r.code === 0 ? "Code sent." : "Could not send the code.") });
    } catch (e) {
      setAction({ kind: "code", state: "error", message: String(e.message ?? e) });
    }
    recheck(cx);
  });
}

/** On the source: let a follower have its sign-in pages opened here. */
export function allowRemoteAuth(cx, peer, machine) {
  setAction({ kind: "allow", machine, state: "running", message: `Allowing sign-in pages from ${peer.label}…` });
  cx.spawn(async (cx) => {
    try {
      const r = await af(null, ["remote-auth", "allow", peer.id]);
      setAction({ kind: "allow", machine, state: r.code === 0 ? "ok" : "error", message: firstLine(r) });
    } catch (e) {
      setAction({ kind: "allow", machine, state: "error", message: String(e.message ?? e) });
    }
    recheck(cx, [null]);
  });
}

/** Commands from keys and the palette (`agentferry.<name>`), handled once even when several copies listen. */
export function command(name, cx) {
  const now = Date.now();
  if (S.lastCommand.name === name && now - S.lastCommand.at < 800) return null;
  S.lastCommand = { name, at: now };
  if (name === "refresh") {
    refresh(cx);
    if (!S.panelOpen) notify({ title: "agentferry: refreshing", body: "Open agentferry to see how it went.", level: "info", timeout: 4000, action: { name: "mod.open", args: { name: MOD } } });
    return null;
  }
  const view = { pair: "pair", login: "login", status: "status", open: "status" }[name];
  if (!view) return null;
  setShared(`${MOD}.focus`, { view, at: now });
  return S.panelOpen ? null : "open";
}
