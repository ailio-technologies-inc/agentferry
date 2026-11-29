// The actions (pair, refresh, remote sign-in, code) end to end against the fake agentferry: store.js runs under Node
// with test/herdr-mock.js as its "herdr" module, so every command really runs, on the right "machine".
import { test, before } from "node:test";
import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { copyFileSync, mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const mockUrl = new URL("./herdr-mock.js", import.meta.url).href;
registerHooks({ resolve: (spec, ctx, next) => (spec === "herdr" ? { url: mockUrl, shortCircuit: true } : next(spec, ctx)) });
const { world } = await import(mockUrl);
const store = await import("../mods/agentferry/store.js");

const fakeBin = fileURLToPath(new URL("../dev/fake-bin", import.meta.url));
const states = join(fakeBin, "states");

function machineDir(state) {
  const d = mkdtempSync(join(tmpdir(), "af-test-"));
  copyFileSync(join(states, `${state}.json`), join(d, "state.json"));
  return d;
}
const calls = (dir) => { try { return readFileSync(join(dir, "calls.log"), "utf8").trim().split("\n"); } catch { return []; } };

// A cx whose tasks we can wait for.
const tasks = [];
const cx = {
  spawn(fn) { tasks.push(Promise.resolve().then(() => fn(cx))); },
  sleep: () => Promise.resolve(),
  timer: { every() {}, after() {} },
  notify() {},
};
async function settle() {
  while (tasks.length) await tasks.shift();
}

function setup(local, box) {
  world.path = `${fakeBin}:/usr/bin:/bin`;
  world.dirs = { "": machineDir(local), fakebox: machineDir(box) };
  world.machines = [{ name: "fakebox", host: "fakebox-host", state: "connected", temporary: false }];
  world.shared = {};
  world.notes = [];
}

before(() => setup("source", "unpaired"));

test("status of every machine, through each machine's own agentferry", async () => {
  setup("source", "follower");
  store.recheck(cx);
  await settle();
  assert.equal(store.localStatus().label, "studio");
  assert.equal(store.entry("fakebox").status.label, "fakebox-host");
  assert.ok(world.shared["agentferry.rev"], "a change redraws every copy");
  assert.equal(JSON.stringify(world.shared).includes("you@example.com"), false, "account labels stay out of shared state");
});

test("a machine whose daemon is down shows as down", async () => {
  setup("source", "follower");
  copyFileSync(join(states, "follower.json"), join(world.dirs.fakebox, "down"));
  store.recheck(cx, ["fakebox"]);
  await settle();
  assert.equal(store.entry("fakebox").error.kind, "down");
  assert.equal(store.entry("fakebox").status, null);
});

test("pair: a ticket here, follow on the machine", async () => {
  setup("source", "unpaired");
  store.pair(cx, "fakebox");
  await settle();
  assert.deepEqual(calls(world.dirs[""]).slice(0, 1), ["pair"]);
  const follow = calls(world.dirs.fakebox).find((c) => c.startsWith("follow "));
  assert.match(follow, /^follow af1faketicket\d+$/);
  assert.equal(store.lastAction().state, "ok");
  assert.equal(store.lastAction().message, "fakebox now follows this machine.");
});

test("refresh: refused up front on 0.3, run on 0.4", async () => {
  setup("source", "follower");
  store.recheck(cx, [null]);
  await settle();
  store.refresh(cx);
  await settle();
  assert.equal(store.lastAction().state, "error");
  assert.match(store.lastAction().message, /has no refresh/);
  assert.equal(calls(world.dirs[""]).includes("refresh --json"), false);

  setup("source-v04", "follower");
  store.recheck(cx, [null]);
  await settle();
  store.refresh(cx);
  await settle();
  assert.equal(calls(world.dirs[""]).includes("refresh --json"), true);
  assert.equal(store.lastAction().state, "ok");
});

test("refresh on a binary without the command says so", async () => {
  setup("source-v04", "follower");
  store.recheck(cx, [null]);
  await settle();
  copyFileSync(join(states, "source.json"), join(world.dirs[""], "state.json")); // the binary is 0.3 after all
  store.refresh(cx);
  await settle();
  assert.equal(store.lastAction().state, "error");
  assert.match(store.lastAction().message, /0\.4\.0/);
});

test("remote sign-in runs agentferry login on the machine; the code goes to login-code here", async () => {
  setup("source-serving-login", "follower-stale");
  store.login(cx, "fakebox", "claude");
  await settle();
  assert.ok(calls(world.dirs.fakebox).includes("login claude --no-wait"));
  assert.equal(store.lastAction().state, "ok");
  store.sendCode(cx, "  abc-123  ");
  await settle();
  assert.ok(calls(world.dirs[""]).includes("login-code abc-123"));
  store.allowRemoteAuth(cx, { id: "b".repeat(64), label: "fakebox" }, "fakebox");
  await settle();
  assert.ok(calls(world.dirs[""]).includes(`remote-auth allow ${"b".repeat(64)}`));
});

test("agentferry missing on a machine", async () => {
  setup("source", "follower");
  world.path = "/usr/bin:/bin"; // no agentferry anywhere
  store.recheck(cx, ["fakebox"]);
  await settle();
  assert.equal(store.entry("fakebox").error.kind, "missing");
});

test("commands: open the panel on the right view, once even when several copies hear them", () => {
  setup("source", "follower");
  assert.equal(store.command("pair", cx), "open");
  assert.equal(world.shared["agentferry.focus"].view, "pair");
  assert.equal(store.command("pair", cx), null, "the second copy's delivery is dropped");
  store.panel.open = true;
  assert.equal(store.command("login", cx), null, "an open panel just changes view");
  assert.equal(world.shared["agentferry.focus"].view, "login");
  store.panel.open = false;
});

test("link handler: a sign-in link in a follower's terminal opens on its source; elsewhere Herdr opens it", async () => {
  const { handleLink } = await import("../mods/agentferry/link.js");
  setup("source", "follower");
  const url = "https://claude.ai/oauth/authorize?code=true&client_id=x&state=s";
  assert.equal(await handleLink({ link: { kind: "url", url, raw: url }, source: { machine: "fakebox", terminal: "fakebox/t1" } }), "handled");
  assert.ok(calls(world.dirs.fakebox).includes(`login --url ${url} --no-wait`));
  assert.equal(world.notes.at(-1).title, "Sign-in page sent to studio");
  // This computer is the source: the page opens here, as usual.
  assert.equal(await handleLink({ link: { kind: "url", url, raw: url }, source: { machine: null, terminal: "t1" } }), "pass");
  assert.equal(calls(world.dirs[""]).some((c) => c.startsWith("login")), false);
  // Not a sign-in page.
  assert.equal(await handleLink({ link: { kind: "url", url: "https://example.com/", raw: "" }, source: { machine: "fakebox" } }), "pass");
  // No agentferry there.
  world.path = "/usr/bin:/bin";
  assert.equal(await handleLink({ link: { kind: "url", url, raw: url }, source: { machine: "fakebox" } }), "pass");
});
