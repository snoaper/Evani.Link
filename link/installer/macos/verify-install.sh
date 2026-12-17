#!/bin/sh
# Checks a macOS install of Evani.Link (BUILD-PLAN M12a check 5, run in T2 on a Mac).
#   sh verify-install.sh            after installing from the .dmg
#   sh verify-install.sh --removed  after "Uninstall Evani.Link"
set -u
app="/Applications/Evani.Link.app"
label="app.evani.link.agent"
failed=0
check() { if [ "$2" = 0 ]; then echo "PASS  $1"; else echo "FAIL  $1"; failed=$((failed + 1)); fi; }

if [ "${1:-}" = "--removed" ]; then
  [ ! -e "$app" ]; check "app removed" $?
  [ ! -e "$HOME/Library/LaunchAgents/$label.plist" ]; check "nothing in ~/Library/LaunchAgents" $?
  launchctl print "gui/$(id -u)/$label" >/dev/null 2>&1; [ $? != 0 ]; check "agent not registered" $?
  exit $failed
fi

for f in evani-link-agent evani-link-tray evani-link evani-link-updater evani-link-jobhost; do
  [ -x "$app/Contents/MacOS/$f" ]; check "program $f" $?
done
[ -f "$app/Contents/Library/LaunchAgents/$label.plist" ]; check "LaunchAgent plist in the bundle" $?
id=$(/usr/libexec/PlistBuddy -c "Print :CFBundleIdentifier" "$app/Contents/Info.plist" 2>/dev/null)
[ "$id" = "$(cat "$(dirname "$0")/bundle-id.txt")" ]; check "bundle identifier $id" $?
launchctl print "gui/$(id -u)/$label" >/dev/null 2>&1; check "agent registered (Login Items)" $?
pgrep -f "$app/Contents/MacOS/evani-link-agent" >/dev/null; check "agent runs" $?
"$app/Contents/MacOS/evani-link" status >/dev/null 2>&1; check "agent answers" $?
[ -f "$app/Contents/Resources/licences/iroh/LICENSE-BSD3" ]; check "BSD-3 notice" $?
exit $failed
