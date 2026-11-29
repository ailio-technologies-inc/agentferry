# AgentFerry for pi

A [pi package](https://github.com/ailio-technologies-inc/agentferry) for keeping pi's account in sync through the
`agentferry` daemon. It needs the `agentferry` binary on `PATH` (or its full path in `AGENTFERRY_BIN`) and a file adapter
named `pi` configured on the source and follower; see the repository README's **Other harnesses** section.

## Install

The repository root is a pi package:

```sh
pi install git:github.com/ailio-technologies-inc/agentferry
```

For a checkout, either load just this workspace or try the package for one invocation:

```sh
pi install ./packages/pi
pi -e ./packages/pi
```

## Use

```text
/agentferry
/agentferry status
/agentferry refresh [--force]
/agentferry pair
/agentferry follow <ticket>
/agentferry login [claude|codex]
/agentferry login-code <code>
/agentferry remote-auth allow|deny <follower>
/agentferry account list
/agentferry account remove <account>
/agentferry unpair <peer>
/agentferry host <harness>…
```

With no arguments, `/agentferry` shows status. `login` adds `--no-wait` and follows with `status`; remote sign-in itself
supports Claude Code and Codex, not pi. `account add` stays in the terminal because its credential prompt is interactive.
Arguments support quotes and backslash escapes, but are executed directly with `execFile`: no shell, expansion or command
substitution is involved. Follow tickets and sign-in codes are not included in extension-generated error messages.

At session start, the extension runs `agentferry hook session-start --harness pi`. It waits at most about five seconds for
a stale follower credential, warns only when it remains stale, and never prevents the session from starting. A missing
binary, stopped daemon or missing `pi` adapter stays silent.

## Develop

From the repository root:

```sh
mise install
mise run pi:test
```

The tests use Node's built-in test runner and TypeScript type stripping; there are no runtime dependencies beyond pi's
host-provided extension API.
