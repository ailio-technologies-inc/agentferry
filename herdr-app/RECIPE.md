# agentferry

Your coding agents' logins across machines, in the Herdr app: a status bar item with this computer's role and the
time left on its login, a "Logins" sidebar section with an auth badge per machine and per Claude Code or Codex agent,
and a panel to pair a machine, refresh now and sign a machine in through the main machine's browser. It needs
[agentferry](https://github.com/ailio-technologies-inc/agentferry) on each machine.

![agentferry](preview.png)

## What you see

- **Status bar item**: a 330 px block at the right end of the status row, with the same bar look as `workspace-status`
  (`chrome` fill, 1 px top `border`, 11.8 px `muted` text, 12 px side padding, right-aligned). It shows `ferry.svg`
  (14 px; `dim`, or `ansi3` amber / `blocked` red when something needs a look) and one line: `claude 4h 9m · 1/2
  following` on a source, `claude 4h 9m · from studio` on a follower, `· <machine> needs a look` for each paired machine
  whose login is stale or offline, `agentferry not running`, `agentferry: not paired`. The tooltip lists every machine.
- **Logins section**: a block under Agents in the sidebar, matching the `agents` mod (`chrome` fill, 1 px top border,
  header `Logins` at 11.5 px `dim` with `ferry.svg` at the right). A 38 px row per machine has `monitor.svg` or
  `server.svg` (14 px, `dim`), the name (13 px, `foreground`), its relation below (11 px, `dim`: `source`,
  `follows this machine`, `not paired with this machine`, `agentferry not running`, ...), and a pill per harness at the
  right: 18 px tall, radius 5, 10.5 px semibold, the level color on the level color at alpha `26`. `ansi2` green shows
  the time left (`4h 9m`), `ansi3` amber `offline`, `blocked` red `stale`. Under each machine is a 26 px row per
  Claude Code or Codex agent there (31 px indent, 12 px text, `selected` fill when focused), with the pill of its
  machine's login for its harness. Narrower than 160 px: one 8 px dot per machine.
- **Panel**: a dialog 720 px wide and 82% of the window tall, `popover` fill. The header has `ferry.svg` (18 px) and
  `agentferry` (15 px semibold), with `Esc` at the right. Below it, in a scrolling body with 10 px gaps:
  1. a banner (`accent` at alpha `1f`, radius 8) when opened for a purpose ("Pair a machine: pick one below", "Sign in on
     fakebox (Claude Code)…"), with **Sign in here** for an agent on this computer;
  2. the **This computer** card (`surface`, 1 px `border`, radius 9, 12 px padding): label and agentferry version,
     `Role: …`, a row per harness (7 px dot, 92 px name, `account · time left`, a warning pill), update, keepalive,
     refresh-on-sync and sign-in lines in `dim`;
  3. a code card with an input and **Send** when a follower's sign-in page shows a code;
  4. **Refresh now** (primary; disabled before agentferry 0.4.0), **Check again**, and `Sign-in alerts: on|off` at the
     right;
  5. the last action's result (a dot and a line, `blocked` red on error), with **Copy command** or
     **Sign in there anyway** when they apply;
  6. `Machines`: a card per Herdr machine (accent border when it is the one the banner is about) showing its name, host,
     agentferry version, relation (`follows this machine · connected`), harness rows with a **Sign in** button,
     **Pair with this machine**, **Allow sign-in from it**, or the install command with **Copy**;
  7. "Paired, not in Herdr": peers no Herdr machine matches.
- **Toast** when an agent stops on a sign-in error: `Claude Code on fakebox needs to sign in`, body `Click to sign in
  with the browser on your main machine (agentferry).`, level `warning`, 20 s. A click opens the panel.

## How it behaves

- Data: `agentferry status --json` on every machine through herdr-core (`exec(…, {on: machine})`), then a long poll
  `agentferry status --json --wait 50` per machine, which returns at once on a change. After an error it waits 60 s
  before asking again. Machines that aren't connected aren't asked. `hc machine ls --json` is read again every 5
  minutes, or when `machines()` names a new machine. One copy holds a lease, renewed every 10 s and taken over after
  30 s; the others only draw. Data lives in module scope, and `setShared("agentferry.rev", Date.now())` redraws every
  copy. A 60 s timer redraws the countdown while the window is visible.
- Badges mirror `agentferry status --badge`. A source that isn't fresh is `stale · sign in again`. A follower is
  `stale` (not fresh), `stale · source offline`, or `offline` (fresh, but its source isn't connected). Time left is
  `time_left_secs − (now − fetched)`, shown as `2d 4h`, `3h 58m`, `12m`, `40s` or `expired`, and `expired` counts as
  stale.
- Mapping: a Herdr machine is the peer whose id is its own status's `node_id`. Without one, it is the peer whose label
  matches its host, name or ssh target (lowercased, first DNS label).
- Agents: every 3 s the lease holder compares `agents()` statuses. When a Claude Code or Codex agent turns `blocked`,
  or turns `idle`/`done` after `working`, it runs `hc read <address> --lines 60` and looks for agentferry's sign-in error
  phrases. On a match it sets `shared("agentferry.focus") = {view: "login", machine, harness}` and notifies with
  action `mod.open {name: "agentferry"}`, at most once every 10 minutes per terminal.
- Palette: `mod.open`, `tab.new {mod, props: {part: "page"}}`, and the mod commands `agentferry.pair`,
  `agentferry.refresh`, `agentferry.login`. Every shown copy receives a command, and only the first within 800 ms acts.
- Link handler (`link.js`): a URL matching the Claude/OpenAI OAuth pattern from a terminal whose machine has
  `status.host` (a follower) goes to `agentferry login --url <url> --no-wait` on that machine and returns `handled`;
  anything else returns `pass`.

## Built from

- `mods/agentferry/`: `mod.json` (`place: none`, dialog overlay, 5 palette entries, 1 URL link rule), `main.js` (one
  `View`, its `part` prop picks `status`, `sidebar`, `panel` (an overlay) or `page`), `store.js` (lease, long polls,
  agent watch, actions), `link.js`, `ui.js`, `core/status.js`, `core/machines.js` and `core/signin.js` (pure, tested
  with `node --test`), and 4 icons (24×24, stroke `currentColor`, width 2).
- Layout: `install.mjs --layout` clones Herdr's layout (`layout.clone`). It wraps the `status` block in a row
  `agentferry-status-row` with `{id: "agentferry-status", size: {px: 330}, content: {mod: "agentferry", props: {part:
  "status"}}}`, inserts `{id: "agentferry-logins", size: {weight: 0.55}, min: 70, content: {mod: "agentferry", props:
  {part: "sidebar"}}}` after `agents`, and adds `"agentferry"` to the root `link_handlers`.
- herdr calls: `exec`, `hc`, `agents`, `spaces`, `machines`, `layout`, `shared`, `setShared`, `notify`, `run`
  (`mod.open`, `pane.focus`, `tab.new`, `app.settings`), `nextCommand`, `checking`, `window`.

## Watch out

- Herdr's own layouts are read-only: the blocks and the link handler need a personal layout.
- A symlinked mod folder loads but doesn't hot-reload: copy it.
- `mod.open` toggles, so clicking the toast while the panel is open closes the panel.
- `agentferry login` refuses on a machine that follows that harness (a sign-in there would be overwritten by the source):
  the panel offers `--force`.
- Remote sign-in must be allowed on the source (`AGENTFERRY_REMOTE_AUTH=1` or `agentferry remote-auth allow`): the card
  offers **Allow sign-in from it**.
- `<mod>.<command>` reaches shown copies only: palette entries other than **status** need the status item or the Logins
  section in the layout.

## Done when

- `herdr-app check mods/agentferry` passes; `node --test test/*.test.js` passes.
- In a sandbox (`dev/sandbox.sh up && dev/sandbox.sh remote && dev/sandbox.sh install --layout`), the status bar reads
  `claude 4h 9m · 1/2 following`, Logins shows This computer and fakebox with green pills, and the panel lists fakebox
  as `follows this machine · connected` (matched by node id) and old-laptop under "Paired, not in Herdr".
- `dev/sandbox.sh rstate follower-stale` turns fakebox's pill red (`stale`) within a few seconds, and the status bar
  adds `fakebox needs a look`.
- `dev/sandbox.sh do space.new '{"machine":"fakebox","argv":["sh","<repo>/herdr-app/dev/fake-agent.sh"]}'` shows a
  toast `Claude Code on fakebox needs to sign in`, and the panel opens on fakebox's card.
