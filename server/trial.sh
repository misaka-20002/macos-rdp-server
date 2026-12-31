#!/bin/bash
# The main service on this Mac:
#   trial.sh build                 builds and signs target/main-service, with both apps. DRIVERS=0 leaves out the
#                                  touch screen, speaker, microphone, camera and passkeys, which need Xcode and a paid
#                                  developer account. With VIRTUAL_HID=1 as well, there is a touch screen without one,
#                                  but macOS only runs that with System Integrity Protection off (not tested)
#   trial.sh certificate           makes a certificate of your own to sign with, in your login keychain, for a Mac without
#                                  an Apple developer certificate. "build" then leaves out the drivers. Keep it: only what
#                                  it signed can update what it signed. With DRIVERS=1 they are in, but macOS runs none of
#                                  it unless its protections are off: see docs/setup-guide.md (neither tested on a Mac)
#   trial.sh package               the Admin Console for other Macs like this one, notarized by Apple, as a disk image in
#                                  target/package. Without the drivers, which only run on Macs of the developer account.
#                                  Needs a Developer ID Application certificate, and NOTARY_PROFILE=<name>, made once with
#                                  "xcrun notarytool store-credentials <name>". With NOTARIZE=0 it is only a try: other
#                                  Macs refuse it
#   sudo trial.sh on [option ...]  installs what "build" made; the options are those of service.sh
#   trial.sh check                 says whether everything is in place, for administrators
#   sudo trial.sh off              removes all of it but the logs
set -euo pipefail
cd "$(dirname "$0")"
OUT="$PWD/target/main-service"
# What the manager, the connection service and the Admin Console are signed as. The agent and "macOS RDP" have the App ID.
ID=io.github.misaka-20002.macos-rdp-server
PARTS=../macrdp-kerberos/packaging-kerberos
MANAGER=$ID.manager CONNECTION=$ID.connection CONSOLE=$ID.admin-console

# Apple notarizes only what has the hardened runtime and a time from Apple. The agent usually has the part of it that keeps
# other code out.
SIGN=(--force) AGENT_OPTIONS=library AGENT_ENTITLEMENTS=''

# Builds the reader of the login cards as the bundle $1, signed as $2.
reader() {
    local version
    version="$(sed -n 's/^version = "\(.*\)"/\1/p' ../macrdp-kerberos/Cargo.toml | head -n 1)"
    cargo build --release --locked --manifest-path ../macrdp-kerberos/ifd-handler/Cargo.toml
    mkdir -p "$1/Contents/MacOS"
    cp ../macrdp-kerberos/ifd-handler/target/release/libifd_macrdp.dylib "$1/Contents/MacOS/"
    sed -e "s/__VERSION__/$version/g" -e "s/__BUNDLE_ID__/$ID.reader/g" ../macrdp-kerberos/packaging/ifd-Info.plist > "$1/Contents/Info.plist"
    codesign "${SIGN[@]}" --options runtime -s "$2" "$1"
}

OWN="macOS RDP self-signed"
# The SHA-1 of the certificate that "certificate" made. macOS doesn't call it valid, as nobody vouches for it.
own() { security find-identity -p codesigning | awk -v name="\"$OWN\"" 'index($0, name) { id = $2 } END { print id }'; }

certificate() {
    local folder password
    if [ -n "$(own)" ]; then echo "there is one already: $OWN"; return; fi
    umask 077
    folder="$(mktemp -d)"
    trap 'rm -rf "'"$folder"'"' EXIT
    cat > "$folder/config" <<CONFIG
[req]
distinguished_name = name
x509_extensions = use
prompt = no
[name]
CN = $OWN
[use]
basicConstraints = critical, CA:false
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
CONFIG
    # macOS's own openssl: what a newer one writes, the keychain may not read.
    /usr/bin/openssl req -x509 -newkey rsa:2048 -nodes -days 7300 -config "$folder/config" \
        -keyout "$folder/key" -out "$folder/certificate" 2> /dev/null
    # Only for the way into the keychain.
    password="$(/usr/bin/openssl rand -hex 16)"
    /usr/bin/openssl pkcs12 -export -inkey "$folder/key" -in "$folder/certificate" -name "$OWN" \
        -out "$folder/both.p12" -passout "pass:$password"
    security import "$folder/both.p12" -P "$password" -T /usr/bin/codesign > /dev/null
    [ -n "$(own)" ] || { echo "the certificate isn't in the keychain" >&2; exit 1; }
    echo "made the certificate: $OWN"
}

