#!/bin/sh
# The pair-machine popup: this machine becomes the source (`agentferry pair`) and a saved herdr machine follows it
# (`agentferry follow <ticket>` there, over SSH to the machine's saved target). herdr has no API to run a one-off command
# on a saved machine, so this uses ssh directly (BatchMode, so it never prompts); when that fails it prints the command to
# run there. AGENTFERRY_HERDR_PAIR_SSH=0 (in the plugin's agentferry.env) always just prints it.
set -u
# shellcheck source=herdr/bin/common.sh
. "$(dirname "$0")/common.sh"

machines=$(hd machine list --json 2>/dev/null </dev/null | af herdr machines 2>/dev/null)
if [ -z "$machines" ]; then
  echo "No saved herdr machines. Add one with \`herdr machine add <ssh target>\`, or pair by hand:"
  echo "run \`agentferry pair\` here and the \`agentferry follow …\` line it prints on the other machine."
  pause
  exit 0
fi

echo "Pair a saved machine with this one (this machine becomes its agentferry source)."
echo
n=0
default=
while IFS="$TAB" read -r _id label target enabled selected; do
  n=$((n + 1))
  note=
  [ "$enabled" = false ] && note=" (disabled)"
  [ "$selected" = true ] && note="$note (selected)" && default=$n
  echo "  $n) $label  [$target]$note"
done <<EOF2
$machines
EOF2
echo
if [ -n "$default" ]; then
  printf 'Which machine? [1-%s, Enter for %s, q to cancel] ' "$n" "$default"
else
  printf 'Which machine? [1-%s, Enter to cancel] ' "$n"
fi
read -r pick || pick=q
[ -z "$pick" ] && pick=${default:-q}
case $pick in
  '' | *[!0-9]*) echo "Cancelled."; exit 0 ;;
esac
row=$(printf '%s\n' "$machines" | sed -n "${pick}p")
if [ -z "$row" ]; then
  echo "No machine $pick."
  pause
  exit 1
fi
label=$(printf '%s' "$row" | cut -f2)
target=$(printf '%s' "$row" | cut -f3)

if ! line=$(af pair 2>/dev/null </dev/null); then
  echo "\`agentferry pair\` failed here: is the daemon running? (\`agentferry status\`)"
  pause
  exit 1
fi
ticket=${line#agentferry follow }
case $ticket in
  af1*) ;;
  *) echo "Unexpected output from \`agentferry pair\`."; pause; exit 1 ;;
esac
case $ticket in
  *[!a-z0-9]*) echo "Unexpected ticket format."; pause; exit 1 ;;
esac

echo
echo "On $label ($target): agentferry follow <ticket>"
if [ "${AGENTFERRY_HERDR_PAIR_SSH:-1}" != 0 ] &&
  ssh -o BatchMode=yes -o ConnectTimeout=10 "$target" \
    "sh -lc 'if command -v agentferry >/dev/null 2>&1; then agentferry follow $ticket; else \"\$HOME/.local/bin/agentferry\" follow $ticket; fi'" </dev/null; then
  echo
  echo "$label now follows this machine. \`agentferry status\` here shows it as a follower."
else
  echo
  echo "Could not run it over SSH. On $label, run (works once, within 10 minutes):"
  echo
  echo "  agentferry follow $ticket"
  echo
  echo "(agentferry must be installed and its daemon running there: \`agentferry service install\`.)"
fi
pause
