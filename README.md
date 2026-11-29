# agentferry

Keep every machine your coding agents run on signed in to their harness (Claude Code first; Codex, and anything whose auth is
a JSON file) **as whatever account your main machine uses**, peer to peer over [Iroh], and keep them working when the main
machine is off.

You switch accounts on your laptop (with cswap, `/login`, `codex login`, anything). A small daemon carries that choice to your
other machines (an agent VM, a build box, a remote dev box), and their running sessions follow it on their next request.
agentferry does not manage accounts: whatever keeps your main machine signed in stays in charge.

```
laptop (source)                                     agent VM (follower)
Keychain "Claude Code-credentials"  ── Iroh ──▶   ~/.claude/.credentials.json   ◀── running claude sessions re-read it
  refresh token stays here                         access token only, 0600, written atomically
```

[Iroh]: https://iroh.computer

## Why two kinds of credential

A normal login is an OAuth session whose refresh token rotates on every use. If two machines refresh one session, one of them
is logged out, and the server may revoke the whole session on refresh-token reuse. So **the refresh token never leaves the
source**, and a follower gets two other things:

| | What | Lasts | Used |
| --- | --- | --- | --- |
| **Live** | the source's current access token (full scopes) | hours | while the source is up and the token is fresh |
| **Standing** | one long-lived token per account: `claude setup-token` (no refresh, no rotation), an OpenAI API key for Codex | about a year | when the live token nears expiry and the source is off |

A follower writes the live credential while it is fresh and falls back to the standing credential **of the same account**
when the live one nears expiry. An account with no standing credential works only while the source is up.