# Signs $stub, $camera and $microphone as $1, and writes the entitlements of the apps. There is no profile from Apple that
# allows them, so macOS has to be told not to ask for one. $2 is what the profile would call the app: the speaker and
# microphone driver goes by it, but without macOS's checks any program can say that it is called so.
sign_drivers() {
    local camera_entitlements="$OUT/camera.entitlements"
    sed "s/\$(DEVELOPMENT_TEAM)\.\$(APP_ID)/$2/g" $PARTS/camera-extension/Camera.entitlements > "$camera_entitlements"
    codesign "${SIGN[@]}" --options runtime -s "$1" --entitlements "$camera_entitlements" "$camera"
    rm -f "$camera_entitlements"
    codesign "${SIGN[@]}" -s "$1" --entitlements $PARTS/microphone-driver/Driver.entitlements "$microphone"
    codesign "${SIGN[@]}" --options runtime -s "$1" --entitlements $PARTS/passkey-provider/PasskeyProvider.entitlements \
        "$stub/Contents/PlugIns/PasskeyProvider.appex"
    cp $PARTS/passkey-provider/App.entitlements "$OUT/entitlements"
    plutil -insert 'com\.apple\.application-identifier' -string "$2" "$OUT/entitlements"
}

# Makes $OUT a link to a folder that Spotlight leaves out because of its name. It would find each app twice otherwise.
hidden() {
    if [ -d "$OUT" ] && [ ! -L "$OUT" ]; then
        rm -rf "$OUT.noindex"
        mv "$OUT" "$OUT.noindex"
    fi
    mkdir -p "$OUT.noindex"
    ln -sfn "$(basename "$OUT").noindex" "$OUT"
}

build() {
    local identity team app="$OUT/Session Agent.app" app_id
    # macOS gives it the permissions for Screen Recording and Accessibility, and shows them under its name.
    app_id="$($PARTS/app-id.sh)"
    identity="${CODESIGN_IDENTITY:-$(security find-identity -v -p codesigning |
        awk '/Developer ID Application/ {d=$2} /Apple Development/ {a=$2} END {print d ? d : a}')}"
    [ -n "$identity" ] || identity="$(own)"
    [ -n "$identity" ] || { echo "no Apple developer certificate, and none of your own: see trial.sh certificate" >&2; exit 1; }
    cargo build --release --locked
    hidden
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    cp target/release/agent "$app/Contents/MacOS/agent"
    cp target/release/connection target/release/manager "$OUT/"
    cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>$app_id</string>
