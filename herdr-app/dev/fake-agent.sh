#!/bin/sh
# A pretend Claude Code for the sandbox: reports "working" over OSC 7501 (the Program Status Protocol), and after a few
# seconds prints Claude Code's sign-in error and reports "blocked", so the mod's sign-in notification can be seen.
#   fake-agent.sh [seconds] [ok]   ok: stop without the error (no notification expected)
state() { printf '\033]7501;state=%s:app=claude-code\033\\' "$1"; }
state working
echo "✻ Working on the task…"
sleep "${1:-6}"
if [ "${2:-}" = ok ]; then
  echo "Done."
  state idle
else
  echo 'API Error: 401 {"type":"error","error":{"type":"authentication_error","message":"OAuth token has expired."}} · Please run /login'
  state blocked
fi
exec sleep 3600
