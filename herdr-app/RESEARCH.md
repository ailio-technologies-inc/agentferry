# The Herdr app's extension API (research notes)

What the Herdr **desktop app** (`herdr-app` 0.1.18, engine herdr-core `hc` 0.1.22) lets a mod do, written down before
building the agentferry mod. The app is a separate product from the herdr terminal tool (the TUI, `herdr-plugin.toml`,
which `../herdr/` targets). Nothing here is guessed: every point comes from one of these sources.

- `~/.config/herdr-app/AGENTS.md`, `herdr.d.ts` and `gpui-kit.d.ts`: written by the app on every start for its version.
  The site says these are the reference ("Read ~/.config/herdr-app/AGENTS.md", herdr.dev/guide). herdr.dev's `/docs`
  and `llms.txt` cover only the TUI. The app bundle (`/Applications/Herdr.app/Contents/Resources`) holds no API files.
- The app's own mods in `~/.config/herdr-app/mods/` (`agents`, `spaces`, `workspace-status`, `toast`, `prompt`).
- Community mods with real adoption, read in full or in part: digitaltracer/herdr-plugins (Command Center: a layout plus
  `cc-*` mods, an installer, a separate-window preview script), wapenshaw/herdr-customize (`app/`: a Customize screen
  opened from the palette), dougcunha/herdr-mods (PowerMods: status bar items, a settings dialog, recipes), and
  eliasstravik/shepherdr's 3.1 mods from its git history (3.2.0 moved to a web app): `workspace-status-chat`, `toasts`,
  `spaces-chat`, with their logic in `core/*.js` tested with bun.
- Probes against a sandbox app and core (see `dev/sandbox.sh`), never the owner's.

## Format and install location

- A mod is a folder `~/.config/herdr-app/mods/<name>/` (`$HERDR_APP_HOME` picks another home): `main.js` (a view),
  optional `link.js` (a terminal link handler), `mod.json`, more `.js` modules and `.svg` icons.
- `mod.json`: `place` (`left|right|top|bottom|none`: where the first copy docks the first time the app sees the folder;
  every community mod uses `none` and places itself in a layout), `size`, `title`, `overlay`
  (`{kind: dialog|popup|window, width, height}` for `mod.open`), `focusable`, `palette` (command palette entries:
  `{title, command, args, group, words}`), `link_handlers` (`[{kind: url|file, pattern}]`, Rust regex).
- Language: JavaScript run in QuickJS that describes native GPUI elements (gpui-kit: `div()`, `h_flex()`, `v_flex()`,
  `.on_click`, `.tooltip`, theme colors). No HTML, CSS, DOM, Node APIs, `setTimeout` or npm packages at run time; no web
  view. Timers are `cx.timer.every/after`, async work `cx.spawn`, `cx.sleep`.
- Hot reload: saving a file in `mods/<name>/` reloads every copy. Found by probing: a **symlinked** mod folder loads but
  does **not** reload, so development copies the folder (`install.mjs --watch`).
- Checking: `herdr-app check <folder>` loads the mod once without a window and validates link rules. It renders only the
  default props. Errors in a live window show in `herdr-app status` and `<name>.error` files.
