#!/bin/sh
# Auth badges on Claude Code and Codex panes: the pane token `auth` ("you@example.com · 3h 58m", or "! … · source
# offline" when the credential is stale or the source is offline) and, in that case, a warning state label. When an agent
# stops on a sign-in error, a notification offers `agentferry login`.
#   badges.sh event   the pane in $HERDR_PLUGIN_EVENT_JSON (event hooks)
#   badges.sh all     every Claude Code and Codex pane
#   badges.sh watch   keep them current (startup hook): wakes when the daemon reports a change (its control socket, a
#                     long poll), at least once a minute, and exits when the herdr server is gone
set -u
# shellcheck source=herdr/bin/common.sh
. "$(dirname "$0")/common.sh"
SOURCE=agentferry
TTL_MS=900000 # a badge nobody refreshes disappears after 15 minutes

safe() { printf '%s' "$1" | tr -c 'A-Za-z0-9_.-' '_'; }

# report <pane> <harness>
report() {
  pane=$1
  harness=$2
  line=$(af status --badge "$harness" 2>/dev/null </dev/null) ||
    line="down${TAB}${TAB}agentferry is not running"
  state=${line%%"$TAB"*}
  rest=${line#*"$TAB"}
  token=${rest%%"$TAB"*}
  warning=${rest#*"$TAB"}
  mark="$STATE_DIR/warned-$(safe "$pane")"
  case $state in
    none | unpaired)
      hd pane report-metadata "$pane" --source "$SOURCE" --clear-token auth >/dev/null 2>&1
      unwarn "$pane" "$harness" "$mark"
      return
      ;;
  esac
  if [ -n "$warning" ]; then
    text="! $warning"
    [ -n "$token" ] && text="! $token · $warning"
    hd pane report-metadata "$pane" --source "$SOURCE" --agent "$harness" \
      --token "auth=$text" \
      --state-label "idle=$warning" --state-label "working=$warning" --state-label "blocked=$warning" \
      --ttl-ms "$TTL_MS" >/dev/null 2>&1
    : >"$mark"
  else
    hd pane report-metadata "$pane" --source "$SOURCE" --token "auth=$token" --ttl-ms "$TTL_MS" >/dev/null 2>&1
    unwarn "$pane" "$harness" "$mark"
  fi
}

# Clears the warning labels this plugin set on a pane (and only if it set them).
unwarn() {
  if [ -f "$3" ]; then
    hd pane report-metadata "$1" --source "$SOURCE" --agent "$2" --clear-state-labels >/dev/null 2>&1
    rm -f "$3"
  fi
}

all() {
  hd agent list 2>/dev/null </dev/null | af herdr agent-panes 2>/dev/null |
    while IFS="$TAB" read -r pane harness; do
      [ -n "$pane" ] && report "$pane" "$harness"
    done
}

# notify_if_signed_out <pane> <harness>: an agent that stopped on a sign-in error gets one notification per 10 minutes.
notify_if_signed_out() {
  pane=$1
  harness=$2
  hd pane read "$pane" --source recent --lines 60 2>/dev/null </dev/null | af herdr auth-error || return 0
  stamp="$STATE_DIR/notified-$(safe "$pane")"
  if [ -f "$stamp" ] && [ -n "$(find "$stamp" -mmin -10 2>/dev/null)" ]; then
    return 0
  fi
  : >"$stamp"
  case $harness in codex) name=Codex ;; *) name="Claude Code" ;; esac
  hd notification show "$name needs to sign in ($pane)" \
    --body "Run \`agentferry login $harness\` here, or the \"agentferry: sign in here\" action: the page opens in your main machine's browser." \
    --sound request >/dev/null 2>&1
}

case ${1:-all} in
  event)
    ev=$(af herdr event-pane 2>/dev/null </dev/null) || ev=
    pane=$(printf '%s' "$ev" | cut -f1)
    agent=$(printf '%s' "$ev" | cut -f2)
    status=$(printf '%s' "$ev" | cut -f3)
    case $agent in
      claude | codex)
        report "$pane" "$agent"
        case $status in idle | done | blocked) notify_if_signed_out "$pane" "$agent" ;; esac
        ;;
      *) [ -z "$pane" ] && all ;;
    esac
    ;;
  all) all ;;
  watch)
    [ "${AGENTFERRY_HERDR_WATCH:-1}" = 0 ] && exit 0
    lock="$STATE_DIR/watch.pid"
    if [ -f "$lock" ] && kill -0 "$(cat "$lock" 2>/dev/null)" 2>/dev/null; then
      exit 0 # one watcher per server
    fi
    echo $$ >"$lock"
    trap 'rm -f "$lock"' EXIT
    trap 'exit 0' INT TERM HUP
    while hd status server 2>/dev/null </dev/null | grep -q '^status: running'; do
      all
      # Returns as soon as a credential, a connection or a sign-in changes; else after 60 s.
      af status --wait 60 --json >/dev/null 2>&1 </dev/null || sleep 60
    done
    ;;
  *)
    echo "usage: badges.sh event|all|watch" >&2
    exit 2
    ;;
esac
