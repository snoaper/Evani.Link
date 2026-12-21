#!/bin/bash
# Native build for an Apple silicon Mac or the manual Codemagic workflow.
set -euo pipefail
test "$(uname -s)" = Darwin && test "$(uname -m)" = arm64 || {
    echo 'Build this package on an Apple silicon Mac.' >&2
    exit 1
}
root="$(cd "$(dirname "$0")/../../.." && pwd)"
export MACOSX_DEPLOYMENT_TARGET=14.0
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/link/target}"
cd "$root/link"
# A dedicated release worktree supplies one signed public component. This
# packaging pass does not execute its contents or need signing credentials.
if [[ -d installer/macos/release-input ]]; then
    python3 installer/macos/distribution.py build-check
    exit 0
fi
python3 installer/macos/test_distribution.py
# Compile the Finder bridge before the slower release build.
xcrun clang -fobjc-arc -fblocks -Wall -Werror -fsyntax-only crates/link-input/native/drag.m
xcrun clang -fobjc-arc -fblocks -Wall -Werror -fsyntax-only crates/link-input/native/browser.m
if command -v node >/dev/null 2>&1; then
    node --test scripts/home.test.mjs scripts/mac-setup.test.mjs scripts/screens.test.mjs
fi
# Run the AVFoundation delegate with generated pixels only.
testdir="$(mktemp -d)"
trap 'rm -f "$testdir/check-pointer" "$testdir/check-session" "$testdir/check-drag" "$testdir/check-camera" "$testdir/check-sound"; rmdir "$testdir"' EXIT
xcrun clang -fobjc-arc -fblocks -Wall -Werror -framework AppKit -framework ApplicationServices -framework QuartzCore -framework ImageIO \
    -framework UniformTypeIdentifiers -framework CoreGraphics scripts/test-mac-drag.m -o "$testdir/check-drag"
"$testdir/check-drag" "$root/link/crates/link-tray/icons/icon.png"
if [ "${GITHUB_ACTIONS:-}" = true ]; then
    xcrun clang -fobjc-arc -fblocks -Wall -Werror -framework AppKit -framework ApplicationServices -framework Carbon \
        -framework QuartzCore -framework ImageIO -framework UniformTypeIdentifiers \
        scripts/test-mac-pointer.m crates/link-input/native/drag.m -o "$testdir/check-pointer"
    "$testdir/check-pointer"
    xcrun clang -fobjc-arc -fblocks -Wall -Werror -framework AppKit -framework ApplicationServices -framework QuartzCore -framework ImageIO \
        -framework UniformTypeIdentifiers -framework CoreGraphics scripts/test-mac-session.m -o "$testdir/check-session"
    if [ "${RUNNER_ENVIRONMENT:-}" = github-hosted ]; then
        python3 scripts/test-mac-browser.py "$testdir/check-session" "$root/link/crates/link-tray/icons/icon.png"
    else
        "$testdir/check-session" "$root/link/crates/link-tray/icons/icon.png"
    fi
fi
xcrun clang -fobjc-arc -fblocks -framework AVFoundation -framework CoreVideo \
    -framework CoreMedia -framework Foundation scripts/test-mac-camera.m -o "$testdir/check-camera"
"$testdir/check-camera"
# Validate the audio buffer without opening a capture device.
xcrun clang -fobjc-arc -fblocks -framework Foundation -framework ScreenCaptureKit \
    -framework CoreMedia -framework CoreAudio scripts/test-mac-sound.m -o "$testdir/check-sound"
"$testdir/check-sound"
args=(--locked --release --target aarch64-apple-darwin --features link-agent/preview
      -p link-cli -p link-codex -p link-tray -p link-agent -p link-jobs -p link-updater)
cargo build "${args[@]}"
bin="$CARGO_TARGET_DIR/aarch64-apple-darwin/release"
cargo test "${args[@]}" --bin evani-link-codex
cargo test "${args[@]}" --bin evani-link-tray screen_audio -- --nocapture
cargo test --locked --release --target aarch64-apple-darwin -p link-updater -p link-input --lib --bins
cargo test --locked --release --target aarch64-apple-darwin -p link-input --test loopback -- mac_ website_
if [ "${RUNNER_ENVIRONMENT:-}" = github-hosted ] && [ "${GITHUB_ACTIONS:-}" = true ]; then
    cargo test --locked --release --target aarch64-apple-darwin -p link-updater signed_install_waits -- --ignored --nocapture
    cargo run --locked --release --target aarch64-apple-darwin -p link-input --example check_mac_drop
fi
EVANI_BRIDGE_TEST_EXE="$bin/evani-link-codex" cargo test "${args[@]}" \
    --features link-agent/isolated-desktop-test --test product_loopback codex_desktop -- --ignored --nocapture
# cargo test also builds binary targets. Restore the shipping feature set.
cargo build "${args[@]}"
# The packaged agent must have the normal key store and audio outputs.
version="$(python3 -c 'import json;print(json.load(open("../plugins/evani-link/plugin.json"))["version"])')"
test "$("$bin/evani-link-agent" --version)" = "evani-link-agent $version" || {
    echo 'Refusing to package a test agent or mismatched version.' >&2
    exit 1
}
cd "$root"
python3 package-macos.py --bin "$bin"
app="$root/dist/macos/Evani Link/Evani.Link.app"
plutil -lint "$app/Contents/Info.plist"
codesign --verify --strict --deep --verbose=2 "$app"
for tool in "$app"/Contents/MacOS/*; do
    lipo "$tool" -verify_arch arm64
done
"$app/Contents/MacOS/evani-link" --version
"$app/Contents/MacOS/evani-link-codex" tools | python3 -c 'import json,sys; tools=json.load(sys.stdin); assert len(tools)==11 and any(t["name"]=="link_update" for t in tools)'
(cd dist/macos && shasum -a 256 -c *.zip.sha256)
