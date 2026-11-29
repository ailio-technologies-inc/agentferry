#!/bin/sh
# A Herdr app window of its own for developing the agentferry mod: its own HOME, app home and herdr-core session, so it
# never sees or changes your spaces, terminals, machines or logins. Modeled on digitaltracer/herdr-plugins'
# scripts/preview.mjs.
#
#   dev/sandbox.sh up [--real]   prepare, copy the mod in, start the window (hidden at once). Without --real the window's
#                                PATH has dev/fake-bin first, so `agentferry` is the fake (fixtures, no network, no
#                                pairing); --real uses your agentferry, read-only unless you click an action.
#   dev/sandbox.sh remote        add a second "machine", fakebox: another sandbox core reached with `sh -c`, whose
#                                agentferry is the fake follower
#   dev/sandbox.sh check         herdr-app check on the mod (no window needed)
#   dev/sandbox.sh status|ls     herdr-app status / ls in the sandbox window
#   dev/sandbox.sh do <cmd> [json]   a command in the sandbox window (`do mod.open '{"name":"agentferry"}'`)
#   dev/sandbox.sh shot [file]   save the sandbox window as a PNG
#   dev/sandbox.sh state <name>  switch the fake to a fixture state (dev/fake-bin/states/<name>.json)
#   dev/sandbox.sh install [--layout] run install.mjs against the sandbox (--watch: copy on every save)
#   dev/sandbox.sh env           print the sandbox environment (for running hc or herdr-app by hand)
#   dev/sandbox.sh down          quit the window, stop the sandbox cores (never yours: their ids are checked), delete it
#
# AF_SANDBOX picks the folder (default $TMPDIR/af-sbx: macOS allows sockets of at most ~103 bytes).
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
MOD=$(cd "$HERE/.." && pwd)/mods/agentferry
SBX=${AF_SANDBOX:-${TMPDIR:-/tmp}/af-sbx}
SBX=${SBX%/}
H=$SBX/h
APP=$H/.config/herdr-app
RH=$SBX/r # fakebox's home

real_hc=$(command -v hc || echo "$HOME/.local/bin/hc")
real_app=$(command -v herdr-app || echo "$HOME/.local/bin/herdr-app")

# sbx <home> <session> <cmd...>: run with only the sandbox's environment (none of HC_TERMINAL_ID, HC_SCOPE, your PATH).
sbx_in() {
  home=$1 session=$2
  shift 2
  path="$home/.local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
  [ -f "$SBX/real" ] || path="$HERE/fake-bin:$path"
  real_home=
  if [ -f "$SBX/real" ]; then
    path="$path:$(dirname "$(command -v agentferry 2>/dev/null || echo "$HOME/.local/bin/agentferry")")"
    # Your daemon's control socket, read-only use (status); only an action you click changes anything.
    real_home="AGENTFERRY_HOME=${AGENTFERRY_HOME:-$HOME/.config/agentferry}"
  fi
  # shellcheck disable=SC2086 # $real_home is empty or one assignment
  env -i PATH="$path" HOME="$home" SHELL=/bin/sh LANG=en_US.UTF-8 TERM=xterm-256color \
    HC_SESSION="$session" HC_LAUNCHD_DIRECT=1 HC_INSTALL_DIR="$home/.local/bin" \
    XDG_CONFIG_HOME="$home/.config" XDG_STATE_HOME="$home/.local/state" XDG_DATA_HOME="$home/.local/share" \
    XDG_CACHE_HOME="$home/.cache" HERDR_APP_HOME="$home/.config/herdr-app" DO_NOT_TRACK=1 HERDR_TELEMETRY=0 \
    AF_FAKE_DIR="$SBX/fake-$session" $real_home "$@"
}
sbx() { sbx_in "$H" afs "$@"; }
rsbx() { sbx_in "$RH" afr "$@"; }

core_id() { "$@" hc server status --json 2>/dev/null | sed -n 's/.*"core":{"id":"\([0-9a-f]*\)".*/\1/p'; }

prepare_home() {
  home=$1 session=$2
  mkdir -p "$home/.local/bin" "$home/.config/herdr-core" "$home/.config/herdr-app" "$SBX/fake-$session"
  ln -sf "$real_hc" "$home/.local/bin/hc"
  ln -sf "$real_hc" "$home/.local/bin/herdr-core"
  ln -sf "$real_app" "$home/.local/bin/herdr-app"
  # A short socket: the default under the fake HOME is too long for macOS.
  printf 'socket = "%s"\nnotes = false\n' "$SBX/$session.sock" >"$home/.config/herdr-core/config.toml"
}