Claude Code was checked before building: it runs with an access token and no refresh token in its credentials file, a running
session re-reads the file on every request, and an `expiresAt` in the past with no refresh token does not log it out.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/ailio-technologies-inc/agentferry/main/install.sh | sh
```

The script picks the release build for the machine (Linux x86_64 or aarch64, static musl; macOS Apple silicon or Intel),
checks its SHA-256 against the release's `SHA256SUMS` and, if `minisign` is installed, `SHA256SUMS`'s signature (without
minisign it says so and checks the SHA-256 only), and installs `~/.local/bin/agentferry`. `AGENTFERRY_VERSION=0.2.0` pins a
version, `AGENTFERRY_INSTALL_DIR` changes the directory. Or download an archive from the
[releases](https://github.com/ailio-technologies-inc/agentferry/releases) yourself.

From source, with a current stable Rust:

```sh
cargo install --locked --git https://github.com/ailio-technologies-inc/agentferry   # or: mise run release, then copy target/release/agentferry
```

One binary, macOS and Linux. Put it on every machine.

## Updates

Installed copies keep themselves up to date from GitHub releases. The daemon checks at start (after a few seconds) and
every `AGENTFERRY_UPDATE_INTERVAL` (6 hours, give or take a tenth); `agentferry update` does the same by hand, and
`agentferry update --check` only says whether there is a newer release.

1. It reads the latest release from the GitHub API (`/releases/latest`; with `AGENTFERRY_UPDATE_CHANNEL=prerelease`, the
   newest release including prereleases) and picks `agentferry-<target>.tar.gz` for this machine.
2. It downloads `SHA256SUMS` and `SHA256SUMS.minisig` and checks the signature against the minisign public key built into
   agentferry, including that the signed trusted comment names this release's tag (so an older release cannot be passed
   off as a newer one). Then it checks the archive's SHA-256 against `SHA256SUMS`. A release with no signature, a bad
   signature or a mismatched checksum is refused.
3. Only a newer version is installed. `agentferry update --version 0.1.0` installs exactly that one, older or not.
4. It writes the new binary next to the current one, runs its `--version`, keeps the current binary as `agentferry.old`
   in the same directory, and renames the new one over it. To roll back: `mv agentferry.old agentferry` there.
5. The daemon then exits with status **75**, and its service starts it again on the new binary: the launchd agent has
   `KeepAlive`, the systemd unit `Restart=always` (and treats 75 as a clean exit). A daemon running in a terminal re-executes
   itself instead.

A binary in a directory this user cannot write (installed by root, or by a package manager) is not touched: the daemon
reports it in its log and in `agentferry status` and carries on. A cargo-installed binary in `~/.cargo/bin` is updated like
any other. `AGENTFERRY_AUTO_UPDATE=0` turns the daemon's check off. The check sends a generic browser user agent and
nothing about the machine; `AGENTFERRY_GITHUB_TOKEN` is used only to raise GitHub's rate limit.

## Quick start

On every machine, run the daemon as a user service (launchd on macOS, `systemd --user` on Linux):

```sh
agentferry service install          # `--print` shows the unit without installing it
```

On the main machine (the **source**):

```sh
agentferry pair                     # prints: agentferry follow af1…   (works once, for 10 minutes)
agentferry account add              # runs `claude setup-token`; approve in the browser. Repeat per account you use.
```

On each other machine (a **follower**):

```sh
agentferry follow af1…              # the line `pair` printed
agentferry status                   # following laptop (connected); claude follower you@example.com live, expires in 3h 58m
```

From now on, switching accounts on the source switches every follower within seconds. On a Linux box nobody logs in to,
also run `loginctl enable-linger $USER` so the user service runs without a session.

## Commands

| Command | |
| --- | --- |
| `agentferry daemon` | run everything in the foreground (what the service runs) |
| `agentferry host [<harness>…]` / `--none` | be the source for these harnesses (default `claude`); `pair` does `host claude` if this machine is the source for nothing |
| `agentferry pair [--ttl <secs>]` | print a one-time ticket |
| `agentferry follow <ticket>` | pair with that source and follow it; `follow` alone shows what this machine follows (or runs the daemon if none is running) |
| `agentferry status [--json]` | roles, peers and whether they are connected, each harness's account, live or standing, expiry; the update state |
| `agentferry unpair <peer>` | on the source: a follower (label, id or id prefix); on a follower: the source (`host`). The follower deletes its credentials |
| `agentferry account add [--harness claude] [--token -] [--label <l>] [--account <id>]` | register a standing credential on the source: runs `claude setup-token` in a pty and captures the token, or reads one from stdin |
| `agentferry account list [--json]` / `account remove <id or label>` | the standing credentials (never shown); removing one deletes it on followers |
| `agentferry service install [--print]` / `service uninstall` | the launchd agent / systemd user unit |
| `agentferry update [--check] [--version <v>]` | update this binary from the latest release, verified (see Updates) |
| `agentferry hook session-start` | for the Claude Code plugin |

Commands other than `daemon`, `service`, `update` and `hook` talk to the daemon over `$AGENTFERRY_HOME/agentferry.sock` (0600) and exit
with status 3 if it is not running.

## Claude Code plugin

`plugin/` is a Claude Code plugin (it needs the `agentferry` binary on `PATH`):

- `/agentferry [status | pair | follow <ticket> | account … | unpair <peer>]` runs the CLI and explains the result.
- A `SessionStart` hook runs `agentferry hook session-start`: if this machine follows a source and its credential is stale, it
  waits up to 4 seconds for a fresh one. It never blocks longer than about 5 seconds, never fails the session, and says
  something (one line of context) only if the credential is still stale.

The repository is its own marketplace: in Claude Code run `/plugin marketplace add ailio-technologies-inc/agentferry`, then
`/plugin install agentferry@agentferry`; or try it for one session with `claude --plugin-dir ./plugin`.

## Harnesses

| Harness | Source reads | Account | Live | Standing | Follower writes |
| --- | --- | --- | --- | --- | --- |
| `claude` | macOS: Keychain `Claude Code-credentials` (via `security`); Linux: `~/.claude/.credentials.json` | `claudeAiOauth.accountUuid`, label from `~/.claude.json` | `claudeAiOauth` without `refreshToken`, `refreshTokenExpiresAt` (and without `mcpOAuth`) | `claude setup-token` | `~/.claude/.credentials.json` |
| `codex` | `$CODEX_HOME/auth.json` | `tokens.account_id`, label from the id token's e-mail | `auth.json` without `tokens.refresh_token` | an OpenAI API key (`--token -`) | `$CODEX_HOME/auth.json` |
| file adapters | any JSON file | a JSON pointer | the file minus the pointers you list | a template | the file |

**Codex is experimental:** that a running Codex re-reads `auth.json` per request and works with an empty refresh token has
not been verified yet, as it was for Claude Code.

### Other harnesses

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

`strip` lists the JSON pointers that must not leave the source (the refresh token and anything like it). Define the adapter on
both machines, then `agentferry host claude pi` on the source.

## Configuration

Environment variables (a `.env` in the working directory is read first; `.env.example` lists them all). `service install`
copies the installing shell's `AGENTFERRY_*` settings into the unit.

| Variable | Default | Meaning |
| --- | --- | --- |
| `AGENTFERRY_HOME` | `~/.config/agentferry` | state: `key`, `peers.json`, `accounts.json`, `state.json`, the socket |
| `AGENTFERRY_LABEL` | host name | this machine's name in peers' status and logs |
| `AGENTFERRY_RELAY` | `n0` | `n0` (public relays), `disabled`, or a self-hosted iroh-relay URL |
| `AGENTFERRY_DISCOVERY` | `mdns,dns` | address lookup: `mdns` (LAN), `dns` (n0's DNS/pkarr), `none` |
| `AGENTFERRY_BIND` | all interfaces | bind one address, e.g. a tailnet `100.x.y.z:0` |
| `AGENTFERRY_CLAUDE_CREDENTIALS` | `~/.claude/.credentials.json` | the file a follower writes; set on macOS, a source reads it instead of the Keychain |
| `AGENTFERRY_CLAUDE_KEYCHAIN_SERVICE` | `Claude Code-credentials` | the Keychain item a macOS source reads |
| `AGENTFERRY_CLAUDE_CONFIG` | `~/.claude.json` | where the account's e-mail comes from |
| `AGENTFERRY_CLAUDE_BIN` | `claude` | for `setup-token` and the keepalive |
| `CODEX_HOME`, `AGENTFERRY_CODEX_AUTH` | `~/.codex`, `$CODEX_HOME/auth.json` | Codex's auth file |
| `AGENTFERRY_ADAPTERS` | `$AGENTFERRY_HOME/adapters.json` | file adapter definitions |
| `AGENTFERRY_POLL_SECS` | `5` | how often a source re-reads its auth and a follower re-checks expiry |
| `AGENTFERRY_LIVE_MARGIN_SECS` | `300` | a live token this close to expiry gives way to the standing one |
| `AGENTFERRY_PING_SECS` | `15` | pings; a peer silent for three is dropped |
| `AGENTFERRY_PAIR_TTL_SECS` | `600` | ticket lifetime |
| `AGENTFERRY_HOST_KEEPALIVE` | `0` | source: run a minimal `claude -p` shortly before expiry so Claude Code refreshes (unverified) |
| `AGENTFERRY_AUTO_UPDATE` | `1` | `0`: the daemon does not check for updates (`agentferry update` still works) |
| `AGENTFERRY_UPDATE_INTERVAL` | `6h` | how often the daemon checks: `90s`, `30m`, `6h`, `1d`; jittered by a tenth |
| `AGENTFERRY_UPDATE_CHANNEL` | `stable` | `stable` skips prereleases, `prerelease` takes them too |
| `AGENTFERRY_GITHUB_TOKEN` | none | only to raise the GitHub API rate limit; not copied into the service unit |
| `AGENTFERRY_LOG` | `agentferry=info,iroh=warn` | tracing filter |

## Network

Each install has an ed25519 key; its public half is the node id. Connections are QUIC + TLS bound to node ids, ALPN
`agentferry/1`. Paths, best first: direct on the LAN (mDNS) or over any interface (so a Tailscale/WireGuard address works inside
the tunnel), hole-punched across the internet, then relayed through n0's public relays or your own (`AGENTFERRY_RELAY`). Relays
only forward encrypted packets. No ports need opening.

## Security model

- **The refresh token never leaves the source.** Live credentials are built from a whitelist of fields; a unit test serializes
  a Selection from credentials holding a refresh token and checks it is absent. Live tokens last hours; standing tokens can be
  revoked on claude.ai (or wherever the provider issues them) and removed with `agentferry account remove`.
- **Only paired node ids connect.** Anything else is closed without a reply. A stranger is listened to only while a ticket is
  outstanding, and only to present that ticket's secret: 128 bits, single use, expiring (10 minutes by default). Whoever holds
  an unused ticket can pair, so treat it like a password until it is used.
- **At rest**: 0600 files in a 0700 state directory (the key, the standing tokens, the last live credential) and the harness's
  own file, written atomically. The control socket is 0600: anyone who can use it is already this user.
- Every Selection carries a generation; a follower ignores replays and stale ones.
- The source logs each follower's connect and disconnect by node id and label. Tokens are never logged or printed.

## Limits

- **macOS followers for Claude Code:** a follower writes `~/.claude/.credentials.json`, but Claude Code on macOS reads the
  Keychain. A Mac works as a source; followers should be Linux for now.
- **Codex** live following is not yet verified against a running Codex (see Harnesses).
- A `claude setup-token` token carries only `user:inference`; that this is enough for every agent use is still to be verified.
- One source per follower. A follower with no standing credential for the selected account loses access when the live token
  expires and the source is off.
- Tickets do not survive a restart of the source's daemon; pair again.
- Not built yet: `follow --failover` (switch accounts on repeated 429s), an MCP `agentferry_status` tool, a herdr plugin, a pi
  adapter (use a file adapter).

## Releases

Pushing a tag `v<version>` (matching `Cargo.toml`) runs `.github/workflows/release.yml`: it builds the four targets
(`cargo zigbuild` for the static Linux musl builds, native macOS runners for darwin), archives each as
`agentferry-<target>.tar.gz`, writes `SHA256SUMS`, signs it with minisign (trusted comment `agentferry <tag> SHA256SUMS`),
checks the signature against the public key in `src/update.rs`, and publishes the GitHub release. A tag with a `-`
(`v0.3.0-rc.1`) is published as a prerelease. Run by hand (Actions → release → Run workflow) it only builds.

The signing key's secret half lives in the repository's Actions secrets (`MINISIGN_SECRET_KEY`, `MINISIGN_PASSWORD`) and in
1Password, never in the repository. The public key, key id `E92253EAE4B70884`:

```
RWSECLfk6lMi6SK/3wZx91fBlS5s+Kvu9A8AWgOUma/IqtrGoN4EARfp
```

To check a download by hand: `minisign -Vm SHA256SUMS -P <that key>`, then `sha256sum -c --ignore-missing SHA256SUMS`.

## Develop

With [mise](https://mise.jdx.dev):

```sh
mise install          # the Rust toolchain
mise run setup        # .env from .env.example
mise run dev          # the daemon in the foreground, with .env
mise run check        # fmt, clippy, tests (what CI runs)
```

`cargo test` runs the unit tests and two end-to-end suites: `tests/ferry.rs` runs a source and a follower daemon in one
process over loopback Iroh (relays and discovery disabled) with fake credential files: pair, follow, standing accounts,
account switch, codex alongside, source down → last selection kept → standing fallback at live expiry, reconnect, a stranger
refused, unpair → credentials deleted. `tests/cli.rs` runs the real binary as a daemon and drives it through the CLI. No test
reads the real `~/.claude`, `~/.codex` or the Keychain.

## License

MIT or Apache-2.0, at your option.
