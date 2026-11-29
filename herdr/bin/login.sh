#!/bin/sh
# The login popup: `agentferry login <harness>` on this machine (a follower). The sign-in page opens in the browser on
# the source; a localhost callback comes back by itself, a code is pasted there with `agentferry login-code`.
set -u
# shellcheck source=herdr/bin/common.sh
. "$(dirname "$0")/common.sh"
harness=${AGENTFERRY_HARNESS:-claude}
echo "agentferry login $harness"
echo
af login "$harness" || true
pause
