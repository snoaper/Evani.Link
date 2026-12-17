#!/bin/sh
# Finder Quick Action "Paste from another PC" (shared keyboard and mouse, Premium).
#
# Saves the newest copy made on any paired computer into the folder picked in
# Finder (or the folder of the picked file). Used as the body of an Automator
# Quick Action: "Workflow receives current files or folders in Finder", one
# "Run Shell Script" action, shell /bin/sh, pass input "as arguments", with:
#
#   "/Applications/Evani.Link.app/Contents/MacOS/paste-from-quick-action.sh" "$@"
#
# Not tried on a real Mac yet (see README.md).
set -u
CLI="$(dirname "$0")/evani-link"
[ -x "$CLI" ] || CLI="/Applications/Evani.Link.app/Contents/MacOS/evani-link"
target="${1:-$HOME/Desktop}"
[ -d "$target" ] || target="$(dirname "$target")"
if out="$("$CLI" paste-from --newest --into "$target" 2>&1)"; then
  osascript -e "display notification \"$(printf '%s' "$out" | tail -n 1 | sed 's/"/\\"/g')\" with title \"Evani.Link\"" >/dev/null 2>&1
else
  osascript -e "display alert \"Evani.Link couldn't paste\" message \"$(printf '%s' "$out" | sed 's/"/\\"/g')\"" >/dev/null 2>&1
  exit 1
fi
