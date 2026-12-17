#!/bin/sh
# The copy cached by Codex always talks to the installed, signed bundle.
set -eu
binary="/Applications/Evani.Link.app/Contents/MacOS/evani-link-codex"
if [ ! -x "$binary" ]; then
    echo 'Move Evani.Link.app into Applications, open it and retry.' >&2
    exit 1
fi
exec "$binary" mcp
