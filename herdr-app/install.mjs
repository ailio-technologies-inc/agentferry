#!/usr/bin/env node
// Installs the agentferry mod into the Herdr app ($HERDR_APP_HOME, else ~/.config/herdr-app).
//
//   node install.mjs                 copy mods/agentferry there, then `herdr-app check` it
//   node install.mjs --layout        also put it in the shown layout: a status bar item, a "Logins" sidebar section
//                                    and the sign-in link handler. A Herdr layout (main, terminals, win98) is first
//                                    cloned as <name>-agentferry (Herdr's own layouts are read-only) and switched to;
//                                    your own layout is edited in place, after a backup (<name>.json.before-agentferry)
//   node install.mjs --layout=<name> the same, for that layout
//   node install.mjs --watch         keep copying it on every save (development: Herdr reloads it in place; a symlinked
//                                    mod loads but does not reload, so the installer copies)
//   node install.mjs --uninstall     take the blocks out of every layout and remove the mod
// Needs the window running only for --layout on a Herdr layout (the clone is an app command).

import { cpSync, existsSync, lstatSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync, copyFileSync, watch } from "node:fs";
import { execFileSync } from "node:child_process";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const NAME = "agentferry";
const MARKER = ".agentferry-managed";
export const STATUS_BLOCK = { id: "agentferry-status", type: "block", size: { px: 330 }, content: { mod: NAME, props: { part: "status" } } };
export const SIDEBAR_BLOCK = { id: "agentferry-logins", type: "block", size: { weight: 0.55 }, min: 70, content: { mod: NAME, props: { part: "sidebar" } } };

function find(node, pred, parent = null) {
  if (!node || typeof node !== "object") return null;
  if (pred(node)) return { node, parent };
  for (const c of node.children ?? []) {
    const f = find(c, pred, node);
    if (f) return f;
  }
  return null;
}
const hasOurs = (layout, id) => Boolean(find(layout, (n) => n.id === id));

/**
 * Adds the status item, the sidebar section and the link handler to a layout tree (a copy; the input is untouched).
 * Status: the block with id "status" (Herdr's status bar) becomes a row of itself and our item; without one, nothing.
 * Sidebar: our section goes after the block with id "agents" (else at the end of the column with id "sidebar").
 * Returns { layout, added: [...], missing: [...] }.
 */
export function integrate(input) {
  const layout = structuredClone(input);
  const added = [];
  const missing = [];
  if (!hasOurs(layout, STATUS_BLOCK.id)) {
    const f = find(layout, (n) => n.id === "status");
    if (f && f.parent) {
      const status = f.node;
      const row = { id: "agentferry-status-row", type: "row", size: status.size ?? { px: 28 }, resizable: false, children: [{ ...status, size: { weight: 1 } }, structuredClone(STATUS_BLOCK)] };
      if (status.background) row.background = status.background;
      f.parent.children[f.parent.children.indexOf(status)] = row;
      added.push("status bar item");
    } else missing.push("status bar (no block with id \"status\")");
  }
  if (!hasOurs(layout, SIDEBAR_BLOCK.id)) {
    const agents = find(layout, (n) => n.id === "agents");
    const sidebar = find(layout, (n) => n.id === "sidebar" && Array.isArray(n.children));
    if (agents?.parent) {
      agents.parent.children.splice(agents.parent.children.indexOf(agents.node) + 1, 0, structuredClone(SIDEBAR_BLOCK));
      added.push("sidebar section");
    } else if (sidebar) {
      sidebar.node.children.push(structuredClone(SIDEBAR_BLOCK));
      added.push("sidebar section");
    } else missing.push("sidebar (no block with id \"agents\" or column with id \"sidebar\")");
  }
  const handlers = Array.isArray(layout.link_handlers) ? layout.link_handlers : [];
  if (!handlers.includes(NAME)) {
    layout.link_handlers = [...handlers, NAME];
    added.push("sign-in link handler");
  }
  return { layout, added, missing };
}

/** Undoes integrate(): our blocks out, Herdr's status block back in its place, our link handler gone. */
export function disintegrate(input) {
  const layout = structuredClone(input);
  let changed = false;
  const row = find(layout, (n) => n.id === "agentferry-status-row");
  if (row?.parent) {
    const status = row.node.children.find((c) => c.id !== STATUS_BLOCK.id);
    const i = row.parent.children.indexOf(row.node);
    if (status) row.parent.children[i] = { ...status, size: row.node.size };
    else row.parent.children.splice(i, 1);
    changed = true;
  }
  for (const id of [STATUS_BLOCK.id, SIDEBAR_BLOCK.id]) {
    for (let f = find(layout, (n) => n.id === id); f?.parent; f = find(layout, (n) => n.id === id)) {
      f.parent.children.splice(f.parent.children.indexOf(f.node), 1);
      changed = true;
    }
  }
  if (Array.isArray(layout.link_handlers) && layout.link_handlers.includes(NAME)) {
    layout.link_handlers = layout.link_handlers.filter((h) => h !== NAME);
    if (!layout.link_handlers.length) delete layout.link_handlers;
    changed = true;
  }
  return { layout, changed };
}

