#!/bin/bash
# The main service on this Mac, beside the installed server and without changing it:
#   trial.sh build                 builds and signs target/main-service, with the setup window
#   sudo trial.sh on [option ...]  installs what "build" made; the options are those of service.sh
#   sudo trial.sh take | back      gives port 3389 to it, or back to the front door
#   trial.sh check                 says whether everything is in place, for administrators
#   sudo trial.sh off              removes all of it but the logs
set -euo pipefail
cd "$(dirname "$0")"
OUT="$PWD/target/main-service"
# What the manager and the connection service are signed as. Only the agent has the App ID.
ID=io.github.misaka-20002.macos-rdp-server
INSTALLED="/Applications/macOS RDP Server.app"
MANAGER=$ID.manager CONNECTION=$ID.connection

build() {
    local identity team app="$OUT/Session Agent.app" app_id
    # The installed app's, so that its permissions for Screen Recording and Accessibility count.
    app_id="$(../macrdp-kerberos/packaging-kerberos/app-id.sh)"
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
    # The virtual touch screen needs an entitlement, which macOS takes only with the installed app's profile.
    local entitled=()
    rm -f "$OUT/entitlements" "$app/Contents/embedded.provisionprofile"
    if [ -e "$INSTALLED/Contents/embedded.provisionprofile" ] &&
        [ "$(plutil -extract CFBundleIdentifier raw "$INSTALLED/Contents/Info.plist")" = "$app_id" ]; then
        cp "$INSTALLED/Contents/embedded.provisionprofile" "$app/Contents/"
        codesign -d --entitlements "$OUT/entitlements" --xml "$INSTALLED" 2>/dev/null
        entitled=(--entitlements "$OUT/entitlements")
    fi
    codesign --force --options library -s "$identity" ${entitled[@]+"${entitled[@]}"} \
        -r="designated => anchor apple generic and identifier \"$app_id\" and certificate leaf[subject.OU] = \"$team\"" "$app"
    codesign --verify --strict "$app"
    local setup="$OUT/macOS RDP Setup.app"
    rm -rf "$setup"
    setup/build.sh "$setup" "$ID.setup"
    mkdir "$setup/Contents/Resources/service"
    cp service.sh "$OUT/"
    ditto "$app" "$setup/Contents/Resources/service/Session Agent.app"
    cp "$OUT/manager" "$OUT/connection" service.sh domain.sh "$setup/Contents/Resources/service/"
    codesign --force --options runtime -s "$identity" "$setup"
    codesign --verify --strict "$setup"
    echo "built $OUT"
}

command="${1:-}"
[ $# -eq 0 ] || shift
case "$command" in
    build) build ;;
    on) exec ./service.sh on --from "$OUT" "$@" ;;
    off | take | back | check) exec ./service.sh "$command" "$@" ;;
    *) sed -n '2,7s/^# //p' "$0" >&2; exit 2 ;;
esac
