#!/bin/bash
# Build "macOS RDP Server.app": its own name and bundle ID, so its permissions are separate from macrdp.app
# and from the program that starts it. Signed with the Apple developer certificate in the login keychain
# (Developer ID if there is one, else Apple Development). The signature names the bundle ID and the team, not
# the certificate, so macOS keeps the permissions across rebuilds and across certificates of the same team.
# STAGE_ONLY=1 builds and signs without installing. PASSKEYS=0 leaves out the passkey provider and the
# virtual security key, touch screen, speaker, microphone and camera, which need Xcode and a paid developer account.
# Fingers then act as the mouse.
# RELEASE=1 makes one for other Macs, which Apple can notarize: hardened runtime and secure timestamps, with
# PASSKEYS=0, because Apple hasn't approved the drivers for distribution. release.sh does the rest.
# CODESIGN_IDENTITY=- needs no certificate, for trying a build: permissions are then lost at every rebuild.
# VIRTUAL_HID=1 with PASSKEYS=0 adds the virtual security key and touch screen without a developer account. macOS
# kills such an app unless System Integrity Protection is off (see the README). Not tested.
# The App ID is your own: see app-id.sh.
#   [SKIP_BUILD=1] [STAGE_ONLY=1] [APP_DIR=/Applications] [BUNDLE_ID=…] [CODESIGN_IDENTITY=…] packaging-kerberos/make-app.sh
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP_DIR="${APP_DIR:-/Applications}"
ID="$("$ROOT/packaging-kerberos/app-id.sh")"
APP="$APP_DIR/macOS RDP Server.app"
STAGE="$ROOT/target/macOS RDP Server.app"
IDENTITY="${CODESIGN_IDENTITY:-$(security find-identity -v -p codesigning |
    awk '/Developer ID Application/ {d=$2} /Apple Development/ {a=$2} END {print d ? d : a}')}"
[ -n "$IDENTITY" ] || { echo "no Apple developer certificate; create one in Xcode > Settings > Accounts" >&2; exit 1; }
VERSION="$(grep -m1 '^version' "$ROOT/Cargo.toml" | cut -d'"' -f2)"

SIGN=(--force --timestamp=none)
if [ "${RELEASE:-0}" = 1 ]; then
    [ "${PASSKEYS:-1}" = 0 ] || { echo "RELEASE=1 needs PASSKEYS=0" >&2; exit 1; }
    [ "$IDENTITY" = - ] || SIGN=(--force --timestamp)
fi
if [ "${VIRTUAL_HID:-0}" = 1 ]; then
    [ "${PASSKEYS:-1}" = 0 ] && [ "${RELEASE:-0}" != 1 ] || { echo "VIRTUAL_HID=1 needs PASSKEYS=0, without RELEASE=1" >&2; exit 1; }
fi
[ "$IDENTITY" != - ] || [ "${PASSKEYS:-1}" = 0 ] || { echo "CODESIGN_IDENTITY=- needs PASSKEYS=0" >&2; exit 1; }

if [ "${SKIP_BUILD:-0}" != 1 ]; then
    ( cd "$ROOT/gui" && swift build -c release --product macrdpshield >&2 )
    ( cd "$ROOT" && cargo build --release )
fi

# Only replace an app that this script made; the second ID is from before the Apple certificate.
if [ -e "$APP" ]; then
    case "$(defaults read "$APP/Contents/Info" CFBundleIdentifier 2>/dev/null)" in
        "$ID" | local.macos-rdp-server) ;;
        *) echo "$APP belongs to something else" >&2; exit 1 ;;
    esac
fi

rm -rf "$STAGE"
mkdir -p "$STAGE/Contents/MacOS" "$STAGE/Contents/Resources"
sed -e "s/__VERSION__/$VERSION/g" -e "s#__BUNDLE_ID__#$ID#g" "$ROOT/packaging/Info.plist" > "$STAGE/Contents/Info.plist"
plutil -replace CFBundleName -string "macOS RDP Server" "$STAGE/Contents/Info.plist"
plutil -replace CFBundleDisplayName -string "macOS RDP Server" "$STAGE/Contents/Info.plist"
plutil -replace NSLocalNetworkUsageDescription \
    -string "macOS RDP Server exchanges remote desktop data with computers on your network." "$STAGE/Contents/Info.plist"
# Shown when macOS asks whether the app may read a file that is copied to the client.
for PLACE in DesktopFolder DocumentsFolder DownloadsFolder RemovableVolumes NetworkVolumes; do
    plutil -replace "NS${PLACE}UsageDescription" \
        -string "Files you copy here can then be pasted on the computer you connect from." "$STAGE/Contents/Info.plist"
