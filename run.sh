#!/bin/zsh
set -euo pipefail
cd "$(dirname "$0")"

BIN=".build/release/g9n9n-bridge"
if [[ ! -x "$BIN" ]]; then
    echo "Building release binary..."
    swift build -c release
fi

exec "$BIN" "$@"
