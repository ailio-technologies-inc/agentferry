# agentferry: design

Keep every machine your agents run on signed in, to Claude Code, Codex, pi or any other agent harness, as whatever account your
main machine uses, peer to peer, and keep them working when the main machine is off.

You switch accounts on your laptop (with cswap, `/login`, `codex login`, or anything else). A small daemon, `agentferry daemon`,
carries that choice to your other machines (an agent VM, a build box, a herdr remote), and their running sessions follow it on
their next request. It does not manage accounts itself: whatever keeps your main instance authenticated stays in charge.

## The daemon and harness adapters

One long-running daemon per machine (`agentferry daemon`, installed as a launchd or systemd user service) holds the Iroh endpoint,
the pairings and the state, and runs a **harness adapter** per harness it is configured for. The CLI and the plugins talk to the
daemon over a local socket (`$AGENTFERRY_HOME/agentferry.sock`, 0600); with no daemon running, CLI commands that need one say so.

On a machine, each harness is either a **source** (this machine's harness is the authority; usually the laptop) or a **follower**
(this machine mirrors a paired source for that harness), or not configured. One daemon may be the source for one harness and a
follower for another.

An adapter answers five questions for its harness:

| | |
|---|---|
| `read()` | Where the harness keeps its auth, and its current state (file, Keychain item, …) |
| `account()` | Which account that state is (a stable id and a label) |
| `live()` | The shareable live credential: the state with every refresh-capable secret removed |
| `standing()` | What a long-lived, non-rotating credential is for this harness (a setup-token, an API key), and how to obtain one |
| `write()` | How a follower applies a live or standing credential so the harness and its running sessions pick it up |

Built in:
- **claude**: Keychain `Claude Code-credentials` on macOS, `~/.claude/.credentials.json` on Linux; account = `accountUuid`; live =
  `claudeAiOauth` without `refreshToken`, `refreshTokenExpiresAt`, `mcpOAuth`; standing = `claude setup-token`; write = the
  credentials file, atomically (established below).
- **codex**: `~/.codex/auth.json` (`$CODEX_HOME`); the ChatGPT login's tokens rotate like Claude's, so live = the access/id tokens
  without the refresh token; standing = an OpenAI API key (codex's API-key auth mode). The build must verify, as was done for
  Claude, that a running Codex re-reads the file and works without a refresh token.
- **pi** and others: added as adapters once their auth storage is checked the same way.
- **file** (generic, from config): any harness whose auth is a JSON file: a path, a JSON pointer to the account id, the pointers to
  strip from the live credential (the refresh token and anything else that must not leave the source), and how to write a standing
  credential. This is how "anything" is covered without code.

Everything below describes the claude adapter concretely; the other adapters follow the same shape.

## What was established before building (2026-11-29, on a Linux VM, Claude Code 2.1.326)

1. Claude Code runs with a `~/.claude/.credentials.json` that holds an access token and no refresh token.
2. A running session reads the credentials file per request: rewrite it and the same process uses the new token on its next
   request (valid → bogus → valid in one `claude -p --input-format stream-json` session: ok, 401, ok). So a swap follows live.
3. An `expiresAt` in the past with no refresh token does not log the session out; the token is used until the server rejects it.

Still to verify (the build's first task): a `claude setup-token` token written into the credentials file as the access token
behaves the same, and its narrower scope (`user:inference`) does not break agent use.

## Why two kinds of credential

A normal login is an OAuth session whose refresh token rotates on every use. If two machines refresh one session, one is logged
out, and an OAuth server may revoke the whole session on refresh-token reuse. So **the refresh token never leaves the host**.

- **Live credential**: the host's current access token (full scopes), pushed while the host is up. Lasts hours.
- **Standing credential**: one `claude setup-token` token per account (about a year, no refresh, no rotation), registered once on
  the host and sent to followers. Lets a follower keep working, as the selected account, with the host off.

A follower writes the live credential while it is fresh, and falls back to the standing credential of the same account when the
live one nears expiry or the host is unreachable. An account with no standing credential works only while the host is up.

## Roles

**Host** (the main machine): `agentferry host`.
- Watches the main Claude Code's credentials: on macOS the Keychain item `Claude Code-credentials` (generic password, JSON), on
  Linux `~/.claude/.credentials.json` (`AGENTFERRY_CLAUDE_CREDENTIALS` overrides). The current account is `claudeAiOauth.accountUuid`;
  the label comes from `~/.claude.json` `oauthAccount.emailAddress` when present.
- On any change, and before the live token expires, publishes to every connected follower:
  `Selection { generation, account_uuid, label, live: Option<{ access_token, expires_at, scopes, subscription_type, rate_limit_tier,
  organization_uuid }> }`. `refreshToken`, `refreshTokenExpiresAt` and `mcpOAuth` are never read into a message.
- Holds the standing credentials (`account add|list|remove`) and sends followers the set (`Accounts { version, accounts: [{
  account_uuid, label, token }] }`) when it changes or a follower reconnects with an older version. Removing an account tells
  followers to delete it.
- Freshness while idle: the host does not refresh tokens itself by default. Optional `AGENTFERRY_HOST_KEEPALIVE=1` nudges the local
  Claude Code to refresh shortly before expiry (a minimal `claude -p` run), so Claude Code stays the only refresher.

**Follower** (any other machine): `agentferry follow <ticket>` once, then `agentferry follow` (or the service) keeps it connected.
- Stores the host's identity and the standing credentials under its state dir (0600).
- Applies each Selection: writes `~/.claude/.credentials.json` atomically (temp file + rename, 0600), live credential if fresh,
  else the standing one for that account (`expiresAt` set from the token's known lifetime), else leaves the file and reports.
- Ignores any message whose generation is not newer than the last applied.
- With the host unreachable: keeps the last selection; switches live → standing as the live token nears expiry. Optional
  `--failover`: on repeated 429s for the selected account, move to another standing account (like `cswap auto`).

## Transport: Iroh

Not tied to Tailscale or WireGuard, but uses them as a network path when present.

- Each install has an ed25519 secret key (its Iroh node id). Connections are QUIC + TLS bound to node ids, ALPN `agentferry/1`.
- Paths, best first: direct (LAN via mDNS local discovery; any interface address, so a tailnet `100.x` address works inside the
  WireGuard tunnel), hole-punched across the internet, relayed. `AGENTFERRY_RELAY` = `n0` (default public relays) | `disabled` |
  `<url>` (self-hosted iroh-relay). `AGENTFERRY_DISCOVERY` = comma list of `mdns`, `dns` (n0's), `none`.
- Protocol: one bidirectional stream per follower connection, length-prefixed JSON messages, every message tagged with its
  harness (`claude`, `codex`, …) so one pairing carries all of them. Follower → `Hello { proto: 1,
  last_generation, accounts_version }`; host → current `Accounts` (if newer) and `Selection`, then each change; pings both ways.
- The host accepts only node ids on its paired list; everything else is closed without a reply.

## Pairing

`agentferry pair` on the host prints a ticket: base32 of `{ host node addr (id, relay url, direct addresses), one-time secret,
expiry (default 10 min) }`. `agentferry follow <ticket>` connects, presents the secret, and on success both sides record each
other's node id. The secret is single use. `agentferry unpair <peer>` on the host removes a follower (and tells it to delete its
credentials if connected); on a follower it forgets the host.

## Surfaces

**CLI** (one static binary): `daemon` (runs everything; `service install` sets it up), `host`, `pair`, `follow [<ticket>]`, `status [--json]`, `unpair <peer>`, `account add [--token -]
[--label]`, `account list`, `account remove`, `service install|uninstall` (launchd on macOS, systemd user unit on Linux),
`hook session-start` (for the plugin). `account add` without `--token` runs `claude setup-token` in a pty and captures the token
(the user approves in a browser, as Claude Code itself does); with `--token -` it reads one from stdin.

**Claude Code plugin** (`plugin/`): `/agentferry` slash command (pair, follow, status, account …) calling the CLI; a `SessionStart`
hook (`agentferry hook session-start`: if this machine follows a host and its credentials are stale, wait up to a few seconds for a
fresh Selection, never block longer); later an MCP tool `agentferry_status` so an agent can explain where its auth comes from.

**herdr plugin** (`herdr/`, 0.3.0): a pair-machine action, a status popup, `auth` pane tokens, a sign-in link handler and
a notification for agents stopped on a sign-in error (see "Remote sign-in and herdr (0.3.0)").

## Configuration

Environment variables, with a `.env` in the working directory read first; `.env.example` lists them all. State in
`$AGENTFERRY_HOME` (default `~/.config/agentferry`): `key` (0600), `peers.json`, `accounts.json` (0600), `state.json`.

## Security

- The refresh token never leaves the host. Live tokens are hours long; standing tokens can be revoked on claude.ai.
- Only paired node ids connect; pairing secrets are single use and expire.
- Credentials at rest are 0600 files in the state dir and Claude Code's own file.
- Every message carries a generation; replays and stale messages are ignored.
- The host logs each follower connect and disconnect by node id and label.

## Tests

Unit: credentials parse and atomic write (live vs standing, field passthrough, refresh token never serialized), ticket round
trip and expiry, protocol framing, generation ordering. Integration (in process, relays disabled, loopback): pair, follow, add an
account, switch the host's account → the follower's file changes; host stops → follower keeps working and falls back to the
standing credential at live expiry; unpair → follower deletes credentials; a stranger's node id is refused.

## Decisions made while building (2026-11-28)

Where this document was silent, the build chose the simplest sound option:

- **Roles.** `agentferry host [<harness>…]` sets the harnesses this machine is the source for (`--none` clears). `agentferry
  pair` on a machine that is the source for nothing makes it the source for `claude`, so the quick start needs no `host` step.
  A follower follows every harness its source publishes except the ones it is itself a source for. A follower has one source;
  `follow` with a ticket from a different source is refused until `unpair`.
- **Pairing on the wire.** An unpaired node id gets a connection only while a ticket secret is outstanding, and only if its
  first message (within 10 s) is `Pair { proto, secret, label }` with a valid secret; anything else is closed without a reply.
  The source answers `Paired { label }`, both sides record each other, and that connection closes; the follower then opens
  its normal session with `Hello`. Outstanding secrets live in memory only: restarting the source's daemon voids unused
  tickets.
- **Ticket.** `af1` + lowercase RFC 4648 base32 (no padding) of JSON `{ addr: EndpointAddr, secret: 128-bit hex,
  expires_at: unix ms }`. Whitespace inside a pasted ticket is ignored.
- **Messages.** `Hello` carries per-harness maps: `last_generation { harness: u64 }` and `accounts_version { harness: u64 }`.
  `Selection { harness, generation, account_id, label, live: Option<{ expires_at, credential }> }`, where `credential` is the
  adapter's JSON (for claude, the `claudeAiOauth` subset below). `Accounts { harness, version, accounts }` always carries the
  whole set. Frames are a 4-byte big-endian length and JSON, at most 1 MiB.
- **Generations.** A source publishes `max(last + 1, now_ms)`, so generations keep increasing across restarts even if its
  state is lost. A follower applies only a generation greater than the last it applied, per harness.
- **Claude live credential.** A whitelist of `claudeAiOauth` fields: `accessToken`, `expiresAt`, `scopes`, `subscriptionType`,
  `subscriptionTypeSource`, `rateLimitTier`, `organizationUuid`, `accountUuid`. Unknown future fields stay on the source too.
  The follower replaces `claudeAiOauth` in its file and keeps the file's other top-level keys (its own `mcpOAuth`).
- **Standing accounts.** `account add` registers the token for the harness's current account on the source (`--account <id>`
  for another). A new token for the same account replaces the old one. Claude's expiry is `added_at + 365 days`; it is stored
  with the non-secret `subscriptionType`, `subscriptionTypeSource`, `rateLimitTier` and `organizationUuid` of the current
  login, and written with `scopes: ["user:inference"]`. `--token` only takes `-` (stdin): a token in argv lands in shell
  history.
- **Fallback.** A follower writes the live credential while it has more than `AGENTFERRY_LIVE_MARGIN_SECS` (300) left (or has
  no expiry), else the account's unexpired standing credential, else leaves the file and logs a warning. A standing credential
  removed on the source is removed from the file too. A follower re-checks every `AGENTFERRY_POLL_SECS` (5) and rewrites the
  file only when what it should hold changes.
- **Unpair.** From either side, the follower deletes what it wrote (claude: removes `claudeAiOauth`, and the file if nothing
  else is left; codex and file adapters: the file), the source's standing accounts and its followed state.
- **Liveness.** Each side pings every `AGENTFERRY_PING_SECS` (15) and drops a peer silent for three pings; a follower
  reconnects with backoff from 0.5 s to 30 s.
- **Control socket.** One JSON request per line (`{"cmd":"status"}`, `{"cmd":"pair","ttl_secs":600}`, …), one JSON response
  per line (`{"ok":true,"data":…}` or `{"ok":false,"error":"…"}`). Requests are never logged (`account_add` carries a token).
- **State files.** `state.json` holds the last published or applied live credential, so it is 0600 like the others.
- **Keychain.** Read with `security find-generic-password -s "Claude Code-credentials" -w` on every poll; macOS may ask once
  to let the `agentferry` binary read the item.
- **macOS followers** write `~/.claude/.credentials.json`, but Claude Code on macOS reads the Keychain, so a Mac is supported
  as a claude source, not yet as a claude follower.
- **Codex.** The follower writes `tokens.refresh_token: ""` (the field is expected) and `last_refresh` = now (so Codex does not
  try to refresh on its own). **Not verified against a running Codex**: that it re-reads `auth.json` per request and works
  with an empty refresh token. Until it is, treat codex following as experimental.
- **Generic file adapter.** `$AGENTFERRY_HOME/adapters.json` (`AGENTFERRY_ADAPTERS`): `{ "adapters": [ { name, path, account,
  label?, expires_at?, strip: [pointers], standing?: { template, hint? } } ] }`, JSON pointers throughout; the standing
  template is the whole file, with `{{token}}` and `{{account}}` substituted.
- **Hook.** `agentferry hook session-start` asks the daemon to wait up to 4 s for a fresh credential when this machine follows a
  source and its credential is stale; it never takes more than about 5 s, always exits 0, and prints one line (which Claude
  Code adds to the session's context) only if the credential is still stale.
- **Keepalive** (`AGENTFERRY_HOST_KEEPALIVE=1`; since 0.4.0 a forced refresh, see "Refresh on sync") runs `claude -p "Reply with OK."` at most every ten minutes once the live token
  is within twice the margin of expiry. Whether that makes Claude Code refresh is not verified.
- **Not built yet:** `follow --failover` (429-driven account switching), the MCP tool `agentferry_status`,
  a pi adapter. The "still to verify" item above (a setup-token written as the access token, and its narrower scope) is
  still open: it needs a real token, which the build did not use.

## Updates (0.2.0)

- **Releases.** A `v*` tag builds `x86_64`/`aarch64-unknown-linux-musl` (static, `cargo zigbuild`) and
  `aarch64`/`x86_64-apple-darwin` (macOS runners) into `agentferry-<target>.tar.gz`. The archive name carries no version,
  so `releases/latest/download/<name>` always works. `SHA256SUMS` is signed with minisign; the trusted comment
  `agentferry <tag> SHA256SUMS` is part of what is signed and binds the signature to the tag.
- **Key.** One minisign key, password protected. The secret key and password are GitHub Actions secrets and a 1Password item;
  the public key is a constant in `src/update.rs` and `install.sh`. Rotating it means a release whose binary carries the new
  key, signed with the old one.
- **Verification order.** Signature of `SHA256SUMS` (embedded key, trusted comment = tag), then the archive's SHA-256 against
  it, then the extracted binary's `--version` must equal the release's version. Anything else is refused and nothing is
  replaced.
- **Swap.** The new binary is written to a temp file in the executable's directory (same filesystem, so rename is atomic),
  the current one is hard-linked (or copied) to `agentferry.old`, and the new one renamed over the executable. A directory
  the user cannot write is reported and skipped, never an error for the daemon.
- **Linux target.** Every Linux build updates to the musl build of its architecture, whatever libc it was built for.
- **Restart.** After a swap the daemon shuts down cleanly and exits 75 when it runs under a service (`AGENTFERRY_SERVICE=1`,
  which `service install` puts in the unit, or systemd's `INVOCATION_ID`, or launchd's `XPC_SERVICE_NAME=agentferry`);
  launchd's `KeepAlive` and systemd's `Restart=always` start the new binary. In a terminal it re-execs itself. If
  `agentferry update` already replaced the binary, the daemon's next check sees the newer version on disk and restarts into
  it without downloading again.
- **Check schedule.** 5–60 s after start, then every `AGENTFERRY_UPDATE_INTERVAL` ± 10 %. State (latest known, last check,
  last error) is kept in `$AGENTFERRY_HOME/update.json` and shown by `status`.
- **Privacy.** Requests carry a generic browser user agent; `AGENTFERRY_GITHUB_TOKEN` is sent only to the API, and is left
  out of the service unit.

## Remote sign-in and herdr (0.3.0)

- **Why.** A follower sometimes needs a session of its own (a harness its source does not ferry, a first sign-in on a fresh
  VM), and it usually has no browser. The harness's own sign-in runs on the follower, so its credentials are made and
  stored there as usual; only the browser part moves to the source, which already has the user's browser and session.
- **Commands.** `claude auth login` (a full session, not `setup-token`, whose token is printed rather than stored) and
  `codex login`. Each runs in a pty (4000 columns, so a URL is never wrapped) in the daemon, not the CLI, so the plugin
  and herdr can start one without a terminal. The output is scanned for the first `https://` URL that is not on loopback
  (after removing escape sequences, so OSC 8 links count) and otherwise dropped: never logged, never sent.
- **Wire.** Capabilities are negotiated, so 0.2 peers are unaffected: a 0.3 follower's `Hello` lists `features:
  ["remote_auth"]` (a 0.2 source ignores the unknown field), and a 0.3 source answers `Features` only to a Hello that had
  features (a 0.2 follower never sees a message it does not know). New messages: `AuthRequest { login_id, harness, url,
  code_prompt }` (follower → source), `AuthOpened { forwarding }`, `AuthRefused { reason }`, `AuthCode { code }` (source →
  follower), `AuthDone { ok, message }` (follower → source), and `Forward { login_id }`, the first frame of a new
  bidirectional stream the source opens per TCP connection, after which the stream carries raw bytes both ways. Unknown
  message types now parse as `Unknown` and are ignored rather than ending a session.
- **Permission.** The source checks, per request, `AGENTFERRY_REMOTE_AUTH=1` or the follower's `remote_auth` flag in
  `peers.json` (`agentferry remote-auth allow|deny`). Refusals carry the reason and how to change it.
- **What the source opens.** `https` only, no userinfo, host in a fixed list (`claude.ai`, `claude.com`,
  `platform.claude.com`, `console.anthropic.com`, `auth.openai.com`) or `AGENTFERRY_REMOTE_AUTH_HOSTS`. The URL is one argv
  element to `open`/`xdg-open`, never a shell string. Status and logs show the site, never the URL.
- **Localhost callbacks.** The redirect port comes from the URL's `redirect_uri` query parameter, only for an `http`
  loopback host and a port ≥ 1024. The source binds 127.0.0.1:port (must succeed, or the request is refused) and
  [::1]:port (best effort; browsers may resolve `localhost` to ::1) before opening the browser. The follower connects to
  127.0.0.1 then ::1 at the port its own sign-in parsed, and only for its current sign-in id, so a source cannot reach any
  other local port. Listeners close when the sign-in ends.
- **Codes.** `agentferry login-code` on the source sends `AuthCode` to the follower whose sign-in it serves; the follower
  types it and Enter into the pty. A sign-in opened from a link (`login --url`) has no pty, says `code_prompt: false`, and
  the user pastes the code where the link was printed. `AuthCode` wraps the code in a type whose `Debug` is redacted.
- **Lifetime.** One sign-in at a time on each side. It ends when the harness exits (`done` on exit 0), on cancel, on
  refusal, when the session drops, or after 10 minutes; when the source ends it (timeout, cancel) it sends `AuthRefused`
  so the follower stops its harness too. A follower refuses to sign in a harness it follows (the next Selection would
  overwrite it) unless `--force`, and a source for the harness signs in directly.
- **Status.** `status` gains `login` (this machine's sign-in), `remote_login` (one served here), `remote_auth`, each
  follower's `remote_auth`, `keepalive { enabled, last_run_at, last_result, runs }`, and per harness `fresh` and
  `time_left_secs`. All are `#[serde(default)]`, so a 0.3 CLI reads a 0.2 daemon's status. `status --badge <harness>` prints
  `<state>\t<label · time left>\t<warning>` (ok, offline, stale, none, unpaired) for shell scripts without a JSON parser.
  `status --wait <secs>` is a long poll on the control socket (`WaitStatus`): the daemon bumps a revision whenever
  something status shows changes, and answers on the next bump or at the timeout.
- **Keepalive.** Unchanged in behavior (`claude -p "Reply with OK."` once the live token is within twice the margin, at
  most every 10 minutes), now a pure `keepalive_due()` with a unit test and an end-to-end test against a fake `claude`, and
  its state is in `status`.
- **herdr.** The plugin is POSIX sh calling `agentferry` and `$HERDR_BIN_PATH`; JSON is parsed by hidden `agentferry
  herdr …` helpers (`agent-panes`, `machines`, `event-pane`, `auth-error`), so the scripts need no `jq`. Checked against a
  herdr 0.9.5 server: the manifest links without warnings, events `pane.agent_detected` and `pane.agent_status_changed`
  reach the hook with `{"event": …, "data": {pane_id, agent, agent_status}}`, actions get `focused_pane_*` in their
  context, `pane report-metadata` needs `--source` (the plugin uses `agentferry`), tokens and state labels set and clear as
  expected, and popups open. Pane tokens show only where the user's sidebar layout includes `$auth`; state labels only
  through `state_text`. herdr has no timer for plugins and calls startup hooks one-shot, so the refresher is a startup hook
  that runs until the server is gone (one per server, a pid file in the plugin state dir) and spends its time blocked in
  `status --wait`. herdr has no "run a command on a saved machine" API (`--machine` forwards API calls, not commands), so
  `pair-machine` uses the saved SSH target with `ssh -o BatchMode=yes` and falls back to printing the command.


## Refresh on sync (0.4.0)

- **Why.** A follower gets whatever access token the source holds; one that is hours old leaves the follower little time
  before it must fall back to a standing credential. The source's Claude Code should refresh when a follower syncs, so
  followers get the longest-lived token.
- **Claude Code stays the only refresher.** agentferry never extracts, uses or sends the refresh token (it checks only
  that one is present). It makes Claude Code refresh the way it does at expiry: it marks the stored token expired and
  runs Claude Code.
- **Mechanism** (`src/refresh.rs`, the store in `src/credstore.rs`). Read the store's raw text (`CredentialStore`: the
  Keychain item through `security`, or the credentials file); find the byte span of `claudeAiOauth.expiresAt` with a
  small scanner (a duplicate key refuses) and replace only those bytes with `now - 1h`; check that the result parses to
  the original with only that value changed. Record `refresh_pending { marker, original expiresAt text, hash of the
  access token }` in `state.json`, then write the marked text only if the store still holds what was read. Run
  `claude -p "Reply with OK."` (`AGENTFERRY_CLAUDE_BIN`, stdin/stdout/stderr null, killed after
  `AGENTFERRY_REFRESH_TIMEOUT`). Re-read: success if the access token changed and `expiresAt` is later than before and in
  the future; then publish at once. Otherwise, if the store still holds the same token with the marker, write the
  original `expiresAt` text back into the store as it is now (so a file left untouched is byte-identical, and anything
  else Claude Code changed stays); if the token changed but its expiry did not move forward, or the token is another one,
  leave it. At start, a `refresh_pending` left by a stopped daemon is undone the same way.
- **The Keychain write** (since 0.4.1). Natively: `SecItemUpdate` on the generic password found by service and account
  (attributes only, which needs no access; exactly one item, else refused), with only `kSecValueData` in the attributes
  to change. That replaces the data of the same item, so its label, comment, creator and access list (and partition
  list) stay as they are; the default access list Claude Code's `security`-made item has lets any application encrypt
  (write) it, so no prompt either. There is no size limit and the data is never on a command line. If the update finds
  no item, the write is refused: agentferry never deletes and recreates it (a new item would get a new access list, and
  Claude Code could lose access or be prompted). Every native call runs with Keychain user interaction off, so a call
  that would prompt fails instead of blocking the daemon. Reads try the native call too, which an item made by
  `security` refuses (only `security` may decrypt it unasked), so they go through `security find-generic-password -w`.
  When the native update is unavailable (`AGENTFERRY_KEYCHAIN_NATIVE=0`, a fake `security` in tests, another failure),
  the 0.4.0 CLI path below is the fallback, with its size guard. Checked against a throwaway keychain file with a
  payload over 36 KB, the access list compared before and after (an ignored test, `keychain_round_trip`).
- **The Keychain write through `security`.** One line on the stdin of `security -i` (never argv, where other processes of the user could
  read it): `add-generic-password -U -a <acct> -s "Claude Code-credentials" -l <label> -X <hex of the JSON>`. The account
  and label are read from the item first (`security find-generic-password -s <service>`, attributes only); `-U` updates
  the item in place and keeps its other attributes and access list, but resets the label unless given. `security -i`
  reads lines of at most 4096 bytes, so an item whose hex does not fit is passed quoted with `-w "<json>"` (backslash
  escapes; no line breaks allowed); if that does not fit either the refresh is refused before anything is changed.
  `security`'s output is discarded (it echoes a failed line, data included). The write is read back and compared.
  Checked against the real `security` on a throwaway keychain file (an ignored test, `keychain_round_trip`).
- **Never published marked.** While a refresh runs, the source does not publish that harness, and a poll that overlapped
  its start (an epoch counter) discards what it read.
- **Triggers.** A follower connects (`follower <label> connected`) and the token is due; `agentferry refresh [--force]`
  here (`requested here`, always allowed) or on a follower (`RefreshRequest` → `requested by <label>`, honoured only with
  `AGENTFERRY_REFRESH_ON_SYNC` on, default on); the keepalive (`AGENTFERRY_HOST_KEEPALIVE=1` and refresh on sync on),
  checked at every poll. With refresh on sync off, the keepalive keeps its 0.3 behavior. With it on, when the last forced
  refresh failed for a reason other than someone else changing the credentials meanwhile (`changed_elsewhere`), the 0.3
  keepalive runs as well (`claude -p` near expiry, at most every ten minutes), so the token never lacks a way to renew;
  `status` shows it as the fallback keepalive.
- **Guard rails** (`decide()`). One at a time, forced or not. Unless `--force`: due only with less than
  `AGENTFERRY_REFRESH_MIN_LEFT` (4h) left or more than half the token's life used, and not within
  `AGENTFERRY_REFRESH_COOLDOWN` (30m) of the last attempt. The issue time is known when agentferry's own refresh produced
  the token, or when it saw the token replace another; otherwise only the minimum applies (for Claude's 8-hour tokens the
  two coincide). Attempts that change nothing (not due, cooldown, busy) are answered, not recorded.
- **Protocol.** Feature `refresh` (both sides list it); `RefreshRequest { request_id, harness, force }` follower →
  source; `RefreshResult { request_id, report }` back, where `report` is `{ ok, ran, message, expires_at,
  previous_expires_at, source }`. The fresh token follows as the usual `Selection`; `agentferry refresh` on a follower
  waits (up to 10 s) until it is written there.
- **Status.** `refresh { on_sync, running, min_left_secs, cooldown_secs, last { at, trigger, ok, message, expires_at,
  previous_expires_at, attempts } }`, `last` persisted in `state.json`.
- **Open.** That `claude -p` with a past `expiresAt` makes Claude Code refresh is how its expiry handling works but was
  not observed against the real Claude Code in the build; the result check and restore make a miss harmless. Running
  Claude Code sessions on the source may notice the marked expiry during the run and refresh themselves; that is the same
  situation as a natural expiry, which Claude Code handles among its own processes.
