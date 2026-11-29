# Changelog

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
