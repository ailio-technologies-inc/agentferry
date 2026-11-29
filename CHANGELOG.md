# Changelog

## Unreleased

- Homebrew installation on macOS and Linux, ARM and x86_64: `brew install ailio-technologies-inc/tap/agentferry`, with
  `brew services start agentferry` to run the daemon and `brew upgrade agentferry` for updates.
- A pi package (`packages/pi/`, also exposed by the repository root): `/agentferry` wraps the CLI without a shell, and a
  session-start check warns when the followed `pi` credential remains stale. The npm workspaces and Node toolchain are
  managed from the repository root and included in `mise run check`.

## 0.4.1 (2026-11-29)

- macOS: the forced refresh updates the Keychain item natively, through the Security framework (`SecItemUpdate` with
  the new data only), instead of `security -i`. 0.4.0 refused to write Claude Code's item once it held more than about
  2 KB (`security -i` reads lines of at most 4096 bytes), which an item with `mcpOAuth` entries soon does (36 KB on the
  machine it was found on). The same item is updated in place, so its label, comment and access list are unchanged and
  Claude Code keeps its access; there is no size limit and nothing is put on a command line. agentferry never deletes
  and recreates the item: if it cannot be updated in place the refresh is refused and says why. Keychain prompts are
  off for these calls (one that would prompt fails instead). Reads still go through `security` when the item's access
  list allows only it. `AGENTFERRY_KEYCHAIN_NATIVE=0` goes back to `security` alone, which stays the fallback when the
  native call is unavailable, with its size guard. The write is read back and compared, as before.
- Keepalive fallback: with refresh on sync on, when a forced refresh fails for a reason other than someone else changing
  the credentials meanwhile, the keepalive also runs the 0.3 near-expiry `claude -p`, so a source (and its followers) is
  never left without a way to renew. `status` shows both: the forced refresh, and the fallback `claude -p` keepalive with
  whether it stands in and its last run (`--json`: `keepalive.fallback_active`, `fallback_last_run_at`,
  `fallback_last_result`, `fallback_runs`; `refresh.last.changed_elsewhere`).
- A mod for the Herdr desktop app (`herdr-app/`, `node herdr-app/install.mjs --layout`). It adds a status bar item with
  this computer's role and its login's time left, a Logins sidebar section with an auth badge per Herdr machine and per
  Claude Code or Codex agent, and a panel with roles, accounts, update, keepalive and refresh state. From the panel you
  can pair a Herdr machine (`agentferry follow` runs there through herdr-core), refresh now (0.4.0), and sign a machine
  in remotely with the code box for `login-code`. It also posts a notification when an agent on any machine stops on a
  sign-in error, and adds a sign-in link handler for followers' terminals. Machines are matched to peers by node id. It
  is fed by `status --json --wait` on every machine. Tests run with `node --test herdr-app/test/*.test.js`, and
  `herdr-app/dev/sandbox.sh` runs it in a Herdr window and herdr-core of its own.

## 0.4.0 (2026-11-29)

- Refresh on sync (on by default on a claude source; `AGENTFERRY_REFRESH_ON_SYNC=0` turns it off for followers): the
  source's Claude Code refreshes its token so followers get one with the longest possible remaining life. Claude Code
  stays the only refresher; agentferry never extracts, uses or sends the refresh token. To force it, agentferry rewrites
  only `claudeAiOauth.expiresAt` in the source's store (the Keychain item through `security -i`, or the credentials file
  atomically) to an hour ago, every other byte kept, runs `claude -p "Reply with OK."`, and checks that the token changed
  and its expiry moved forward; if not, it puts the original expiry back, logs it and shows it in `status`. A daemon
  stopped mid-refresh undoes it at its next start. The marked token is never published.
- When: a follower connects and the token is due (less than `AGENTFERRY_REFRESH_MIN_LEFT`, 4h, left, or more than half
  its life used); `agentferry refresh [--force]` on the source, or on a follower (it asks the source, which honours it
  only with refresh on sync on); and the keepalive (`AGENTFERRY_HOST_KEEPALIVE=1`), which now refreshes as soon as the
  token is due instead of running `claude -p` near expiry. One at a time, at most once per `AGENTFERRY_REFRESH_COOLDOWN`
  (30m) except `--force`, never while the token is not due unless forced. Claude Code may run for
  `AGENTFERRY_REFRESH_TIMEOUT` (2m).
