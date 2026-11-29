# agentferry for the Herdr app

A mod for the [Herdr desktop app](https://herdr.dev) (Homebrew cask `herdr-app`): it shows which machine signs in,
which machines follow it, and how long each login has left. From the same screen you can pair a machine, refresh now
and sign a machine in remotely. It is the app counterpart of `../herdr/`, which is for herdr in the terminal (the TUI).
The two have different extension systems; [RESEARCH.md](RESEARCH.md) sets out what the app allows.

![agentferry in the Herdr app: the Logins section, the status bar item and the panel](preview.png)

## What it shows

- **Status bar item** (right end of the status bar): the worst login on this computer, for example
  `claude 4h 9m · 1/2 following`. It adds `· <machine> needs a look` when a paired machine's login is stale or its
  source is offline. The ferry icon turns amber or red to match. Hover for every machine; click to open the panel.
- **Logins** (a sidebar section under Agents): one row per machine (this computer, then every machine Herdr knows),
  showing its role and an auth badge per harness: time left in green, `offline` in amber, `stale` in red. Under each
  machine are its Claude Code and Codex agents, each with the badge of the login it uses. Click an agent to go to it;
  click a machine to fold its agents. Narrower than 160 px, the section is a column of dots.
- **Panel** (palette **agentferry: status**, or a click on the item): this machine's role, its accounts with time
  left, its update state, keepalive and refresh on sync (0.4.0), and any sign-in in progress. Below that is a card per
  machine: how it relates to this computer (follows it, is its source, not paired, paired elsewhere), its logins, and
  its agentferry version, or why it can't say (not installed, with the install command to copy; not running; machine
  unreachable). Peers that aren't Herdr machines are listed at the end. **agentferry: status in a tab** opens the same
  view as a tab.

## What it does

