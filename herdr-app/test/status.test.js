import { test } from "node:test";
import assert from "node:assert/strict";
import {
  humanLeft, harnessBadge, machineView, role, supportsRefresh, versionAtLeast, isMissingCommand, agentHarness,
  updateLine, refreshLine, loginLine, loginActive, secondsLeft, worse,
} from "../mods/agentferry/core/status.js";

const NOW = 1_800_000_000_000;
const SRC = "a".repeat(64);
const FOL = "b".repeat(64);

const harness = (over = {}) => ({
  harness: "claude", role: "source", account_id: "acct", account_label: "you@example.com", credential: "live",
  expires_at: NOW + 4 * 3600_000 + 60_000, generation: 1, standing_accounts: 0, fresh: true, time_left_secs: 4 * 3600 + 60, ...over,
});
const source = (over = {}) => ({
  node_id: SRC, label: "studio", version: "0.3.0", sources: ["claude"], host: null,
  followers: [{ id: FOL, label: "box", connected: true, paired_at: 1, remote_auth: false }],
  harnesses: [harness()], update: null, remote_auth: false, login: null, remote_login: null, keepalive: null, ...over,
});
const follower = (over = {}, h = {}) => ({
  node_id: FOL, label: "box", version: "0.3.0", sources: [], followers: [],
  host: { id: SRC, label: "studio", connected: true, paired_at: 1, remote_auth: false },
  harnesses: [harness({ role: "follower", ...h })], update: null, remote_auth: false, login: null, remote_login: null, keepalive: null, ...over,
});

test("humanLeft matches the CLI's human_left", () => {
  assert.equal(humanLeft(0), "expired");
  assert.equal(humanLeft(-5), "expired");
  assert.equal(humanLeft(40), "40s");
  assert.equal(humanLeft(12 * 60 + 59), "12m");
  assert.equal(humanLeft(3 * 3600 + 58 * 60 + 7), "3h 58m");
  assert.equal(humanLeft(2 * 86400 + 4 * 3600 + 1), "2d 4h");
});

test("badge: a fresh source is ok, with account and time left", () => {
  const b = harnessBadge(source(), "claude", NOW, NOW);
  assert.equal(b.state, "ok");
  assert.equal(b.level, "ok");
  assert.equal(b.text, "you@example.com · 4h 1m");
  assert.equal(b.warning, "");
});

test("badge: a stale source says to sign in again", () => {
  const b = harnessBadge(source({ harnesses: [harness({ fresh: false, time_left_secs: -120 })] }), "claude", NOW, NOW);
  assert.equal(b.state, "stale");
  assert.equal(b.level, "error");
  assert.equal(b.warning, "auth stale · sign in again");
  assert.equal(b.left, "expired");
});

test("badge: follower states mirror status --badge", () => {
  const ok = harnessBadge(follower(), "claude", NOW, NOW);
  assert.deepEqual([ok.state, ok.warning, ok.level], ["ok", "", "ok"]);

  const off = follower({ host: { id: SRC, label: "studio", connected: false } });
  const b1 = harnessBadge(off, "claude", NOW, NOW);
  assert.deepEqual([b1.state, b1.warning, b1.level], ["offline", "source offline", "warn"]);

  const b2 = harnessBadge(follower({}, { fresh: false }), "claude", NOW, NOW);
  assert.deepEqual([b2.state, b2.warning, b2.level], ["stale", "auth stale", "error"]);

  const b3 = harnessBadge(follower({ host: { id: SRC, label: "studio", connected: false } }, { fresh: false }), "claude", NOW, NOW);
  assert.deepEqual([b3.state, b3.warning], ["stale", "auth stale · source offline"]);
});

test("badge: a harness not ferried is none, an unpaired machine unpaired", () => {
  assert.equal(harnessBadge(source(), "codex", NOW, NOW).state, "none");
  const lone = { ...source(), sources: [], host: null, followers: [], harnesses: [] };
  assert.equal(harnessBadge(lone, "claude", NOW, NOW).state, "unpaired");
  assert.equal(harnessBadge(null, "claude", NOW, NOW).state, "unpaired");
});

test("badge: time left counts down from when the status was fetched, whatever the remote clock says", () => {
  // The remote's expires_at is an hour off (its clock), but time_left_secs is what it measured.
  const s = follower({}, { expires_at: NOW + 99 * 3600_000, time_left_secs: 600 });
  const fetched = NOW;
  assert.equal(harnessBadge(s, "claude", fetched, NOW + 120_000).left, "8m");
  assert.equal(Math.round(secondsLeft(s.harnesses[0], fetched, NOW + 120_000)), 480);
});

test("badge: a credential that ran out after the fetch turns stale without a new fetch", () => {
  const s = follower({}, { time_left_secs: 30 });
  const b = harnessBadge(s, "claude", NOW, NOW + 60_000);
  assert.equal(b.state, "stale");
  assert.equal(b.left, "expired");
});

test("badge: a standing credential with no expiry shows the account alone; none shows no credential", () => {
  const b = harnessBadge(follower({}, { credential: "standing", expires_at: null, time_left_secs: null }), "claude", NOW, NOW);
  assert.equal(b.text, "you@example.com");
  assert.equal(b.state, "ok");
  const n = harnessBadge(follower({}, { credential: "none", expires_at: null, time_left_secs: null, fresh: false }), "claude", NOW, NOW);
  assert.equal(n.text, "you@example.com · no credential");
});

