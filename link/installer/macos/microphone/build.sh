#!/bin/bash
# Build the one offline, optional component inside the signed .app.
# The embedded installer warns about its one-time audio reload before approval.
set -euo pipefail
out="${1:?Supply the output pkg path}"
src="$(cd "$(dirname "$0")" && pwd)"
native="$src/../../../crates/link-audio/native"
temp="$(mktemp -d)"
trap 'rm -rf "$temp"' EXIT
driver="$temp/root/EvaniLinkMicrophone.driver"
bin="$driver/Contents/MacOS/EvaniLinkMicrophone"
export MACOSX_DEPLOYMENT_TARGET=14.0
mkdir -p "$driver/Contents/MacOS"
cp "$src/Info.plist" "$driver/Contents/"
plutil -lint "$driver/Contents/Info.plist"
options=(-std=c11 -O2 -Wall -Wextra -Werror -Wno-unused-parameter -fvisibility=hidden
         -I"$native" -framework CoreAudio -framework CoreFoundation)
xcrun clang "${options[@]}" -arch arm64 -bundle "$src/microphone.c" -o "$bin"
xcrun clang "${options[@]}" "$src/test.c" "$native/microphone-mac.c" -o "$temp/check"
sign=(-s "${EVANI_MAC_SIGN_IDENTITY:--}")
if [[ -n "${EVANI_MAC_SIGN_IDENTITY:-}" && "$EVANI_MAC_SIGN_IDENTITY" != "-" ]]; then
    sign+=(--timestamp --options runtime)
    : "${EVANI_MAC_INSTALLER_IDENTITY:?Supply a Developer ID Installer identity for the embedded microphone.}"
fi
codesign "${sign[@]}" --force "$driver"
codesign --verify --strict "$driver"
"$temp/check" "$bin"
bash "$src/package.sh" "$driver" "$out" "${EVANI_MAC_INSTALLER_IDENTITY:-}"