- **Pair with this machine** (on an unpaired machine's card, or palette **agentferry: pair a machine**): runs
  `agentferry pair` here, then `agentferry follow <ticket>` on that machine through herdr-core (no ssh). If the follow
  fails, it says why and offers the command to copy.
- **Refresh now** (palette **agentferry: refresh now**): `agentferry refresh` (agentferry 0.4.0). With an older
  agentferry the button is disabled and says to update. If the binary has no such command anyway, it says so.
- **Sign in** (on a follower's card, per harness): `agentferry login <harness> --no-wait` on that machine. Its sign-in
  page opens in this computer's browser. When the page shows a code, the panel shows a box to paste it into
  (`agentferry login-code`). If this computer doesn't allow remote sign-in yet, the card offers **Allow sign-in from it**
  (`agentferry remote-auth allow <follower>`). If the machine follows that harness from here, agentferry refuses;
  **Sign in there anyway** adds `--force`.
- **Sign-in alerts**: when a Claude Code or Codex agent on any machine stops (blocked, or idle or done after working),
  the mod reads the end of its screen (`hc read`). If it shows a sign-in error (`authentication_error`, `Please run
  /login`, an expired OAuth token), you get a notification naming the agent's machine, at most once every 10 minutes
  per terminal. Clicking it opens the panel on that machine with **Sign in** highlighted. For an agent on this
  computer, the panel offers **Sign in here** (`claude auth login` in a new tab) on a source, or **Sign in through the
  source** on a follower.
- **Sign-in links**: Cmd-click (Ctrl-click) on a Claude or OpenAI sign-in link in a terminal. If the terminal's machine
  follows a source, the link opens in the source's browser (`agentferry login --url`) and a notification says where.
  Anywhere else Herdr opens it as usual.

Data comes from `agentferry status --json` on each machine, run through herdr-core, then kept current with the daemon's
long poll (`status --json --wait 50`), which answers as soon as a credential, a connection or a sign-in changes. There is
no polling beyond that. One copy of the mod does the fetching and watches the agents; the others draw. Time left is
counted on this computer from the daemon's `time_left_secs`, so a remote machine's clock skew doesn't matter.

### Herdr machines and agentferry peers

A Herdr machine (`hc machine ls`) is matched to an agentferry peer by **node id**: the mod runs `agentferry status
--json` on that machine and looks for that `node_id` among this computer's followers and its source. Renames and
mismatched labels don't matter. For example, Herdr's `macbook` has the host `bake`, and its own agentferry label is
`macbook-compute`. If the machine can't be asked (agentferry missing, not running, machine offline), a peer whose label
matches the machine's host, its Herdr name or its ssh target is used instead. The comparison ignores case and the
domain. Peers that match no Herdr machine are listed as "Paired, not in Herdr".

## Install

It needs agentferry 0.3.0 or newer on each machine you want to see (0.4.0 for Refresh now), Node (for the installer
only), and the Herdr app 0.1.18 or newer.

```sh
git clone https://github.com/ailio-technologies-inc/agentferry
cd agentferry/herdr-app
node install.mjs --layout
```

`install.mjs` copies `mods/agentferry` to `~/.config/herdr-app/mods/agentferry` and runs `herdr-app check` on it. With
`--layout` it also adds the status bar item, the Logins section and the link handler to the layout you are looking at.
Herdr's own layouts (`main`, `terminals`, `win98`) are read-only, so it first clones the shown one as
`<name>-agentferry` and switches to it: ctrl-shift-l switches back. Your own layouts are edited in place after a
backup (`<name>.json.before-agentferry`). Without `--layout` you get the panel, the palette entries, the alerts (while
the panel or a block is showing) and the link handler on personal layouts.

Or ask an agent running in the app:

```text
Read ~/.config/herdr-app/AGENTS.md, then add this mod: github.com/ailio-technologies-inc/agentferry/tree/main/herdr-app
```

Remove it with `node install.mjs --uninstall`. That takes the blocks out of every layout and deletes the mod, and
leaves the cloned layout for you to delete.

What it runs: `agentferry` (`status`, and on a click `pair`, `follow`, `login`, `login-code`, `remote-auth allow`,
`refresh`) here and on your Herdr machines through herdr-core; `hc machine ls`; `hc read` on a Claude Code or Codex
terminal when it stops. It makes no network requests of its own. It writes the shared keys `agentferry.rev` (a change
counter), `agentferry.settings` and `agentferry.focus`. Account names stay in memory and are never written to
`shared.json`.

## Settings

`agentferry.settings` in Herdr's shared state. The panel toggles `notify`; set the others with `herdr-app` or by hand
in `~/.config/herdr-app/shared.json`.

| Key | Default | Meaning |
| --- | --- | --- |
| `notify` | `true` | sign-in alerts (the panel's **Sign-in alerts** toggle) |
| `bin` | none | this computer's agentferry, when it isn't on PATH, in `~/.local/bin` or in `~/.cargo/bin` |
| `waitSecs` | `50` | how long each long poll waits for a change |

Keys: bind `agentferry.pair`, `agentferry.refresh`, `agentferry.login` or `agentferry.status` in `keys.json`, for
example `"global": { "cmd-alt-a": "agentferry.status" }`. These reach the status item or the Logins section, so one of
them must be in the layout. `mod.open` with `{"name": "agentferry"}` always works.

## Development

```sh
node --test test/*.test.js          # unit tests (no dependencies) and the actions against the fake agentferry
dev/sandbox.sh up                   # a Herdr window of its own: own HOME, app home and herdr-core session
dev/sandbox.sh remote               # a second machine, fakebox (another sandbox core, reached with sh)
dev/sandbox.sh install --layout     # put the mod in the sandbox's layout; add --watch to copy every save
dev/sandbox.sh state source-stale   # switch the fake agentferry (dev/fake-bin/states/*.json); rstate for fakebox
dev/sandbox.sh do space.new '{"argv":["sh","'"$PWD"'/dev/fake-agent.sh"]}'   # an agent that hits a sign-in error
dev/sandbox.sh shot out.png         # the sandbox window as a PNG (it stays hidden)
dev/sandbox.sh down                 # quit it, stop the sandbox cores (their ids are checked against yours), delete it
```

`dev/sandbox.sh up --real` uses your real agentferry. It is read-only unless you click an action. The sandbox never
touches your Herdr window, your herdr-core or your terminals. Herdr reloads a copied mod on save but not a symlinked
one, so `install.mjs --watch` copies.

## Listing it on herdr.dev

herdr.dev/mods lists public repos with the GitHub topic `herdr-mod`, and lists one per folder with a `RECIPE.md` and a
`preview.png` (this folder has both). To list it, add the topic `herdr-mod` to the agentferry repository. That is a
repository setting for its owners. It shows up within the hour.
