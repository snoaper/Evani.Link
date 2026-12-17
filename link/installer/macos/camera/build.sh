#!/bin/bash
# Compile and test without registering the system extension. An optional
# output path is supplied only by the signed release packager.
set -euo pipefail
out="${1:-}"
src="$(cd "$(dirname "$0")" && pwd)"
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
cd "$src"
camera_flags=(-fobjc-arc -fblocks -mmacosx-version-min=14.0 -arch arm64 -O2 -Wall -Wextra -Werror -Wno-unused-parameter -framework Foundation -framework CoreMediaIO -framework CoreMedia -framework CoreVideo -framework CoreAudio -framework Security -framework CoreGraphics -framework ImageIO -framework SystemExtensions)

for test in Test TestAgent TestActivation; do
    xcrun clang "${camera_flags[@]}" "$test.m" -o "$scratch/$test"
    "$scratch/$test"
done
python3 -B test_package.py
xcrun clang "${camera_flags[@]}" Camera.m -o "$scratch/extension"
lipo "$scratch/extension" -verify_arch arm64
if test -n "$out"; then
    install -m 755 "$scratch/extension" "$out"
fi
