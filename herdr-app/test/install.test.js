import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { integrate, disintegrate } from "../install.mjs";
import { SIGN_IN_PATTERN } from "../mods/agentferry/core/signin.js";

// The shape of Herdr's main layout (0.1.18): sidebar > sidebar-lists > [spaces, agents]; work > [..., status].
const main = () => ({
  id: "root", type: "row", children: [
    { id: "sidebar", type: "column", children: [
      { id: "brand", type: "block", content: { mod: "workspace-chrome" } },
      { id: "sidebar-lists", type: "column", children: [
        { id: "spaces", type: "block", content: { mod: "spaces" } },
        { id: "agents", type: "block", content: { mod: "agents" } },
      ] },
    ] },
    { id: "work", type: "column", children: [
      { id: "tabs", type: "block", size: { px: 42 }, content: { mod: "tabs" } },
      { id: "status", type: "block", size: { px: 28 }, content: { mod: "workspace-status" } },
    ] },
  ],
});

const ids = (n) => [n.id, ...(n.children ?? []).flatMap(ids)];

test("integrate adds the status item beside Herdr's status bar, the section under agents, the link handler", () => {
  const input = main();
  const { layout, added, missing } = integrate(input);
  assert.deepEqual(added, ["status bar item", "sidebar section", "sign-in link handler"]);
  assert.deepEqual(missing, []);
  assert.deepEqual(ids(input), ids(main()), "the input is untouched");
  const work = layout.children[1];
  const row = work.children[1];
  assert.equal(row.id, "agentferry-status-row");
  assert.deepEqual(row.size, { px: 28 });
  assert.deepEqual(row.children.map((c) => c.id), ["status", "agentferry-status"]);
  assert.deepEqual(row.children[1].content, { mod: "agentferry", props: { part: "status" } });
  const lists = layout.children[0].children[1];
  assert.deepEqual(lists.children.map((c) => c.id), ["spaces", "agents", "agentferry-logins"]);
  assert.deepEqual(layout.link_handlers, ["agentferry"]);
});

test("integrate twice changes nothing; disintegrate gives the layout back", () => {
  const once = integrate(main()).layout;
  const twice = integrate(once);
  assert.deepEqual(twice.added, []);
  assert.deepEqual(twice.layout, once);
  const back = disintegrate(once);
  assert.equal(back.changed, true);
  assert.deepEqual(back.layout, main());
  assert.equal(disintegrate(main()).changed, false);
});

test("integrate keeps other link handlers and says what it could not place", () => {
  const { layout, missing } = integrate({ id: "root", type: "row", link_handlers: ["my-browser"], children: [{ id: "x", type: "block" }] });
  assert.deepEqual(layout.link_handlers, ["my-browser", "agentferry"]);
  assert.equal(missing.length, 2);
  assert.deepEqual(disintegrate(layout).layout.link_handlers, ["my-browser"]);
});

test("mod.json's link pattern is the one the link handler checks", () => {
  const mod = JSON.parse(readFileSync(new URL("../mods/agentferry/mod.json", import.meta.url), "utf8"));
  assert.equal(mod.link_handlers[0].pattern, SIGN_IN_PATTERN);
});
