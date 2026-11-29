#!/bin/sh
# Opens one of the plugin's popups: open.sh status | pair | login. For login, the harness is the agent in the pane the
# action was invoked on (claude or codex; claude when it is neither).
set -u
# shellcheck source=herdr/bin/common.sh
. "$(dirname "$0")/common.sh"
entry=$1
set -- --plugin "${HERDR_PLUGIN_ID:-ailio.agentferry}" --entrypoint "$entry" --placement popup
if [ "$entry" = login ]; then
  agent=$(af herdr event-pane 2>/dev/null | cut -f2)
  case $agent in
    codex) harness=codex ;;
    *) harness=claude ;;
  esac
  set -- "$@" --env "AGENTFERRY_HARNESS=$harness"
fi
if ! out=$("$HERDR" plugin pane open "$@" 2>&1); then
  case $out in
    *ui_busy*) hd notification show "agentferry" --body "Close the open popup or dialog first." >/dev/null 2>&1 ;;
    *) hd notification show "agentferry could not open its popup" --body "$out" >/dev/null 2>&1 ;;
  esac
  exit 1
fi
