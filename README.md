<p align="center"><img src="docs/assets/icon.svg" width="96" height="96" alt=""></p>

<h1 align="center">agentferry</h1>

<p align="center"><strong>Every machine your coding agents run on, signed in as your main machine's account.</strong><br>
Claude Code, Codex, pi and any harness whose auth is a JSON file. Peer to peer over Iroh. macOS and Linux.</p>

<p align="center">
  <a href="#install"><strong>Install</strong></a> ·
  <a href="https://agentferry.ailio.dev">agentferry.ailio.dev</a> ·
  <a href="#claude-code-plugin">Claude Code plugin</a> ·
  <a href="#pi-plugin">pi plugin</a> ·
  <a href="#herdr-plugin">herdr plugin</a> ·
  <a href="#herdr-app-mod">Herdr app mod</a> ·
  <a href="https://github.com/ailio-technologies-inc/agentferry/releases">Releases</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-dark.svg">
    <img src="docs/assets/hero-light.svg" width="760" alt="A laptop, the source, keeps its sign-in and its refresh token. Over Iroh it sends the current access token to an agent VM, a build box and a remote dev box, which each write it to the harness's credentials file.">
  </picture>
</p>

You switch accounts on your laptop (with cswap, `/login`, `codex login`, anything). A small daemon carries that choice to
your other machines (an agent VM, a build box, a remote dev box), and their running sessions follow it on their next
request. The refresh token never leaves the laptop, and followers keep working when it is off. agentferry does not manage
accounts; whatever signs your main machine in stays in charge.

<table>
<tr>
<td width="50%" valign="top"><img src="docs/assets/term-source.svg" alt="On the laptop: agentferry service install, agentferry pair prints a one-time follow command, agentferry account add captures a claude setup-token as a standing credential."><br><sub><b>On the laptop.</b> Pair once per machine, and register a long-lived standing token per account.</sub></td>
<td width="50%" valign="top"><img src="docs/assets/term-follower.svg" alt="On the agent VM: agentferry follow with the ticket, then agentferry status shows the laptop connected and claude following you@example.com on a live token."><br><sub><b>On a follower.</b> One <code>follow</code>, then every account switch on the laptop arrives here within seconds.</sub></td>
</tr>
</table>

```
laptop (source)                                     agent VM (follower)
Keychain "Claude Code-credentials"  ── Iroh ──▶   ~/.claude/.credentials.json   ◀── running claude sessions re-read it
  refresh token stays here                         access token only, 0600, written atomically
```

## Why not copy the credentials file?

A normal login is an OAuth session whose refresh token rotates on every use. If two machines refresh one session, one of
them is logged out, and the server may revoke the whole session on refresh-token reuse. So the refresh token stays on the
source, and a follower gets one or both of these:

| | What | Lasts | Used |
| --- | --- | --- | --- |
| Live | the source's current access token (full scopes) | hours | while the source is up and the token is fresh |
| Standing | one long-lived token per account: `claude setup-token` (no refresh, no rotation), an OpenAI API key for Codex | about a year | when the live token nears expiry and the source is off |

A follower writes the live credential while it is fresh and falls back to the standing credential of the same account
when the live one nears expiry. An account with no standing credential works only while the source is up.

We checked Claude Code before building this: it runs with an access token and no refresh token in its credentials file, a
running session re-reads the file on every request, and an `expiresAt` in the past with no refresh token does not log it
out.

## Install

```sh
brew install ailio-technologies-inc/tap/agentferry
# or:
curl -fsSL https://raw.githubusercontent.com/ailio-technologies-inc/agentferry/main/install.sh | sh
# or, with a current stable Rust:
cargo install --locked --git https://github.com/ailio-technologies-inc/agentferry   # or: mise run release, then copy target/release/agentferry
```

