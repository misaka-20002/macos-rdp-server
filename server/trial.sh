#!/bin/bash
# The main service on this Mac:
#   trial.sh build                 builds and signs target/main-service, with the setup window. DRIVERS=0 leaves out the
#                                  touch screen, speaker, microphone, camera and passkeys, which need Xcode and a paid
#                                  developer account. With VIRTUAL_HID=1 as well, there is a touch screen without one,
#                                  but macOS only runs that with System Integrity Protection off (not tested)
#   sudo trial.sh on [option ...]  installs what "build" made; the options are those of service.sh
#   trial.sh check                 says whether everything is in place, for administrators
#   sudo trial.sh off              removes all of it but the logs
set -euo pipefail
cd "$(dirname "$0")"
OUT="$PWD/target/main-service"
# What the manager and the connection service are signed as. Only the agent has the App ID.
ID=io.github.misaka-20002.macos-rdp-server
PARTS=../macrdp-kerberos/packaging-kerberos
MANAGER=$ID.manager CONNECTION=$ID.connection

# Builds the reader of the login cards as the bundle $1, signed as $2.
reader() {
    local version
    version="$(sed -n 's/^version = "\(.*\)"/\1/p' ../macrdp-kerberos/Cargo.toml | head -n 1)"
    cargo build --release --locked --manifest-path ../macrdp-kerberos/ifd-handler/Cargo.toml
    mkdir -p "$1/Contents/MacOS"
    cp ../macrdp-kerberos/ifd-handler/target/release/libifd_macrdp.dylib "$1/Contents/MacOS/"
    sed -e "s/__VERSION__/$version/g" -e "s/__BUNDLE_ID__/$ID.reader/g" ../macrdp-kerberos/packaging/ifd-Info.plist > "$1/Contents/Info.plist"
    codesign --force --options runtime -s "$2" "$1"
}

build() {
    local identity team app="$OUT/Session Agent.app" app_id
    # macOS gives it the permissions for Screen Recording and Accessibility.
    app_id="$($PARTS/app-id.sh)"
    identity="${CODESIGN_IDENTITY:-$(security find-identity -v -p codesigning |
        awk '/Developer ID Application/ {d=$2} /Apple Development/ {a=$2} END {print d ? d : a}')}"
    [ -n "$identity" ] || { echo "no Apple developer certificate" >&2; exit 1; }
    cargo build --release --locked
    mkdir -p "$app/Contents/MacOS"
    cp target/release/agent "$app/Contents/MacOS/agent"
    cp target/release/connection target/release/manager "$OUT/"
    cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>$app_id</string>
<key>CFBundleExecutable</key><string>agent</string>
<key>CFBundleName</key><string>Session Agent</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>LSUIElement</key><true/>
</dict></plist>
PLIST
    codesign --force --options runtime -s "$identity" --identifier "$CONNECTION" "$OUT/connection"
    codesign --force --options runtime -s "$identity" --identifier "$MANAGER" "$OUT/manager"
    team="$(codesign -dv "$OUT/manager" 2>&1 | sed -n 's/^TeamIdentifier=//p')"
    # The virtual touch screen and installing drivers need entitlements, which macOS takes only with a profile.
    local entitled=() stub='' camera='' microphone='' profile="$OUT/profile"
    rm -f "$OUT/entitlements" "$profile" "$app/Contents/embedded.provisionprofile"
    if [ "${DRIVERS:-1}" = 1 ]; then
        stub="$($PARTS/passkey-provider/build.sh "$team" "$app_id" 1.0)"
        camera="$($PARTS/camera-extension/build.sh "$team" "$app_id")"
        microphone="$($PARTS/microphone-driver/build.sh "$team" "$app_id")"
        cp "$stub/Contents/embedded.provisionprofile" "$profile"
        cp "$profile" "$app/Contents/embedded.provisionprofile"
        codesign -d --entitlements "$OUT/entitlements" --xml "$stub" 2>/dev/null
        entitled=(--entitlements "$OUT/entitlements")
    elif [ "${VIRTUAL_HID:-0}" = 1 ]; then
        entitled=(--entitlements $PARTS/virtual-hid.entitlements)
    fi
    local requirement="designated => anchor apple generic and identifier \"$app_id\" and certificate leaf[subject.OU] = \"$team\""
    codesign --force --options library -s "$identity" ${entitled[@]+"${entitled[@]}"} \
        -r="$requirement" "$app"
    codesign --verify --strict "$app"
    local setup="$OUT/macOS RDP Setup.app"
    rm -rf "$setup"
    setup/build.sh "$setup" "$app_id"
    mkdir "$setup/Contents/Resources/service"
    cp service.sh "$OUT/"
    ditto "$app" "$setup/Contents/Resources/service/Session Agent.app"
    cp "$OUT/manager" "$OUT/connection" service.sh domain.sh "$setup/Contents/Resources/service/"
    reader "$setup/Contents/Resources/service/ifd-macrdp.bundle" "$identity"
    entitled=()
    if [ -n "$stub" ]; then
        mkdir -p "$setup/Contents/PlugIns" "$setup/Contents/Library/SystemExtensions"
        ditto "$stub/Contents/PlugIns/PasskeyProvider.appex" "$setup/Contents/PlugIns/PasskeyProvider.appex"
        ditto "$camera" "$setup/Contents/Library/SystemExtensions/${camera##*/}"
        ditto "$microphone" "$setup/Contents/Library/SystemExtensions/${microphone##*/}"
        cp "$profile" "$setup/Contents/embedded.provisionprofile"
        entitled=(--entitlements "$OUT/entitlements")
        # Or macOS finds the passkeys there as well.
        pluginkit -r "$stub/Contents/PlugIns/PasskeyProvider.appex" 2>/dev/null || true
        rm -rf "$stub" "$(dirname "$stub")/PasskeyProvider.appex"
    fi
    codesign --force --options runtime -s "$identity" ${entitled[@]+"${entitled[@]}"} -r="$requirement" "$setup"
    codesign --verify --strict "$setup"
    echo "built $OUT"
}

command="${1:-}"
[ $# -eq 0 ] || shift
case "$command" in
    build) build ;;
    on) exec ./service.sh on --from "$OUT" "$@" ;;
    off | check) exec ./service.sh "$command" "$@" ;;
    *) sed -n '2,9s/^# //p' "$0" >&2; exit 2 ;;
esac
