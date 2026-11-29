#!/bin/sh
# Link handler for sign-in URLs (Ctrl-click). On a follower the page opens in the source's browser and its localhost
# callback is forwarded back here (`agentferry login --url`); on any other machine it opens in this machine's browser.
set -u
# shellcheck source=herdr/bin/common.sh
. "$(dirname "$0")/common.sh"
url=${HERDR_PLUGIN_CLICKED_URL:-}
if [ -z "$url" ]; then
  hd notification show "agentferry: no link" --body "Ctrl-click a sign-in link to open it." >/dev/null 2>&1
  exit 1
fi
if out=$(af login --url "$url" --no-wait 2>&1); then
  hd notification show "Sign-in page sent to your source" \
    --body "Approve it in the browser there. If the page shows a code, paste it into this pane." >/dev/null 2>&1
elif open_locally "$url"; then
  :
else
  hd notification show "agentferry could not open the link" --body "$out" >/dev/null 2>&1
  exit 1
fi
