import { test } from "node:test";
import assert from "node:assert/strict";
import { hostKey, mapMachines, parseTicket, peersOf } from "../mods/agentferry/core/machines.js";
import { looksLikeAuthError, stripAnsi, isSignInUrl, harnessOfUrl, stoppedNow } from "../mods/agentferry/core/signin.js";

const SRC = "a".repeat(64);
const BOX = "b".repeat(64);
const OLD = "c".repeat(64);

const local = {
  node_id: SRC, label: "Luigis-MBP.localdomain", sources: ["claude"], host: null,
  followers: [
    { id: BOX, label: "bake", connected: true, remote_auth: false },
    { id: OLD, label: "old-laptop", connected: false, remote_auth: false },
  ],
};

test("hostKey", () => {
  assert.equal(hostKey("Luigis-MBP.localdomain"), "luigis-mbp");
  assert.equal(hostKey("luigi@bake:2222"), "bake");
  assert.equal(hostKey(""), "");
  assert.equal(hostKey(null), "");
});

test("peersOf: followers and the source", () => {
  const f = { ...local, followers: [], host: { id: OLD, label: "studio", connected: true } };
  assert.deepEqual(peersOf(f).map((p) => [p.label, p.relation]), [["studio", "source"]]);
  assert.equal(peersOf(local).length, 2);
  assert.deepEqual(peersOf(null), []);
});

test("map: by node id, even when names differ (the owner's macbook: hc host bake, agentferry label macbook-compute)", () => {
  const machines = [{ name: "macbook", host: "bake", target: "macbook" }];
  const remote = { macbook: { node_id: BOX, label: "macbook-compute" } };
  const { rows, others } = mapMachines(local, machines, remote);
  assert.equal(rows[0].peer.id, BOX);
  assert.equal(rows[0].relation, "follower");
  assert.equal(rows[0].matchedBy, "node id");
  assert.deepEqual(others.map((p) => p.label), ["old-laptop"]);
});

test("map: by name when the machine can't be asked", () => {
  const machines = [{ name: "macbook", host: "bake", target: "macbook" }];
  const { rows } = mapMachines(local, machines, { macbook: null });
  assert.equal(rows[0].peer.id, BOX);
  assert.equal(rows[0].matchedBy, "name");
});

test("map: a node id that is no peer of this computer is not paired, never matched by name", () => {
  const machines = [{ name: "bake", host: "bake" }];
  const { rows, others } = mapMachines(local, machines, { bake: { node_id: "d".repeat(64), label: "bake", host: null } });
  assert.equal(rows[0].peer, null);
  assert.equal(rows[0].relation, null);
  assert.equal(others.length, 2);
});

test("map: a machine that says it follows this computer counts, before this computer lists it", () => {
  const machines = [{ name: "new" }];
  const remote = { new: { node_id: "e".repeat(64), label: "new", host: { id: SRC, connected: true } } };
  const { rows } = mapMachines(local, machines, remote);
  assert.equal(rows[0].relation, "follower");
  assert.equal(rows[0].peer.unlisted, true);
});

test("map: this computer follows a machine", () => {
  const me = { node_id: BOX, sources: [], followers: [], host: { id: SRC, label: "studio", connected: false } };
  const { rows } = mapMachines(me, [{ name: "studio", host: "studio.local" }], { studio: { node_id: SRC } });
  assert.equal(rows[0].relation, "source");
  assert.equal(rows[0].peer.connected, false);
});

test("map: temporary machines are left out; one peer matches one machine", () => {
  const machines = [{ name: "bake", host: "bake" }, { name: "bake2", host: "bake" }, { name: "tmp", temporary: true }];
  const { rows } = mapMachines(local, machines, {});
  assert.equal(rows.length, 2);
  assert.equal(rows[0].peer.id, BOX);
  assert.equal(rows[1].peer, null);
});

test("map: no local status", () => {
  const { rows, others } = mapMachines(null, [{ name: "x" }], {});
  assert.equal(rows[0].peer, null);
  assert.deepEqual(others, []);
});

test("parseTicket", () => {
  assert.equal(parseTicket("agentferry follow af1abc234xyz\n"), "af1abc234xyz");
  assert.equal(parseTicket("On the other machine…\nagentferry follow af1q2w3e"), "af1q2w3e");
  assert.equal(parseTicket("agentferry follow AF1NOPE; rm -rf /"), null);
  assert.equal(parseTicket(""), null);
});

test("auth errors, through escape codes", () => {
  assert.equal(looksLikeAuthError("API Error: 401 {\"type\":\"error\",\"error\":{\"type\":\"authentication_error\"}}"), true);
  assert.equal(looksLikeAuthError("\u001b[31mOAuth token has expired.\u001b[0m Please run /login"), true);
  assert.equal(looksLikeAuthError("Your access token could not be refreshed because your refresh token was already used."), true);
  assert.equal(looksLikeAuthError("All tests passed. 401 tests in total."), false);
  assert.equal(stripAnsi("\u001b]8;;https://x\u0007link\u001b]8;;\u0007 \u001b[1mbold\u001b[0m"), "link bold");
});

test("sign-in links", () => {
  assert.equal(isSignInUrl("https://claude.ai/oauth/authorize?code=true&client_id=x"), true);
  assert.equal(isSignInUrl("https://auth.openai.com/oauth/authorize?x=1"), true);
  assert.equal(isSignInUrl("https://platform.claude.com/oauth/code/callback"), true);
  assert.equal(isSignInUrl("http://claude.ai/oauth/authorize"), false);
  assert.equal(isSignInUrl("https://claude.ai.evil.example/oauth/"), false);
  assert.equal(isSignInUrl("https://claude.ai/new"), false);
  assert.equal(harnessOfUrl("https://auth.openai.com/oauth/authorize"), "codex");
  assert.equal(harnessOfUrl("https://claude.ai/oauth/authorize"), "claude");
});

test("stoppedNow: when to look at an agent's screen", () => {
  assert.equal(stoppedNow("working", "blocked"), true);
  assert.equal(stoppedNow(undefined, "blocked"), true);
  assert.equal(stoppedNow("working", "idle"), true);
  assert.equal(stoppedNow("working", "done"), true);
  assert.equal(stoppedNow("idle", "idle"), false);
  assert.equal(stoppedNow("done", "idle"), false);
  assert.equal(stoppedNow("idle", "working"), false);
});
