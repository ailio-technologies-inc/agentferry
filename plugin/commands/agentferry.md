---
description: Show or change where this machine's agent auth comes from (agentferry status, pair, follow, account, unpair)
argument-hint: "[status | pair | follow <ticket> | account add|list|remove | unpair <peer> | host <harness>...]"
allowed-tools: Bash(agentferry *)
---
agentferry keeps this machine's coding agents (Claude Code, Codex, …) signed in as whatever account the owner's main
machine (the source) uses. A daemon on each machine (`agentferry daemon`, usually a launchd or systemd user service) carries
the source's current account to its followers over Iroh. Live credentials are the source's short-lived access tokens (the
refresh token never leaves the source); standing credentials are long-lived per-account tokens (`claude setup-token`) that
keep a follower working while the source is off.

Run `agentferry $ARGUMENTS` with the Bash tool (if no arguments were given, run `agentferry status`). Then explain the
result briefly:

- For `status`: which machine this is, whether it is a source or follows one (and whether it is connected), which account
  each harness uses, whether the credential is live or standing, and when it expires. If the daemon is not running, say
  how to start it (`agentferry service install`, or `agentferry daemon` in the foreground).
- For `pair`: show the `agentferry follow <ticket>` line to run on the other machine; it works once, within 10 minutes.
- For `account add`: it runs `claude setup-token`, which needs the user to approve in a browser. It is interactive, so ask
  the user to run `agentferry account add` in their own terminal (or pipe a token with `--token -`) rather than running it
  yourself.

Never print, copy or ask for token values; agentferry never shows them.