- A render has a budget of about 50 ms (shepherdr's notes). Each `agents()`/`spaces()` call copies the whole list.

## UI surfaces

| Surface | Possible? | How |
| --- | --- | --- |
| Panel or page | yes | a dialog/popup/window overlay (`mod.open`, `openOverlay`), a pane (`pane.split {mod, props}`) or a tab (`tab.new {mod, props}`) |
| Sidebar section | yes, own block | a block in the layout's sidebar column showing our mod |
| Badges inside Herdr's own sidebar rows (spaces, agents) | **no** | the shipped `spaces` and `agents` mods are read-only and have no extension points; only a clone could add them, and a clone stops getting Herdr's updates |
| Status bar item | yes, own block | a block beside the shipped `workspace-status` block (a row of the two), in a personal layout |
| Toasts / notifications | yes | `notify({title, body, level, timeout, action: {name, args}})`; a click runs an app command |
| Dock icon badge | yes | `setBadge(text)` (macOS) |
| Command palette | yes | `palette` in `mod.json`: an app command with args, or `<mod>.<command>`, which only a shown copy listening on `nextCommand()` receives |
| Keys | yes | `keys.json` (`"<mod>.<command>"`) |
| Pages in the app's own Settings | **no** | Settings has fixed sections (`look`, `machines`, `alerts`, `updates`, `privacy`); the "settings pages" of community mods (herdr-customize, PowerMods) are their own dialogs |
| Per-terminal / per-agent metadata | read only | `agents()`, `terminals()`, `panes()` (status, app, program, title, space, tab); `hc label` sets core labels, but no shipped view shows custom labels, so they can't be a visible badge |
| Per-machine context | yes | `machines()` (name, layout state), `spaces()[i].machine`, `hc machine ls --json` (host, target, state) |
| Terminal link clicks | yes, personal layouts only | `link_handlers` in `mod.json` and `handleLink(click)` in `link.js`; Herdr adds the mod to a personal layout's root `link_handlers` the first time it sees the rule (probed: a clone of `main` got it at once). The click carries `source.machine`, so a link in a remote terminal is handled knowing its machine |

Herdr's own layouts (`main`, `terminals`, `win98`) are **read-only**: only clicks and look fields change. A block
(status item, sidebar section) or a link handler needs a personal layout: `layout.clone {name, as}`, then edit the copy.
That is the community convention: Command Center ships its own layout, PowerMods puts its blocks in a cloned layout's
status row.

## Talking to the engine and the machine

- The herdr module's `exec` (command, argv, `{cwd, on, timeout}`) runs a program in the person's real environment, argv
  only (no shell), for up to 10 minutes. `on: "<machine>"` runs it **on another machine through herdr-core**, as
  `hc exec --on` does. It rejects when the program can't start (`cannot start X: No such file or directory`) or the
  machine is unknown or unreachable. It takes no stdin. This makes it possible to run `agentferry follow` on the chosen
  machine, which the TUI plugin couldn't do (it used ssh).
- `hc(args)` runs `hc`: `hc read <machine>/<t> --lines 60` reads a terminal's screen. Other machines' addresses carry a
  `machine/` prefix.
- Live data re-renders mods by itself: `spaces()`, `agents()`, `terminals()`, `panes()`, `machines()`, `focused()`,
  `theme()`, shared state. Don't poll these.
- `shared(key)` / `setShared(key, value)`: state every mod sees, persisted in `shared.json`; a set redraws every mod.
  `localStorage` is per mod and props. Module scope is shared by every copy of a mod.
- `fetch`, `readTextFile`, `writeTextFile` (under the app home), `watchFolder`. Mods are trusted code.
- `hc events` streams core changes, but a mod doesn't need it: the herdr module's live lists already follow them.

## Distribution

- herdr.dev/mods lists public GitHub repos with the topic `herdr-mod` (layouts: `herdr-layout`), refreshed within the
  hour. Each listed folder is laid out like the app home (`mods/<name>/`), with a `RECIPE.md` (a brief another agent
  builds the mod from) and a `preview.png`. There is no submission form and no review.
- Installing is done by an agent ("Read ~/.config/herdr-app/AGENTS.md, then add this mod: herdr.dev/mods/<owner>/<name>",
  or a GitHub folder URL), or by an installer script (Command Center's `install.mjs`, herdr-customize's `app install`).
  There is no `herdr-app install` command and no package format.

## Isolation for testing

The app and the core both run apart from the person's: `HERDR_APP_HOME` for the app, `HC_SESSION` plus scratch XDG
paths for herdr-core (`hc --skill`: "Tests need their own HC_SESSION and scratch XDG paths"), a short `socket` in the
core's `config.toml` (macOS allows ~103-byte socket paths), `HC_LAUNCHD_DIRECT=1`, and a fake `HOME`. A second machine
can be a second sandbox core reached with `hc machine add --via 'env … sh -c' --name fakebox`. `herdr-app shot` captures
the sandbox window even while it is hidden. `dev/sandbox.sh` does all of this and checks core ids before stopping
anything.
