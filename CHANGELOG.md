# Changelog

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
