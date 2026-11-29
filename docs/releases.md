# Updates and releases

## How an installed copy updates itself

The daemon checks GitHub releases at start (after a few seconds) and every `AGENTFERRY_UPDATE_INTERVAL` (6 hours, give
or take a tenth); `agentferry update` does the same by hand, and `agentferry update --check` only says whether there is a
newer release.

1. It reads the latest release from the GitHub API (`/releases/latest`; with `AGENTFERRY_UPDATE_CHANNEL=prerelease`, the
   newest release including prereleases) and picks `agentferry-<target>.tar.gz` for this machine.
2. It downloads `SHA256SUMS` and `SHA256SUMS.minisig` and checks the signature against the minisign public key built into
   agentferry, including that the signed trusted comment names this release's tag (so an older release cannot be passed
   off as a newer one). Then it checks the archive's SHA-256 against `SHA256SUMS`. A release with no signature, a bad
   signature or a mismatched checksum is refused.
3. Only a newer version is installed. `agentferry update --version 0.1.0` installs exactly that one, older or not.
4. It writes the new binary next to the current one, runs its `--version`, keeps the current binary as `agentferry.old`
   in the same directory, and renames the new one over it. To roll back: `mv agentferry.old agentferry` there.
5. The daemon then exits with status 75, and its service starts it again on the new binary: the launchd agent has
   `KeepAlive`, the systemd unit `Restart=always` (and treats 75 as a clean exit). A daemon running in a terminal re-executes
   itself instead.

Homebrew installations update with `brew upgrade agentferry`. `brew services start agentferry` runs the daemon with
`AGENTFERRY_AUTO_UPDATE=0`, keeping version changes under Homebrew's control.

A binary in a directory this user cannot write (installed by root, or by a package manager) is not touched: the daemon
reports it in its log and in `agentferry status` and carries on. A cargo-installed binary in `~/.cargo/bin` is updated like
any other. `AGENTFERRY_AUTO_UPDATE=0` turns the daemon's check off (the Docker image sets it: a container updates with its
image). The check sends a generic browser user agent and nothing about the machine; `AGENTFERRY_GITHUB_TOKEN` is used only
to raise GitHub's rate limit.

## Cutting a release

Pushing a tag `v<version>` (matching `Cargo.toml`) runs `.github/workflows/release.yml`: it builds the four targets
(`cargo zigbuild` for the static Linux musl builds, native macOS runners for darwin), archives each as
`agentferry-<target>.tar.gz`, writes `SHA256SUMS`, signs it with minisign (trusted comment `agentferry <tag> SHA256SUMS`),
checks the signature against the public key in `src/update.rs`, and publishes the GitHub release. A tag with a `-`
(`v0.3.0-rc.1`) is published as a prerelease. Run by hand (Actions → release → Run workflow) it only builds.

After publishing, update `Formula/agentferry.rb` in `ailio-technologies-inc/homebrew-tap`: all four release URLs and
their checksums from the new release's signed `SHA256SUMS`. Run `brew style`, strict `brew audit`, `brew livecheck`,
`brew fetch`, `brew install` and `brew test` before pushing the tap. The formula deliberately has no explicit `version`:
Homebrew reads it from the static release URLs.

## The signing key

The signing key's secret half lives in the repository's Actions secrets (`MINISIGN_SECRET_KEY`, `MINISIGN_PASSWORD`) and in
1Password, never in the repository. The public key, key id `E92253EAE4B70884`:

```text
RWSECLfk6lMi6SK/3wZx91fBlS5s+Kvu9A8AWgOUma/IqtrGoN4EARfp
```

To check a download by hand: `minisign -Vm SHA256SUMS -P <that key>`, then `sha256sum -c --ignore-missing SHA256SUMS`.