<key>CFBundleExecutable</key><string>agent</string>
<key>CFBundleName</key><string>macOS RDP</string>
<key>CFBundleDisplayName</key><string>macOS RDP</string>
<key>CFBundleIconFile</key><string>AppIcon</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>LSUIElement</key><true/>
</dict></plist>
PLIST
    codesign "${SIGN[@]}" --options runtime -s "$identity" --identifier "$CONNECTION" "$OUT/connection"
    codesign "${SIGN[@]}" --options runtime -s "$identity" --identifier "$MANAGER" "$OUT/manager"
    team="$(codesign -dv "$OUT/manager" 2>&1 | sed -n 's/^TeamIdentifier=//p')"
    local signer="anchor apple generic and certificate leaf[subject.OU] = \"$team\""
    if [[ ! "$team" =~ ^[A-Z0-9]{10}$ ]]; then
        DRIVERS="${DRIVERS:-0}" team=SELFSIGNED
        [ "$DRIVERS" = 1 ] || echo "without the drivers, which need an Apple developer certificate, or a Mac with its protections off"
        codesign -d --extract-certificates="$OUT/certificate" "$OUT/manager" 2> /dev/null
        signer="certificate leaf = H\"$(shasum -a 1 "$OUT/certificate0" | cut -d ' ' -f 1)\""
        rm -f "$OUT/certificate"[0-9]
    fi
    # The virtual touch screen and installing drivers need entitlements, which macOS takes only with a profile.
    local entitled=() stub='' camera='' microphone='' profile="$OUT/profile"
    rm -f "$OUT/entitlements" "$profile" "$app/Contents/embedded.provisionprofile"
    if [ "${DRIVERS:-1}" = 1 ]; then
        stub="$($PARTS/passkey-provider/build.sh "$team" "$app_id" 1.0)"
        camera="$($PARTS/camera-extension/build.sh "$team" "$app_id")"
        microphone="$($PARTS/microphone-driver/build.sh "$team" "$app_id")"
        if [ "$team" = SELFSIGNED ]; then
            sign_drivers "$identity" "$team.$app_id"
        else
            cp "$stub/Contents/embedded.provisionprofile" "$profile"
            cp "$profile" "$app/Contents/embedded.provisionprofile"
            codesign -d --entitlements "$OUT/entitlements" --xml "$stub" 2>/dev/null
        fi
        entitled=(--entitlements "$OUT/entitlements")
    elif [ "${VIRTUAL_HID:-0}" = 1 ]; then
        entitled=(--entitlements $PARTS/virtual-hid.entitlements)
    elif [ -n "$AGENT_ENTITLEMENTS" ]; then
        entitled=(--entitlements "$AGENT_ENTITLEMENTS")
    fi
    local requirement="designated => $signer and identifier \"$app_id\""
    local console="$OUT/macOS RDP Admin Console.app" person
    # The folder may have those of an older version.
    rm -rf "$console" "$OUT/macOS RDP Setup.app"
    setup/build.sh console "$console" "$CONSOLE"
    person="$console/Contents/Resources/service/macOS RDP.app"
    setup/build.sh person "$person" "$app_id"
    cp "$person/Contents/Resources/AppIcon.icns" "$app/Contents/Resources/"
    codesign "${SIGN[@]}" --options "$AGENT_OPTIONS" -s "$identity" ${entitled[@]+"${entitled[@]}"} \
        -r="$requirement" "$app"
    codesign --verify --strict "$app"
    cp service.sh "$OUT/"
    ditto "$app" "$console/Contents/Resources/service/Session Agent.app"
    cp "$OUT/manager" "$OUT/connection" service.sh domain.sh "$console/Contents/Resources/service/"
    reader "$console/Contents/Resources/service/ifd-macrdp.bundle" "$identity"
    entitled=()
    if [ -n "$stub" ]; then
        mkdir -p "$person/Contents/PlugIns" "$person/Contents/Library/SystemExtensions"
        ditto "$stub/Contents/PlugIns/PasskeyProvider.appex" "$person/Contents/PlugIns/PasskeyProvider.appex"
        ditto "$camera" "$person/Contents/Library/SystemExtensions/${camera##*/}"
        ditto "$microphone" "$person/Contents/Library/SystemExtensions/${microphone##*/}"
        [ ! -f "$profile" ] || cp "$profile" "$person/Contents/embedded.provisionprofile"
        entitled=(--entitlements "$OUT/entitlements")
        # Or macOS finds the passkeys there as well.
        pluginkit -r "$stub/Contents/PlugIns/PasskeyProvider.appex" 2>/dev/null || true
        rm -rf "$stub" "$(dirname "$stub")/PasskeyProvider.appex"
    fi
    codesign "${SIGN[@]}" --options runtime -s "$identity" ${entitled[@]+"${entitled[@]}"} -r="$requirement" "$person"
    codesign --verify --strict "$person"
    # The outer one last: its signature covers all of them.
    codesign "${SIGN[@]}" --options runtime -s "$identity" "$console"
    codesign --verify --strict --deep "$console"
    echo "built $OUT"
}

package() {
    local version name notarize="${NOTARIZE:-1}"
    CODESIGN_IDENTITY="${CODESIGN_IDENTITY:-$(security find-identity -v -p codesigning | awk '/Developer ID Application/ { id = $2 } END { print id }')}"
    [ -n "$CODESIGN_IDENTITY" ] || { echo "no Developer ID Application certificate" >&2; exit 1; }
    [ "$notarize" = 0 ] || [ -n "${NOTARY_PROFILE:-}" ] || { echo "NOTARY_PROFILE is missing; see trial.sh" >&2; exit 1; }
    export CODESIGN_IDENTITY
    OUT="$PWD/target/package"
    SIGN=(--force --timestamp) AGENT_OPTIONS=runtime AGENT_ENTITLEMENTS="$PARTS/release.entitlements"
    DRIVERS=0 VIRTUAL_HID=0
    build
    version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)-$(git rev-parse --short HEAD)"
    name="macos-rdp-$version-$(uname -m).dmg"
    [ "$notarize" = 0 ] || ../macrdp-kerberos/packaging/notarize.sh "$OUT/macOS RDP Admin Console.app"
    rm -f "$OUT/"*.dmg "$OUT/"*.dmg.sha256
    NOTARIZE="$notarize" OUT_DIR="$OUT" DMG_NAME="$name" VOL_NAME="macOS RDP" \
        ../macrdp-kerberos/packaging/make-dmg.sh "$OUT/macOS RDP Admin Console.app"
    (cd "$OUT" && shasum -a 256 "$name" > "$name.sha256")
    echo "packed $OUT/$name"
}

command="${1:-}"
[ $# -eq 0 ] || shift
case "$command" in
    build | certificate | own | package) "$command" ;;
    on) exec ./service.sh on --from "$OUT" "$@" ;;
    off | check) exec ./service.sh "$command" "$@" ;;
    *) sed -n '2,18s/^# //p' "$0" >&2; exit 2 ;;
esac
