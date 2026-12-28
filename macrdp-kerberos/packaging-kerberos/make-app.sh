#!/bin/bash
# Build "macOS RDP Server.app": its own name and bundle ID, so its permissions are separate from macrdp.app
# and from the program that starts it. Signed with a self-signed certificate in the login keychain, so macOS
# keeps the permissions across rebuilds; CODESIGN_IDENTITY=- signs ad hoc, which loses them each time.
# STAGE_ONLY=1 builds and signs without installing.
#   [SKIP_BUILD=1] [STAGE_ONLY=1] [APP_DIR=/Applications] [BUNDLE_ID=local.macos-rdp-server] packaging-kerberos/make-app.sh
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP_DIR="${APP_DIR:-/Applications}"
ID="${BUNDLE_ID:-local.macos-rdp-server}"
APP="$APP_DIR/macOS RDP Server.app"
STAGE="$ROOT/target/macOS RDP Server.app"
VERSION="$(grep -m1 '^version' "$ROOT/Cargo.toml" | cut -d'"' -f2)"

[ "${SKIP_BUILD:-0}" = 1 ] || ( cd "$ROOT" && cargo build --release )

# Only replace an app that this script made.
if [ -e "$APP" ] && [ "$(defaults read "$APP/Contents/Info" CFBundleIdentifier 2>/dev/null)" != "$ID" ]; then
    echo "$APP belongs to something else" >&2
    exit 1
fi

rm -rf "$STAGE"
mkdir -p "$STAGE/Contents/MacOS" "$STAGE/Contents/Resources"
sed -e "s/__VERSION__/$VERSION/g" -e "s#__BUNDLE_ID__#$ID#g" "$ROOT/packaging/Info.plist" > "$STAGE/Contents/Info.plist"
plutil -replace CFBundleName -string "macOS RDP Server" "$STAGE/Contents/Info.plist"
plutil -replace CFBundleDisplayName -string "macOS RDP Server" "$STAGE/Contents/Info.plist"
cp "$ROOT/target/release/macrdp" "$STAGE/Contents/MacOS/macrdp"
"$ROOT/packaging/make-bundle-icon.sh" "$STAGE" "$ROOT/packaging/icon.png"
codesign --force --timestamp=none -s "${CODESIGN_IDENTITY:-macrdp Kerberos local signing}" "$STAGE"
codesign --verify --deep --strict "$STAGE"
[ "${STAGE_ONLY:-0}" = 1 ] && { echo "$STAGE"; exit 0; }
rm -rf "$APP"
cp -R "$STAGE" "$APP"
codesign --verify --strict "$APP"
echo "$APP"
