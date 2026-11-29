---
description: Show or change where this machine's agent auth comes from (agentferry status, pair, follow, login, account, unpair)
argument-hint: "[status | pair | follow <ticket> | login [claude|codex] | login-code <code> | remote-auth allow|deny <follower> | account add|list|remove | unpair <peer> | host <harness>...]"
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
  each harness uses, whether the credential is live or standing, and when it expires; the keepalive and any sign-in in
  progress. If the daemon is not running, say how to start it (`agentferry service install`, or `agentferry daemon` in the
  foreground).
- For `pair`: show the `agentferry follow <ticket>` line to run on the other machine; it works once, within 10 minutes.
- For `login [harness]` (on a follower): run it as `agentferry login <harness> --no-wait`, so it returns at once. It starts
  the harness's own sign-in on this machine and opens the sign-in page in the browser on the source. Tell the user to
  approve it there. If the page shows a code (Claude's headless flow), the user runs `agentferry login-code <code>` on the
  source, or pastes it to you if this session runs on the source, and you run `agentferry login-code -` with the code on
  stdin. Then check progress with `agentferry status` (the `sign-in:` line). The source must allow it
  (`AGENTFERRY_REMOTE_AUTH=1` there, or `agentferry remote-auth allow <this machine>` on it); if it refuses, say which.
- For `login-code` and `remote-auth` (on the source): say what was sent or allowed.
- For `account add`: it runs `claude setup-token`, which needs the user to approve in a browser. It is interactive, so ask
  the user to run `agentferry account add` in their own terminal (or pipe a token with `--token -`) rather than running it
  yourself.

Never print, copy or ask for token values; agentferry never shows them. A sign-in code is single use and short lived: pass
it on, but do not repeat it back.
