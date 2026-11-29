# Sourced by every script of the agentferry herdr plugin. POSIX sh.
# Settings: $HERDR_PLUGIN_CONFIG_DIR/agentferry.env (shell assignments), for example
#   AGENTFERRY_BIN=/opt/agentferry/bin/agentferry   # when it is not on PATH or in ~/.local/bin
#   AGENTFERRY_HERDR_WATCH=0                         # no background badge refresh (event hooks still update them)
#   AGENTFERRY_HERDR_PAIR_SSH=0                      # pair-machine only prints the follow command, never runs ssh
if [ -n "${HERDR_PLUGIN_CONFIG_DIR:-}" ] && [ -f "$HERDR_PLUGIN_CONFIG_DIR/agentferry.env" ]; then
  # shellcheck disable=SC1091
  . "$HERDR_PLUGIN_CONFIG_DIR/agentferry.env"
fi
HERDR=${HERDR_BIN_PATH:-herdr}
if [ -z "${AGENTFERRY_BIN:-}" ]; then
  if command -v agentferry >/dev/null 2>&1; then
    AGENTFERRY_BIN=agentferry
  elif [ -x "$HOME/.local/bin/agentferry" ]; then
    AGENTFERRY_BIN=$HOME/.local/bin/agentferry
  elif [ -x "$HOME/.cargo/bin/agentferry" ]; then
    AGENTFERRY_BIN=$HOME/.cargo/bin/agentferry
  else
    AGENTFERRY_BIN=agentferry
  fi
fi
STATE_DIR=${HERDR_PLUGIN_STATE_DIR:-${TMPDIR:-/tmp}/agentferry-herdr-$(id -u)}
mkdir -p "$STATE_DIR" 2>/dev/null
# shellcheck disable=SC2034 # used by the scripts that source this
TAB=$(printf '\t')

af() { "$AGENTFERRY_BIN" "$@"; }
hd() { "$HERDR" "$@"; }

# Waits for Enter, so a popup stays open until it has been read.
pause() {
  printf '\nPress Enter to close. '
  read -r _ || true
}

# Opens a URL in this machine's browser.
open_locally() {
  if command -v open >/dev/null 2>&1 && [ "$(uname -s)" = Darwin ]; then
    open "$1"
  elif command -v xdg-open >/dev/null 2>&1; then
    xdg-open "$1"
  else
    return 1
  fi
}