up() {
  [ "${1:-}" = --real ] && { mkdir -p "$SBX"; : >"$SBX/real"; }
  prepare_home "$H" afs
  cp "$HERE/fake-bin/states/source.json" "$SBX/fake-afs/state.json" 2>/dev/null || true
  mkdir -p "$APP/mods"
  rm -rf "$APP/mods/agentferry"
  cp -R "$MOD" "$APP/mods/agentferry" && : >"$APP/mods/agentferry/.agentferry-managed"
  version=$("$real_app" --version | awk '{print $NF}')
  printf '{ "core": "%s", "telemetry": false, "sounds": { "enabled": false }, "appearance": "dark" }\n' "$real_hc" >"$APP/settings.json"
  printf '{ "state": "windowed", "bounds": [60, 60, 1280, 800] }\n' >"$APP/window.json"
  [ -f "$APP/shared.json" ] || printf '{ "frame.welcomed": "finished" }\n' >"$APP/shared.json"
  printf '{ "last_run": "%s", "presented": ["%s"] }\n' "$version" "$version" >"$APP/update-notes.json"
  mine=$(core_id env)
  theirs=$(core_id sbx)
  if [ -z "$theirs" ] || [ "$theirs" = "$mine" ]; then
    echo "sandbox core did not start apart from yours (mine=$mine sandbox=$theirs); stopping" >&2
    exit 1
  fi
  if sbx herdr-app status >/dev/null 2>&1; then
    echo "sandbox window already running"
    return
  fi
  sbx sh -c 'nohup herdr-app >"$1" 2>&1 &' _ "$SBX/app.log"
  i=0
  until sbx herdr-app status >/dev/null 2>&1; do
    i=$((i + 1))
    [ $i -gt 60 ] && { echo "the sandbox window did not start; see $SBX/app.log" >&2; exit 1; }
    sleep 0.5
  done
  # Out of your way at once: herdr-app shot still captures a hidden window.
  sbx herdr-app do app.hide >/dev/null 2>&1 || true
  echo "sandbox window up: core $theirs (yours: $mine), home $H"
}

remote() {
  prepare_home "$RH" afr
  cp "$HERE/fake-bin/states/follower.json" "$SBX/fake-afr/state.json" 2>/dev/null || true
  # fakebox: herdr-core reaches it with `sh -c '<line>'` in fakebox's environment, like ssh would.
  via="env -i PATH=$RH/.local/bin:$HERE/fake-bin:/usr/bin:/bin HOME=$RH HC_SESSION=afr HC_LAUNCHD_DIRECT=1 XDG_CONFIG_HOME=$RH/.config XDG_STATE_HOME=$RH/.local/state XDG_DATA_HOME=$RH/.local/share AF_FAKE_DIR=$SBX/fake-afr sh -c"
  sbx hc machine add --via "$via" --name fakebox
}

down() {
  mine=$(core_id env)
  sbx herdr-app do app.quit >/dev/null 2>&1 || true
  sleep 1.5
  for who in sbx rsbx; do
    id=$(core_id $who)
    if [ -n "$id" ] && [ "$id" != "$mine" ]; then
      $who hc server stop >/dev/null 2>&1 || true
    elif [ -n "$id" ]; then
      echo "refusing to stop core $id: it is yours" >&2
    fi
  done
  rm -rf "$SBX"
  echo "sandbox removed"
}

cmd=${1:-}
[ $# -gt 0 ] && shift
case $cmd in
  up) up "$@" ;;
  remote) remote ;;
  check) prepare_home "$H" afs; sbx herdr-app check "$MOD" ;;
  status) sbx herdr-app status ;;
  ls) sbx herdr-app ls ;;
  do) sbx herdr-app do "$@" ;;
  shot) sbx herdr-app shot "${1:-$SBX/shot.png}" ;;
  state) cp "$HERE/fake-bin/states/$1.json" "$SBX/fake-afs/state.json" && echo "fake source now: $1" ;;
  rstate) cp "$HERE/fake-bin/states/$1.json" "$SBX/fake-afr/state.json" && echo "fake follower now: $1" ;;
  install) sbx "$(node -p process.execPath)" "$HERE/../install.mjs" "$@" ;;
  env) sbx env ;;
  hc) sbx hc "$@" ;;
  down) down ;;
  *) sed -n '2,20p' "$0" >&2; exit 2 ;;
esac
