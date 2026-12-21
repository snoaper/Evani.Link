#!/bin/bash
# Keep the signed driver intact when a separate builder assembles the installer.
set -euo pipefail
driver="${1:?Supply the signed driver}"
out="${2:?Supply the output pkg path}"
identity="${3:-}"
src="$(cd "$(dirname "$0")" && pwd)"
test "$(basename "$driver")" = EvaniLinkMicrophone.driver
test ! -e "$out"
cmp "$src/Info.plist" "$driver/Contents/Info.plist"
codesign --verify --strict --deep "$driver"
temp="$(mktemp -d)"
trap 'rm -rf "$temp"' EXIT
mkdir "$temp/root"
ditto "$driver" "$temp/root/EvaniLinkMicrophone.driver"
pkgbuild --analyze --root "$temp/root" "$temp/components.plist"
plutil -replace 0.BundleIsRelocatable -bool NO "$temp/components.plist"
pkgbuild --identifier app.evani.link.microphone.installer --version 1.0.0 \
    --root "$temp/root" --component-plist "$temp/components.plist" --ownership recommended \
    --scripts "$src/scripts" --install-location /Library/Audio/Plug-Ins/HAL "$temp/EvaniMic.pkg"
pkg=()
if [[ -n "$identity" ]]; then pkg+=(--sign "$identity" --timestamp); fi
productbuild --distribution "$src/Distribution.xml" --resources "$src/resources" --package-path "$temp" \
    ${pkg[@]+"${pkg[@]}"} "$out"
pkgutil --payload-files "$temp/EvaniMic.pkg" | grep -Fx './EvaniLinkMicrophone.driver/Contents/MacOS/EvaniLinkMicrophone'
