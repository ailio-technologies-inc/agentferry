# Configuration

Every setting is an environment variable. A `.env` in the working directory is read first, and `.env.example` lists them
all. `agentferry service install` copies the installing shell's `AGENTFERRY_*` settings into the launchd agent or systemd
unit (except `AGENTFERRY_GITHUB_TOKEN`).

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
| `AGENTFERRY_CLAUDE_BIN` | `claude` | for `setup-token`, `login` (`claude auth login`), the keepalive and refresh on sync |
| `CODEX_HOME`, `AGENTFERRY_CODEX_AUTH` | `~/.codex`, `$CODEX_HOME/auth.json` | Codex's auth file |
| `AGENTFERRY_CODEX_BIN` | `codex` | for `login codex` (`codex login`) |
| `AGENTFERRY_ADAPTERS` | `$AGENTFERRY_HOME/adapters.json` | file adapter definitions |
| `AGENTFERRY_POLL_SECS` | `5` | how often a source re-reads its auth and a follower re-checks expiry |
| `AGENTFERRY_LIVE_MARGIN_SECS` | `300` | a live token this close to expiry gives way to the standing one |
| `AGENTFERRY_PING_SECS` | `15` | pings; a peer silent for three is dropped |
| `AGENTFERRY_PAIR_TTL_SECS` | `600` | ticket lifetime |
| `AGENTFERRY_HOST_KEEPALIVE` | `0` | source: refresh with nobody asking, as soon as the token is due (as refresh on sync decides), and if that forced refresh fails, also the plain near-expiry run below as a fallback; with `AGENTFERRY_REFRESH_ON_SYNC=0`, a minimal `claude -p "Reply with OK."` when the live token is within twice `AGENTFERRY_LIVE_MARGIN_SECS` of expiry, at most once every 10 minutes; `status` shows on/off, the last run and its result |
| `AGENTFERRY_REFRESH_ON_SYNC` | `1` | source: when a follower connects and the token is due, and when a follower runs `agentferry refresh`, mark the stored token expired and run `claude -p` so Claude Code refreshes it (restored if it does not); `0` turns that off (`agentferry refresh` on the source still works) |
| `AGENTFERRY_REFRESH_MIN_LEFT` | `4h` | a refresh is due once less than this is left, or more than half the token's life is used |
| `AGENTFERRY_REFRESH_COOLDOWN` | `30m` | the least time between two refresh attempts (`--force` skips it) |
| `AGENTFERRY_REFRESH_TIMEOUT` | `2m` | how long Claude Code may run for a refresh |
| `AGENTFERRY_KEYCHAIN_NATIVE` | `1` | macOS source: update the Keychain item in place through the Security framework (any size, nothing on a command line); `0` uses only `security` (items up to about 2 KB); off when `AGENTFERRY_SECURITY_BIN` is set to another binary |
| `AGENTFERRY_SECURITY_BIN` | `security` | the `security` binary a macOS source reads the Keychain item with (and writes it with when the native update is off or unavailable) |
| `AGENTFERRY_REMOTE_AUTH` | `0` | source: open sign-in pages for every paired follower (see [Remote sign-in](../README.md#remote-sign-in)) |
| `AGENTFERRY_REMOTE_AUTH_HOSTS` | none | source: more sign-in sites it may open, comma separated host names |
| `AGENTFERRY_OPEN_BIN` | `open` / `xdg-open` | source: what opens a URL in the browser |
| `AGENTFERRY_AUTO_UPDATE` | `1` | `0`: the daemon does not check for updates (`agentferry update` still works) |
| `AGENTFERRY_UPDATE_INTERVAL` | `6h` | how often the daemon checks: `90s`, `30m`, `6h`, `1d`; jittered by a tenth |
| `AGENTFERRY_UPDATE_CHANNEL` | `stable` | `stable` skips prereleases, `prerelease` takes them too |
| `AGENTFERRY_GITHUB_TOKEN` | none | only to raise the GitHub API rate limit; not copied into the service unit |
| `AGENTFERRY_LOG` | `agentferry=info,iroh=warn` | tracing filter |

`install.sh` reads two more, at install time only: `AGENTFERRY_VERSION` (pin a version, e.g. `0.3.0`) and
`AGENTFERRY_INSTALL_DIR` (default `~/.local/bin`).