function main() {
  const here = dirname(fileURLToPath(import.meta.url));
  const app = process.env.HERDR_APP_HOME || join(homedir(), ".config", "herdr-app");
  const args = process.argv.slice(2);
  const has = (f) => args.some((a) => a === f || a.startsWith(`${f}=`));
  const value = (f) => args.find((a) => a.startsWith(`${f}=`))?.split("=")[1];
  const herdr = (...a) => execFileSync("herdr-app", a, { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"], env: process.env });
  const target = join(app, "mods", NAME);
  const src = join(here, "mods", NAME);
  const layoutsDir = join(app, "layouts");
  const readJson = (f, d) => { try { return JSON.parse(readFileSync(f, "utf8")); } catch { return d; } };
  const shipped = () => Object.keys(readJson(join(app, "installed.json"), {})).filter((k) => k.startsWith("layout:")).map((k) => k.slice(7));

  if (has("--uninstall")) {
    for (const f of existsSync(layoutsDir) ? readdirSync(layoutsDir).filter((f) => f.endsWith(".json")) : []) {
      const file = join(layoutsDir, f);
      const { layout, changed } = disintegrate(readJson(file, {}));
      if (changed) { writeFileSync(file, JSON.stringify(layout, null, 2) + "\n"); console.log(`  took agentferry out of layouts/${f}`); }
    }
    const isLink = existsSync(target) && lstatSync(target).isSymbolicLink();
    if (isLink || existsSync(join(target, MARKER))) { rmSync(target, { recursive: true, force: true }); console.log(`  removed ${target}`); }
    else if (existsSync(target)) console.log(`  ${target} isn't one this installer wrote; left it`);
    console.log("Removed. Layouts cloned as <name>-agentferry stay: delete them by hand (ctrl-shift-l switches layouts).");
    return 0;
  }

  // The mod.
  mkdirSync(join(app, "mods"), { recursive: true });
  const exists = existsSync(target) || (() => { try { return lstatSync(target).isSymbolicLink(); } catch { return false; } })();
  if (exists) {
    const ours = lstatSync(target).isSymbolicLink() || existsSync(join(target, MARKER));
    if (!ours) { console.error(`${target} exists and isn't from this installer; not touching it.`); return 1; }
    rmSync(target, { recursive: true, force: true });
  }
  const copy = () => {
    rmSync(target, { recursive: true, force: true });
    cpSync(src, target, { recursive: true });
    writeFileSync(join(target, MARKER), "Installed by agentferry's herdr-app/install.mjs; replaced on every install.\n");
  };
  copy();
  console.log(`  copied the mod to ${target}`);
  try {
    herdr("check", target);
    console.log("  herdr-app check: ok");
  } catch (e) {
    console.error(`  herdr-app check FAILED:\n${String(e.stderr || e.stdout || e.message).trim()}`);
    return 1;
  }

  // The layout.
  if (has("--layout")) {
    let name = value("--layout") || readJson(join(app, "shared.json"), {}).layout || "main";
    if (shipped().includes(name)) {
      const clone = `${name}-${NAME}`;
      if (!existsSync(join(layoutsDir, `${clone}.json`))) {
        try {
          herdr("do", "layout.clone", JSON.stringify({ name, as: clone }));
        } catch (e) {
          console.error(`  could not clone the Herdr layout "${name}" (is the window open?): ${String(e.stderr || e.message).trim()}`);
          return 1;
        }
        console.log(`  cloned Herdr's "${name}" layout as "${clone}" (Herdr's own layouts are read-only)`);
      }
      name = clone;
    }
    const file = join(layoutsDir, `${name}.json`);
    if (!existsSync(file)) { console.error(`  no layout ${file}`); return 1; }
    const before = readJson(file, null);
    if (!before) { console.error(`  ${file} is not valid JSON; left it`); return 1; }
    const { layout, added, missing } = integrate(before);
    if (added.length) {
      if (!existsSync(`${file}.before-${NAME}`)) copyFileSync(file, `${file}.before-${NAME}`);
      writeFileSync(file, JSON.stringify(layout, null, 2) + "\n");
      console.log(`  layouts/${name}.json: added the ${added.join(", ")}`);
    } else console.log(`  layouts/${name}.json already has agentferry`);
    for (const m of missing) console.log(`  not added: ${m}; place a block with {"mod": "${NAME}", "props": {"part": "status" | "sidebar"}} by hand`);
    try { herdr("do", "layout.switch", JSON.stringify({ name })); } catch { /* the window isn't open: it shows next time */ }
    if (existsSync(join(layoutsDir, `${name}.error`))) console.log(`  layouts/${name}.error: ${readFileSync(join(layoutsDir, `${name}.error`), "utf8").trim()}`);
  }
  console.log("Done. Open it from the command palette: agentferry: status.");
  if (has("--watch")) {
    console.log(`Watching ${src}: every save is copied and checked (Ctrl-C stops).`);
    let pending = null;
    watch(src, { recursive: true }, () => {
      clearTimeout(pending);
      pending = setTimeout(() => {
        copy();
        try { herdr("check", target); console.log(`  ${new Date().toLocaleTimeString()} copied, check ok`); }
        catch (e) { console.log(`  ${new Date().toLocaleTimeString()} copied, check FAILED:\n${String(e.stderr || e.stdout || e.message).trim()}`); }
      }, 200);
    });
    return null;
  }
  return 0;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const code = main();
  if (code !== null) process.exit(code);
}