test("role", () => {
  assert.equal(role(source()), "source");
  assert.equal(role(follower()), "follower");
  assert.equal(role({ ...follower(), sources: ["codex"] }), "both");
  assert.equal(role({ sources: [], host: null }), "none");
  assert.equal(role(null), "none");
});

test("machineView: errors without a status", () => {
  assert.equal(machineView(null, NOW).state, "loading");
  const m = machineView({ status: null, error: { kind: "missing", message: "no agentferry" }, fetchedAt: NOW }, NOW);
  assert.deepEqual([m.state, m.level, m.summary], ["missing", "muted", "agentferry not installed"]);
  const d = machineView({ status: null, error: { kind: "down" }, fetchedAt: NOW }, NOW);
  assert.deepEqual([d.state, d.level, d.summary], ["down", "warn", "agentferry not running"]);
  assert.equal(machineView({ status: null, error: { kind: "unreachable" }, fetchedAt: NOW }, NOW).summary, "machine unreachable");
});

test("machineView: the worst harness decides the level; a failed refresh keeps the last status, marked", () => {
  const two = source({ sources: ["claude", "codex"], harnesses: [harness(), harness({ harness: "codex", fresh: false, time_left_secs: -1 })] });
  const v = machineView({ status: two, error: null, fetchedAt: NOW }, NOW);
  assert.equal(v.level, "error");
  assert.equal(v.badges.length, 2);
  assert.equal(v.summary, "claude 4h 1m · codex expired");
  assert.equal(v.warning, "auth stale · sign in again");

  const old = machineView({ status: source(), error: { kind: "unreachable" }, fetchedAt: NOW }, NOW);
  assert.equal(old.level, "warn");
  assert.equal(old.warning, "status out of date");
});

test("machineView: a machine that is the source for a harness it has no credential for still shows it", () => {
  const v = machineView({ status: source({ sources: ["claude", "codex"] }), error: null, fetchedAt: NOW }, NOW);
  assert.deepEqual(v.badges.map((b) => [b.harness, b.state]), [["claude", "ok"], ["codex", "none"]]);
});

test("machineView: unpaired", () => {
  const v = machineView({ status: { ...source(), sources: [], harnesses: [], followers: [] }, error: null, fetchedAt: NOW }, NOW);
  assert.deepEqual([v.state, v.summary], ["unpaired", "not paired"]);
});

test("refresh support: by status field or version; missing-command errors", () => {
  assert.equal(supportsRefresh(source()), false);
  assert.equal(supportsRefresh(source({ version: "0.4.0" })), true);
  assert.equal(supportsRefresh(source({ refresh: { on_sync: true } })), true);
  assert.equal(supportsRefresh(null), false);
  assert.equal(versionAtLeast("0.10.0", "0.4.0"), true);
  assert.equal(versionAtLeast("v0.3.9", "0.4.0"), false);
  assert.equal(versionAtLeast("0.4.0-rc.1", "0.4.0"), true);
  assert.equal(isMissingCommand("error: unrecognized subcommand 'refresh'\n\nUsage: agentferry <COMMAND>"), true);
  assert.equal(isMissingCommand("agentferry: refresh on studio failed: timed out"), false);
});

test("agentHarness", () => {
  assert.equal(agentHarness({ app: "claude-code" }), "claude");
  assert.equal(agentHarness({ app: null, program: { key: "claude" } }), "claude");
  assert.equal(agentHarness({ app: "codex" }), "codex");
  assert.equal(agentHarness({ app: "pi", program: { key: "pi" } }), null);
  assert.equal(agentHarness(null), null);
});

test("worse", () => {
  assert.equal(worse("ok", "warn"), "warn");
  assert.equal(worse("error", "warn"), "error");
  assert.equal(worse("muted", "ok"), "ok");
});

test("lines for update, refresh and sign-in", () => {
  const u = { current: "0.3.0", latest: "0.4.0", last_check: NOW - 600_000, last_error: null, auto_update: true };
  assert.equal(updateLine(u, NOW), "0.4.0 available · auto-update on · checked 10m ago");
  assert.equal(updateLine({ ...u, latest: "0.3.0", auto_update: false, last_check: null }, NOW), "up to date · auto-update off");
  assert.equal(updateLine(null, NOW), "updates: off");

  const r = { on_sync: true, running: false, last: { at: NOW - 1200_000, trigger: "follower box connected", ok: true, message: "refreshed" } };
  assert.equal(refreshLine(r, NOW), "refresh on sync: on · last 20m ago (follower box connected): ok");
  assert.equal(refreshLine(null, NOW), null);

  const l = { harness: "claude", peer: "studio", state: "opened", site: "claude.ai", wants_code: true };
  assert.equal(loginLine(l), "Claude Code sign-in (studio): page open on claude.ai: paste the code it shows");
  assert.equal(loginActive(l), true);
  assert.equal(loginActive({ ...l, state: "done" }), false);
  assert.equal(loginActive(null), false);
});