Install the one binary on every machine. The script picks the release build for the machine (Linux x86_64 or
aarch64, static musl; macOS Apple silicon or Intel), checks its SHA-256 against the release's `SHA256SUMS` and, if
`minisign` is installed, `SHA256SUMS`'s signature (without minisign it says so and checks the SHA-256 only), and installs
`~/.local/bin/agentferry`. `AGENTFERRY_VERSION=0.3.0` pins a version, `AGENTFERRY_INSTALL_DIR` changes the directory. You
can also download an archive from the [releases](https://github.com/ailio-technologies-inc/agentferry/releases).

Script- and cargo-installed copies update themselves. Homebrew installations use `brew upgrade agentferry`; the
Homebrew service sets `AGENTFERRY_AUTO_UPDATE=0`. The daemon checks GitHub releases at start and every 6 hours, verifies the release's
minisign signature against the public key built into agentferry and the archive's SHA-256, installs only a newer version
(keeping the previous binary as `agentferry.old`), and restarts through its service. `agentferry update` does the same by
hand, `agentferry update --check` only looks, and `AGENTFERRY_AUTO_UPDATE=0` turns the daemon's check off. See
[docs/releases.md](docs/releases.md) for the details and for how releases are cut and signed.

## Quick start

On every machine, run the daemon as a user service (launchd on macOS, `systemd --user` on Linux):

```sh
agentferry service install          # `--print` shows the unit without installing it
# or, for a Homebrew installation:
brew services start agentferry
```

On the main machine (the **source**):

```sh
agentferry pair                     # prints: agentferry follow af1…   (works once, for 10 minutes)
agentferry account add              # runs `claude setup-token`; approve in the browser. Repeat per account you use.
```

On each other machine (a **follower**):

```sh
agentferry follow af1…              # the line `pair` printed
agentferry status                   # following laptop (…, connected); claude follower you@example.com live, expires in 3h 58m
```

Switching accounts on the source now switches every follower within seconds. On a Linux box nobody logs in to,
also run `loginctl enable-linger $USER` so the user service runs without a session.

## Usage

| Command | What it does |
| --- | --- |
| `agentferry daemon` | Run everything in the foreground (what the service runs) |
| `agentferry host [<harness>…]` / `--none` | Be the source for these harnesses (default `claude`); `pair` does `host claude` if this machine is the source for nothing |
| `agentferry pair [--ttl <secs>]` | Print a one-time ticket |
| `agentferry follow <ticket>` | Pair with that source and follow it; `follow` alone shows what this machine follows (or runs the daemon if none is running) |
| `agentferry status [--json] [--badge <harness>] [--wait <secs>]` | Roles, peers and whether they are connected, each harness's account, live or standing, expiry; the update state, refresh on sync, the keepalive, sign-ins. `--badge` prints one line for a status bar (see the herdr plugin); `--wait` first waits for a change |
| `agentferry login [claude\|codex] [--no-wait] [--force]` | On a follower: sign the harness in on this machine with the browser on the source (see [Remote sign-in](#remote-sign-in)) |
| `agentferry login --url <url>` / `login --cancel` | Open a sign-in link printed here in the source's browser; stop the sign-in running or served here |
| `agentferry login-code [<code>\|-]` | On the source: send the code a follower's sign-in page showed to that follower |
| `agentferry remote-auth allow\|deny <follower>` | On the source: let one follower have its sign-in pages opened here |
| `agentferry refresh [claude] [--force] [--json]` | Make Claude Code on the source refresh its token now (on a follower: ask the source); see [Refresh on sync](#refresh-on-sync) |
| `agentferry unpair <peer>` | On the source: a follower (label, id or id prefix); on a follower: the source (`host`). The follower deletes its credentials |
| `agentferry account add [--harness claude] [--token -] [--label <l>] [--account <id>]` | Register a standing credential on the source: runs `claude setup-token` in a pty and captures the token, or reads one from stdin |
| `agentferry account list [--json]` / `account remove <id or label>` | The standing credentials (never shown); removing one deletes it on followers |
| `agentferry service install [--print]` / `service uninstall` | The launchd agent / systemd user unit |
| `agentferry update [--check] [--version <v>]` | Update this binary from the latest release, verified (see [docs/releases.md](docs/releases.md)) |
| `agentferry hook session-start [--harness <name>]` | For the coding-agent plugins |
| `agentferry herdr …` | Helpers for the herdr plugin (hidden) |

Commands other than `daemon`, `service`, `update`, `hook` and `herdr` talk to the daemon over
`$AGENTFERRY_HOME/agentferry.sock` (0600) and exit with status 3 if it is not running.

## How it works

- Each machine runs one daemon, `agentferry daemon`, installed as a launchd agent or systemd user unit. It holds the Iroh
  endpoint, the pairings and the state, and runs one adapter per harness. On each machine a harness is either a source
  (this machine is the authority, usually the laptop) or a follower (it mirrors a paired source). The CLI and the
  plugins talk to the daemon over its local socket.
- An adapter knows where its harness keeps its auth, which account that is, what of it may be shared (the state minus
  every refresh-capable secret), what its standing credential is, and how a follower writes a credential so the harness
  and its running sessions pick it up.
- A source re-reads its auth every 5 seconds and, on any change, sends each connected follower a Selection: the account,
  the live credential, and a generation number, so a follower ignores replays and stale ones. The follower writes the
  harness's own file atomically, 0600. A running session reads it on its next request, so a swap reaches it live.
- With the source off, a follower keeps the last selection. When its live token is within 5 minutes of expiry, it writes
  the standing credential of the same account instead; a fresh live token from the source takes over again.
- `pair` prints a ticket (the source's address plus a 128-bit, single-use secret that expires in 10 minutes). `follow`
  presents it once; after that, only the two node ids recognise each other.
- Each install has an ed25519 key; its public half is the node id. Connections are QUIC + TLS bound to node ids, ALPN
  `agentferry/1`. Paths, best first: direct on the LAN (mDNS) or over any interface (so a Tailscale/WireGuard address
  works inside the tunnel), hole-punched across the internet, then relayed through n0's public relays or your own
  (`AGENTFERRY_RELAY`). Relays only forward encrypted packets. No ports need opening.

## Harnesses

| Harness | Source reads | Account | Live | Standing | Follower writes |
| --- | --- | --- | --- | --- | --- |
| `claude` | macOS: Keychain `Claude Code-credentials` (via `security`); Linux: `~/.claude/.credentials.json` | `claudeAiOauth.accountUuid`, label from `~/.claude.json` | `claudeAiOauth` without `refreshToken`, `refreshTokenExpiresAt` (and without `mcpOAuth`) | `claude setup-token` | `~/.claude/.credentials.json` |
| `codex` | `$CODEX_HOME/auth.json` | `tokens.account_id`, label from the id token's e-mail | `auth.json` without `tokens.refresh_token` | an OpenAI API key (`--token -`) | `$CODEX_HOME/auth.json` |
| file adapters | any JSON file | a JSON pointer | the file minus the pointers you list | a template | the file |

Codex support is experimental. Unlike Claude Code, we have not yet verified that a running Codex re-reads `auth.json` per
request and works with an empty refresh token.

### Other harnesses (pi and anything with a JSON auth file)

Any harness whose auth is one JSON file can be followed with no code, from `$AGENTFERRY_HOME/adapters.json`:

```json
{ "adapters": [ {
    "name": "pi",
    "path": "~/.pi/agent/auth.json",
    "account": "/account/id",
    "label": "/account/email",
    "expires_at": "/expires",
    "strip": ["/refresh_token"],
    "standing": { "template": { "api_key": "{{token}}" }, "hint": "an API key from the provider's console" }
} ] }
```

`strip` lists the JSON pointers that must not leave the source (the refresh token and anything like it). Define the adapter
on both machines, then `agentferry host claude pi` on the source.

## Refresh on sync

On by default on a claude source. When a follower syncs, the source's Claude Code refreshes its token, so followers get
an access token with the longest possible remaining life. Claude Code stays the only refresher; agentferry never reads
out, uses or sends the refresh token.

- It runs when a follower connects and the token is due: less than `AGENTFERRY_REFRESH_MIN_LEFT` (4h) left, or more than
  half its life used. Also `agentferry refresh [--force]`: on the source it refreshes there; on a follower it asks the
  source and waits for the fresh token. With `AGENTFERRY_HOST_KEEPALIVE=1` the source also refreshes on its own as soon as
  the token is due, and if that fails it falls back to a plain `claude -p` run near expiry.
- To refresh, agentferry rewrites only `claudeAiOauth.expiresAt` in the source's credentials (the Keychain item
  `Claude Code-credentials`, updated in place through the Security framework, or `~/.claude/.credentials.json`) to an
  hour ago, keeping every other byte, and runs `claude -p "Reply with OK."`. Claude Code sees an expired token and refreshes it, as it would at expiry.
  agentferry then checks that the token changed and its expiry moved forward, and publishes it. If Claude Code did not
  refresh, the original expiry is put back, and the failure is logged and shown in `status`. The marked token is never
  sent to followers.
- Only one refresh runs at a time. agentferry makes at most one attempt per `AGENTFERRY_REFRESH_COOLDOWN` (30m) and
  never refreshes a token that is not due. `--force` skips the cooldown and the due check, never the one-at-a-time lock.
- `agentferry status` shows the setting and the last refresh (when, what started it, the result, the new expiry);
  `status --json` has it under `refresh`. `AGENTFERRY_REFRESH_ON_SYNC=0` on the source stops refreshing for followers
  (connects and their requests); `agentferry refresh` on the source still works. `AGENTFERRY_REFRESH_TIMEOUT` (2m) is how
  long Claude Code may run. Followers asking for a refresh need a 0.4.0 source.

## Remote sign-in

Off by default. A follower can sign a harness in on itself, with the browser part on its source. Use it for a harness
the source does not ferry (Codex on a box whose source only hosts Claude, a first sign-in on a fresh VM), or anything that
needs its own session on that machine.

```sh
agentferry login codex          # on the follower; or `agentferry login` for claude
```

1. The follower runs the harness's own sign-in in a pseudo-terminal: `claude auth login` (a full session of its own, stored
   where Claude Code stores it on that machine) or `codex login`. It reads the sign-in URL from the output and sends only
   that URL to the source, over the paired Iroh connection. The harness's output, and the credentials it stores, stay on the
   follower and are never logged.
2. The source opens it in its default browser (`open` on macOS, `xdg-open` on Linux; `AGENTFERRY_OPEN_BIN` overrides), logs
   a one-line notice and shows it in `agentferry status` (`remote sign-in: codex for vm (auth.openai.com): opened`). It
   opens only `https` pages on known sign-in sites (`claude.ai`, `claude.com`, `platform.claude.com`,
   `console.anthropic.com`, `auth.openai.com`, plus `AGENTFERRY_REMOTE_AUTH_HOSTS`).
3. The callback comes back one of two ways:
   - A localhost redirect (Codex: `redirect_uri=http://localhost:1455/auth/callback`): the source listens on
     127.0.0.1 (and ::1) at that port for as long as the sign-in lasts and carries each connection over a new Iroh stream to
     the follower, which connects to 127.0.0.1 at the port it parsed from its own URL (the source cannot pick another one).
   - A code to paste (Claude's headless flow shows a code on platform.claude.com): run
     `agentferry login-code <code>` on the source (or `login-code -` to read it from stdin); the follower types it into the
     harness's prompt. The code is never logged or shown in status.
4. One sign-in at a time; it ends when the harness exits, on `agentferry login --cancel` (either side), when the follower
   disconnects, or after 10 minutes, and the forward closes with it.

The source has to allow it: `AGENTFERRY_REMOTE_AUTH=1` in its daemon's environment allows every follower,
`agentferry remote-auth allow <follower>` one (`deny` takes it back). Otherwise the follower gets a refusal that says so.
A follower refuses `agentferry login <harness>` for a harness it follows from its source (agentferry would overwrite that
sign-in) unless given `--force`. Both machines need 0.3.0 or newer; with an older source, `login` says so.

`agentferry login --url <url>` hands a sign-in link printed by something else on the follower (you ran `claude` or
`codex login` in a pane yourself) to the source's browser, with the same localhost forwarding; a code the page shows is
pasted where the link was printed. The herdr plugin's link handler uses this.

## Claude Code plugin

`plugin/` is a Claude Code plugin (it needs the `agentferry` binary on `PATH`). The repository is its own marketplace:

```
/plugin marketplace add ailio-technologies-inc/agentferry
/plugin install agentferry@agentferry
```

Or try it for one session with `claude --plugin-dir ./plugin`.

- `/agentferry [status | pair | follow <ticket> | login [claude|codex] | login-code <code> | remote-auth … | account … |
  unpair <peer>]` runs the CLI and explains the result. `/agentferry login` starts a sign-in through the source and returns
  (it runs `agentferry login --no-wait`), then follows it with `agentferry status`.
- A `SessionStart` hook runs `agentferry hook session-start`: if this machine follows a source and its credential is stale, it
  waits up to 4 seconds for a fresh one. It never blocks longer than about 5 seconds, never fails the session, and says
  something (one line of context) only if the credential is still stale.

## pi plugin

The repository root is a [pi package](https://pi.dev) (pi 1.6 or newer; it needs the `agentferry` binary on `PATH`, or
its full path in `AGENTFERRY_BIN`). Install it with:

```sh
pi install git:github.com/ailio-technologies-inc/agentferry
```

For a checkout, `pi install ./packages/pi` loads only this workspace and `pi -e ./packages/pi` tries it for one invocation.
The plugin uses the [file adapter named `pi`](#other-harnesses-pi-and-anything-with-a-json-auth-file); configure that on
the source and follower first.

- `/agentferry` defaults to `status`; it also covers `refresh`, `pair`, `follow`, `login`, `login-code`, `remote-auth`,
  `account list`/`remove`, `unpair` and `host`. Arguments are passed directly to the binary, without a shell. Login adds
  `--no-wait` and then shows status. Remote sign-in supports Claude Code and Codex, not pi itself; interactive
  `account add` stays in your terminal.
- At session start it runs `agentferry hook session-start --harness pi`. It waits up to 4 seconds for a stale credential
  and warns if it remains stale; a missing binary, stopped daemon or missing adapter stays silent, and startup never fails.

See [packages/pi/README.md](packages/pi/README.md) for the full command list and development commands.

## herdr plugin

`herdr/` is a [herdr](https://herdr.dev) plugin (herdr 0.9.5 or newer; it needs the `agentferry` binary on each machine
it runs on, on `PATH`, in `~/.local/bin` or set as `AGENTFERRY_BIN` in the plugin's config):

```sh
herdr plugin install ailio-technologies-inc/agentferry/herdr
```

- Auth badges. On `pane.agent_detected` and `pane.agent_status_changed` the plugin reports a pane token `auth` on
  Claude Code and Codex panes: `you@example.com · 3h 58m`, or `! you@example.com · 4m · auth stale · source offline` with a
  matching state label when the credential is stale or the source is offline (`! agentferry is not running` when the daemon
  is down). A startup hook keeps them current: it long-polls the daemon's control socket (`agentferry status --wait 60`), so
  it wakes when a credential or a connection changes and otherwise once a minute, and exits when the herdr server is gone.
  Badges expire after 15 minutes if nothing refreshes them. Tokens show only where your sidebar layout has them:

  ```toml
  [ui.sidebar.agents]
  rows = [
    ["state_icon", "machine", "workspace", "tab"],
    ["agent", "state_text"],
    [{ token = "$auth", dim = true, rules = [{ starts_with = "!", fg = "#f55", dim = false }] }],
  ]
  ```

- Sign-in notices. When a Claude Code or Codex pane stops (idle, done or blocked) and its recent output looks like a
  sign-in error (`authentication_error`, `Please run /login`, `OAuth token has expired`, …), a herdr notification suggests
  `agentferry login <harness>` (at most once per pane per 10 minutes).
- Actions (`herdr plugin action list --plugin ailio.agentferry`): `status` (a popup with `agentferry status`),
  `pair-machine` (pick a saved herdr machine, run `agentferry pair` here and `agentferry follow <ticket>` there over SSH to
  the machine's saved target, with `ssh -o BatchMode=yes`; if that fails it prints the exact command to run there; herdr
  itself has no API for a one-off command on a saved machine), `login` (a popup running `agentferry login` for the pane's
  agent), `refresh`, and `open-sign-in`.
- Link handler. Ctrl-click on a Claude or OpenAI sign-in link: on a follower it goes to the source's browser
  (`agentferry login --url`), elsewhere it opens in this machine's browser.

Bind the actions to keys in herdr's config, for example:

```toml
[[keys.command]]
key = "prefix+alt+a"
type = "plugin_action"
command = "ailio.agentferry.status"
description = "agentferry status"

[[keys.command]]
key = "prefix+alt+l"
type = "plugin_action"
command = "ailio.agentferry.login"
description = "agentferry login"
```

Plugin settings go in `$(herdr plugin config-dir ailio.agentferry)/agentferry.env`: `AGENTFERRY_BIN=…`,
`AGENTFERRY_HERDR_WATCH=0` (no background refresh), `AGENTFERRY_HERDR_PAIR_SSH=0` (pair-machine only prints the command).
Actions and hooks run on the machine whose herdr server owns the pane or workspace (with a saved machine selected, its
plugins run there), so install the plugin on each machine whose panes should get badges, and run `pair-machine` from Local.

## Herdr app mod

`herdr-app/` is a mod for the Herdr desktop app (Homebrew cask `herdr-app`, herdr-core `hc`), a different extension
system from the terminal herdr's plugins above. It adds a status bar item with this computer's role and time left, a
Logins sidebar section with an auth badge per machine and agent, a panel that can pair a machine, sign it in or refresh
now, a notification when an agent stops on a sign-in error, and a handler that opens a follower's sign-in links in its
source's browser.

```sh
cd herdr-app && node install.mjs --layout
```

Herdr's own layouts are read-only, so `--layout` clones the shown one as `<name>-agentferry` and adds the blocks there.
[herdr-app/README.md](herdr-app/README.md) covers what each part shows and does, the settings, and the sandbox used to
develop it.

## Configuration

Everything is an environment variable (a `.env` in the working directory is read first; `.env.example` lists them all), and
`service install` copies the installing shell's `AGENTFERRY_*` settings into the unit. The ones you are most likely to set:

| Variable | Default | Meaning |
| --- | --- | --- |
| `AGENTFERRY_LABEL` | host name | this machine's name in peers' status and logs |
| `AGENTFERRY_RELAY` | `n0` | `n0` (public relays), `disabled`, or a self-hosted iroh-relay URL |
| `AGENTFERRY_BIND` | all interfaces | bind one address, e.g. a tailnet `100.x.y.z:0` |
| `AGENTFERRY_REMOTE_AUTH` | `0` | source: open sign-in pages for every paired follower |
| `AGENTFERRY_REFRESH_ON_SYNC` | `1` | source: Claude Code refreshes when a follower connects and the token is due, or a follower asks (see [Refresh on sync](#refresh-on-sync)) |
| `AGENTFERRY_HOST_KEEPALIVE` | `0` | source: also refresh with nobody asking, as soon as the token is due |
| `AGENTFERRY_AUTO_UPDATE` | `1` | `0`: the daemon does not check for updates |

The full table (state directory, discovery, harness paths and binaries, timings, update channel, logging) is in
[docs/configuration.md](docs/configuration.md).

## Security model

- The refresh token never leaves the source. Live credentials are built from a whitelist of fields; a unit test serializes
  a Selection from credentials holding a refresh token and checks it is absent. Live tokens last hours; standing tokens can be
  revoked on claude.ai (or wherever the provider issues them) and removed with `agentferry account remove`.
- Only paired node ids connect. Anything else is closed without a reply. A stranger is listened to only while a ticket is
  outstanding, and only to present that ticket's secret: 128 bits, single use, expiring (10 minutes by default). Whoever holds
  an unused ticket can pair, so treat it like a password until it is used.
- At rest: 0600 files in a 0700 state directory (the key, the standing tokens, the last live credential) and the harness's
  own file, written atomically. The control socket is 0600: anyone who can use it is already this user.
- Every Selection carries a generation; a follower ignores replays and stale ones.
- The source logs each follower's connect and disconnect by node id and label. Tokens are never logged or printed.
- Remote sign-in is off unless the source allows it. A follower sends a URL only; the source opens only `https` pages on
  known sign-in sites, listens only on loopback, only at the port in that URL, only while that sign-in lasts (at most 10
  minutes), and the follower connects only to the port it parsed itself. A sign-in code is relayed in memory and never
  logged. Anyone who can use a paired follower's control socket can make the source's browser open a sign-in page, which
  is why it is opt-in per follower.
- Updates are verified against a minisign key built into the binary before anything is replaced; see
  [docs/releases.md](docs/releases.md) for the key and how to check a download by hand.

## Limits

- macOS followers for Claude Code: a follower writes `~/.claude/.credentials.json`, but Claude Code on macOS reads the
  Keychain. A Mac works as a source; followers should be Linux for now.
- Codex live following is not yet verified against a running Codex (see [Harnesses](#harnesses)).
- A `claude setup-token` token carries only `user:inference`; that this is enough for every agent use is still to be verified.
- One source per follower. A follower with no standing credential for the selected account loses access when the live token
  expires and the source is off.
- Tickets do not survive a restart of the source's daemon; pair again.
- Remote sign-in: `claude auth login` running headless in a pty on a Linux follower, and `codex login`'s exact output, were
  checked against fake harnesses that print what those commands print, not against the real ones.
- Not built yet: `follow --failover` (switch accounts on repeated 429s), an MCP `agentferry_status` tool, a pi adapter (use
  a file adapter).

## Repo layout

| Path | What |
| --- | --- |
| `src/` | The `agentferry` binary: the daemon, the control socket and CLI, the Iroh endpoint and wire protocol, pairing tickets, remote sign-in, `service`, `update` |
| `src/adapter/` | The harness adapters: `claude`, `codex` and the generic `file` adapter |
| `tests/` | The end-to-end suites (see below) |
| `plugin/`, `.claude-plugin/` | The Claude Code plugin and the marketplace entry that points at it |
| `packages/pi/`, root `package.json` | The pi extension, packaged at both the workspace and repository root |
| `herdr/` | The herdr plugin |
| `site/` | The landing page at [agentferry.ailio.dev](https://agentferry.ailio.dev), deployed to Cloudflare Pages from Actions |
| `docs/` | [Configuration](docs/configuration.md), [updates and releases](docs/releases.md), and the README's images |
| `install.sh`, `Dockerfile` | The installer, and a static distroless image (a follower or source for file-based harnesses on Linux) |
| `DESIGN.md`, `CHANGELOG.md` | The design and the decisions made while building it; what changed in each release |

## Working in the repo

With [mise](https://mise.jdx.dev):

```sh
mise install          # the Rust and Node toolchains
npm install           # development-only TypeScript and Node/pi types
mise run setup        # .env from .env.example
mise run dev          # the daemon in the foreground, with .env
mise run check        # Rust and TypeScript lint, all Rust and npm workspace tests (what CI runs)
mise run pi:test      # just the pi extension's tests
```

The root npm workspace includes `packages/*` and `herdr-app`; `npm test` runs every workspace's tests. `cargo test` runs
the unit tests and these end-to-end suites. No test reads the real `~/.claude`, `~/.codex` or the
Keychain.

- `tests/ferry.rs`: a source and a follower daemon in one process over loopback Iroh (relays and discovery disabled) with
  fake credential files. Pair, follow, standing accounts, account switch, codex alongside, source down → last selection
  kept → standing fallback at live expiry, reconnect, a stranger refused, unpair → credentials deleted.
- `tests/remote_auth.rs`: remote sign-in across two daemons with fake harness scripts. Refused while off, a codex-like
  sign-in whose localhost callback is forwarded from the source's port to the follower's, a claude-like one whose pasted
  code is typed into its prompt, one at a time, the source's timeout closing the forward, a clicked link, cancel, and
  taking the permission back.
- `tests/keepalive.rs`: a source with a fake `claude`. Not run with an hour left, run once inside twice the margin, not
  again over dozens of polls.
- `tests/refresh.rs`: refresh on sync with a fake `claude` that refreshes only a token marked expired, over a credentials
  file and a fake `security` (the Keychain). A connect-time refresh reaching a follower, a Claude Code that does not
  refresh leaving the store byte for byte as it was, the cooldown and the lock, undoing a refresh a stopped daemon left,
  and no refresh token in any log line or frame on the wire.
- `tests/cli.rs`: the real binary as a daemon, driven through the CLI.

Releasing is a tag push; see [docs/releases.md](docs/releases.md). The README's images are SVGs in `docs/assets/`.

## License

MIT or Apache-2.0, at your option; see [LICENSE-MIT](LICENSE-MIT) and [LICENSE-APACHE](LICENSE-APACHE). agentferry is an
independent tool, not affiliated with or endorsed by Anthropic, OpenAI or the makers of the other harnesses it works with.