- `agentferry status` (and `--json`, `refresh`) shows refresh on sync, whether one runs, and the last attempt: when, what
  started it, the result and the new expiry. Kept in `state.json`.
- Protocol: a `refresh` feature, `RefreshRequest` and `RefreshResult`; peers negotiate it, so 0.3 peers are unaffected (a
  follower says so if its source is older).
- The Claude Code plugin's `/agentferry refresh [--force]`; the herdr plugin's refresh action runs `agentferry refresh`
  and then redraws the badges.
- The Keychain is read through the same store, so an item `security` prints as hex (non-ASCII, line breaks) now reads.
  `AGENTFERRY_SECURITY_BIN` names the `security` binary.

## 0.3.0 (2026-11-29)

- Remote sign-in (off by default): `agentferry login [claude|codex]` on a follower runs the harness's own sign-in there
  (`claude auth login`, `codex login`) in a pty and opens its page in the browser on the source, over the paired Iroh
  connection. A localhost redirect (Codex) is forwarded from the source's port back to the follower for the length of the
  sign-in; a code to paste (Claude's headless flow) is relayed with `agentferry login-code <code>` on the source and typed
  into the harness. One sign-in at a time, at most 10 minutes. The source must allow it: `AGENTFERRY_REMOTE_AUTH=1`, or
  `agentferry remote-auth allow <follower>`. It opens only https pages on known sign-in sites
  (`AGENTFERRY_REMOTE_AUTH_HOSTS` adds more). `agentferry login --url <url>` sends a link printed on the follower;
  `login --cancel` stops a sign-in. Peers negotiate the feature, so 0.2 peers keep working unchanged.
- A herdr plugin (`herdr/`, `herdr plugin install ailio-technologies-inc/agentferry/herdr`): `auth` badges on Claude Code
  and Codex panes with a warning when the credential is stale or the source is offline, kept current from the daemon's
  control socket; a pair-machine action for saved herdr machines; a status popup; a login popup; a link handler for
  Claude and OpenAI sign-in links; a notification when an agent stops on a sign-in error.
- `agentferry status` shows the keepalive (on or off, last run, result) and sign-ins in progress; `status --json` adds
  `fresh` and `time_left_secs` per harness, `login`, `remote_login`, `remote_auth` and `keepalive`. `status --badge
  <harness>` prints one tab-separated line for status bars; `status --wait <secs>` waits for a change first.
- The Claude Code plugin's `/agentferry` covers `login`, `login-code` and `remote-auth`.
- The keepalive is tested end to end against a fake `claude`: it runs once inside twice the margin and not again within
  10 minutes.
- `AGENTFERRY_CODEX_BIN` (for `login codex`) and `AGENTFERRY_OPEN_BIN` (what opens the browser on a source).
- Messages of a type a peer does not know are ignored instead of ending the session.

## 0.2.0 (2026-11-28)

- Release builds: every `v*` tag publishes static Linux builds (x86_64 and aarch64, musl) and macOS builds (Apple silicon
  and Intel) as `agentferry-<target>.tar.gz`, with a `SHA256SUMS` file signed with minisign (`SHA256SUMS.minisig`).
- `agentferry update [--check] [--version <v>]`: updates the binary in place from the latest release after verifying the
  signature against the public key built into agentferry and the archive's SHA-256. Only newer versions are installed
  unless `--version` names one; the previous binary is kept as `agentferry.old`.
- The daemon checks for updates at start and every `AGENTFERRY_UPDATE_INTERVAL` (6h), applies them and exits with status
  75 so its service restarts it on the new binary. `AGENTFERRY_AUTO_UPDATE=0` turns this off, `AGENTFERRY_UPDATE_CHANNEL`
  picks stable or prerelease. A binary in a directory it cannot write is reported and left alone.
- `agentferry status` shows the update state: current and latest version, last check, auto-update on or off.
- `service install` units: the systemd unit also treats status 75 as a clean exit to restart from; the launchd agent keeps
  `KeepAlive` with a 10 s throttle.
- `install.sh` for first installs (`curl -fsSL …/install.sh | sh`), into `~/.local/bin`.
- The Docker image sets `AGENTFERRY_AUTO_UPDATE=0` (a container updates with its image).

## 0.1.0 (2026-11-28)

- First version: the daemon, pairing over Iroh, the claude, codex and file adapters, standing credentials, the control
  socket and CLI, `service install`, the Claude Code plugin.
