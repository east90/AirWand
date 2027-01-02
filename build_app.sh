#!/bin/zsh
set -euo pipefail
cd "$(dirname "$0")"

mkdir -p /tmp/g9n9n-cache
CLANG_MODULE_CACHE_PATH=/tmp/g9n9n-cache \
SWIFT_MODULECACHE_PATH=/tmp/g9n9n-cache \
swift build -c release --disable-sandbox -Xswiftc -module-cache-path -Xswiftc /tmp/g9n9n-cache

APP_DIR="dist/AirWand.app"
rm -rf "dist/G9N9NBridge.app" "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

cp ".build/release/g9n9n-bridge" "$APP_DIR/Contents/MacOS/g9n9n-bridge"
cp "config/Info.plist" "$APP_DIR/Contents/Info.plist"
if [[ -f "config/AppIcon.icns" ]]; then
    cp "config/AppIcon.icns" "$APP_DIR/Contents/Resources/AppIcon.icns"
fi
cp "config/keymap.json" "$APP_DIR/Contents/Resources/keymap.json"
cp "config/G9N9N-BluetoothLogging.mobileconfig" "$APP_DIR/Contents/Resources/G9N9N-BluetoothLogging.mobileconfig"

if security find-identity -p codesigning "$HOME/Library/Keychains/login.keychain-db" 2>/dev/null | grep -q "G9N9NBridge Local Dev"; then
    codesign --force --deep --sign "G9N9NBridge Local Dev" "$APP_DIR"
    echo "Signed with stable local identity: G9N9NBridge Local Dev"
    if ! security find-identity -p codesigning -v "$HOME/Library/Keychains/login.keychain-db" 2>/dev/null | grep -q "G9N9NBridge Local Dev"; then
        echo "⚠️  Note: 'G9N9NBridge Local Dev' is not yet trusted for Code Signing; run ./scripts/setup_dev_cert.sh once so macOS TCC preserves permissions across rebuilds."
    fi
else
    codesign --force --deep --sign - "$APP_DIR"
    echo "⚠️  Signed ad-hoc (TCC permissions will reset on rebuild; run ./scripts/setup_dev_cert.sh once for a stable identity)"
fi
echo "Built and signed: $PWD/$APP_DIR"
