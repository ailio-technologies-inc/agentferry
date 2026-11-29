#!/bin/sh
# The refresh action: `agentferry refresh` (Claude Code on the source refreshes its token, so this machine and every
# follower get the longest-lived one; on a follower it asks the source), then the badges are redrawn. The result is a
# notification. Set AGENTFERRY_HERDR_REFRESH_FORCE=1 in agentferry.env to pass --force (skip the due and cooldown checks).
set -u
# shellcheck source=herdr/bin/common.sh
. "$(dirname "$0")/common.sh"
force=
[ "${AGENTFERRY_HERDR_REFRESH_FORCE:-0}" = 1 ] && force=--force
if out=$(af refresh $force 2>&1 </dev/null); then
  title="agentferry: token refreshed"
  case $out in *"not needed"*) title="agentferry: no refresh needed" ;; esac
else
  title="agentferry: refresh failed"
fi
hd notification show "$title" --body "$(printf '%s' "$out" | sed 's/^agentferry: //' | head -c 300)" >/dev/null 2>&1
sh "$(dirname "$0")/badges.sh" all
