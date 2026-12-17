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
args=(--locked --release --target aarch64-apple-darwin --features link-agent/preview
      -p link-cli -p link-codex -p link-tray -p link-agent -p link-jobs)
cargo build "${args[@]}"
bin="$CARGO_TARGET_DIR/aarch64-apple-darwin/release"
cargo test "${args[@]}" --bin evani-link-codex
EVANI_BRIDGE_TEST_EXE="$bin/evani-link-codex" cargo test "${args[@]}" \
    --features link-agent/isolated-desktop-test --test product_loopback codex_desktop -- --ignored --nocapture
# cargo test also builds binary targets. Restore the shipping feature set.
cargo build "${args[@]}"
cd "$root"
python3 package-macos.py --bin "$bin"
app="$root/dist/macos/Evani Link/Evani.Link.app"
plutil -lint "$app/Contents/Info.plist"
codesign --verify --strict --deep --verbose=2 "$app"
for tool in "$app"/Contents/MacOS/*; do
    lipo "$tool" -verify_arch arm64
done
"$app/Contents/MacOS/evani-link" --version
"$app/Contents/MacOS/evani-link-codex" tools | python3 -c 'import json,sys; assert len(json.load(sys.stdin))==10'
(cd dist/macos && shasum -a 256 -c *.zip.sha256)