done
cp "$ROOT/target/release/macrdp" "$STAGE/Contents/MacOS/macrdp"
"$ROOT/packaging/make-bundle-icon.sh" "$STAGE" "$ROOT/packaging/icon.png"
codesign "${SIGN[@]}" -s "$IDENTITY" "$STAGE"
TEAM="$(codesign -dv "$STAGE" 2>&1 | sed -n 's/^TeamIdentifier=//p')"
if [ "$IDENTITY" != - ]; then
    [ -n "$TEAM" ] && [ "$TEAM" != "not set" ] || { echo "the certificate has no Apple team" >&2; exit 1; }
fi
ENTITLEMENTS=()
if [ "${PASSKEYS:-1}" = 1 ]; then
    STUB="$("$ROOT/packaging-kerberos/passkey-provider/build.sh" "$TEAM" "$ID" "$VERSION")"
    mkdir -p "$STAGE/Contents/PlugIns"
    cp -R "$STUB/Contents/PlugIns/PasskeyProvider.appex" "$STAGE/Contents/PlugIns/"
    cp "$STUB/Contents/embedded.provisionprofile" "$STAGE/Contents/"
    rm -f "$ROOT/target/passkeys/app.entitlements" # codesign adds to an existing file
    codesign -d --entitlements "$ROOT/target/passkeys/app.entitlements" --xml "$STUB" 2>/dev/null
    ENTITLEMENTS=(--entitlements "$ROOT/target/passkeys/app.entitlements")
    # Or macOS registers the stub's copy of the provider as well.
    pluginkit -r "$STUB/Contents/PlugIns/PasskeyProvider.appex" 2>/dev/null || true
    rm -rf "$STUB" "$(dirname "$STUB")/PasskeyProvider.appex"
    mkdir -p "$STAGE/Contents/Library/SystemExtensions"
    CAMERA="$("$ROOT/packaging-kerberos/camera-extension/build.sh" "$TEAM" "$ID")"
    cp -R "$CAMERA" "$STAGE/Contents/Library/SystemExtensions/"
    MICROPHONE="$("$ROOT/packaging-kerberos/microphone-driver/build.sh" "$TEAM" "$ID")"
    cp -R "$MICROPHONE" "$STAGE/Contents/Library/SystemExtensions/"
fi
SETTINGS="$("$ROOT/packaging-kerberos/settings-app/build.sh" "$ID" "$VERSION" "$STAGE/Contents/Resources/AppIcon.icns")"
mkdir -p "$STAGE/Contents/Helpers"
cp -R "$SETTINGS" "$STAGE/Contents/Helpers/"
# The hardened runtime also keeps other code out of these two, as library validation does below.
codesign "${SIGN[@]}" --options runtime -s "$IDENTITY" "$STAGE/Contents/Helpers/Settings.app"
# Draws the black windows of --blank-mac-while-connected.
cp "$ROOT/gui/.build/release/macrdpshield" "$STAGE/Contents/Resources/"
codesign "${SIGN[@]}" --options runtime -s "$IDENTITY" "$STAGE/Contents/Resources/macrdpshield"
cp "$ROOT/packaging-kerberos/start.sh" "$ROOT/packaging-kerberos/start-at-login.sh" \
    "$ROOT/packaging-kerberos/front-door.sh" \
    "$ROOT/packaging-kerberos/settings-app/default-arguments" "$STAGE/Contents/Resources/"
if [ "${PASSKEYS:-1}" = 0 ]; then
    MISSING='--(webauthn|security-key|remote-speaker|enable-(camera|microphone)-redirection)'
    [ "${VIRTUAL_HID:-0}" = 0 ] || MISSING='--(remote-speaker|enable-(camera|microphone)-redirection)'
    grep -vxE -e "$MISSING" \
        "$ROOT/packaging-kerberos/settings-app/default-arguments" > "$STAGE/Contents/Resources/default-arguments"
fi
# Library validation keeps other code out of the program, which has permission to see and control the screen.
OPTIONS=library REQUIREMENT=()
[ "$IDENTITY" = - ] || REQUIREMENT=(-r="designated => anchor apple generic and identifier \"$ID\" and certificate leaf[subject.OU] = \"$TEAM\"")
[ "${VIRTUAL_HID:-0}" = 0 ] || ENTITLEMENTS=(--entitlements "$ROOT/packaging-kerberos/virtual-hid.entitlements")
if [ "${RELEASE:-0}" = 1 ]; then
    OPTIONS=runtime # which includes library validation
    ENTITLEMENTS=(--entitlements "$ROOT/packaging-kerberos/release.entitlements")
fi
codesign "${SIGN[@]}" --options "$OPTIONS" -s "$IDENTITY" ${ENTITLEMENTS[@]+"${ENTITLEMENTS[@]}"} \
    ${REQUIREMENT[@]+"${REQUIREMENT[@]}"} "$STAGE"
codesign --verify --deep --strict "$STAGE"
[ "${STAGE_ONLY:-0}" = 1 ] && { echo "$STAGE"; exit 0; }
rm -rf "$APP"
cp -R "$STAGE" "$APP"
codesign --verify --strict "$APP"
echo "$APP"
