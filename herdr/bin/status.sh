#!/bin/sh
# The status popup: `agentferry status`.
set -u
# shellcheck source=herdr/bin/common.sh
. "$(dirname "$0")/common.sh"
if ! af status; then
  echo
  echo "Start the daemon with \`agentferry service install\` (or \`agentferry daemon\` in a terminal)."
fi
pause
