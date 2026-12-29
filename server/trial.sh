#!/bin/bash
# The trial of the new structure on this Mac, beside the installed server and without changing it:
#   trial.sh build                  builds and signs target/trial
#   trial.sh start [option ...]     starts it on port 3392; options such as --cycle 20 or --own-size go to the service
#   trial.sh stop
# It takes the sign-in settings and the keytab of the installed server, in this account.
set -euo pipefail
cd "$(dirname "$0")"
OUT="$PWD/target/trial" APP="$PWD/target/trial/Session Agent.app"
# The installed app's, so that its permissions for Screen Recording and Accessibility count.
ID=io.github.misaka-20002.macos-rdp-server
LABEL=$ID.trial
# Started by launchd, it would wait for a permission to read the folder Downloads, if the project is there.
RUN="$HOME/Library/Caches/$ID.trial-connection"
SOCKET="$HOME/Library/Caches/$ID.trial.sock" LOGS="$HOME/Library/Logs"
INSTALLED="/Applications/macOS RDP Server.app"
SETTINGS="$HOME/Library/Application Support/macOS RDP Server"

build() {
    cargo build --release --locked
    local identity team
    identity="${CODESIGN_IDENTITY:-$(security find-identity -v -p codesigning |
        awk '/Developer ID Application/ {d=$2} /Apple Development/ {a=$2} END {print d ? d : a}')}"
    [ -n "$identity" ] || { echo "no Apple developer certificate" >&2; exit 1; }
    mkdir -p "$APP/Contents/MacOS"
    cp target/release/agent "$APP/Contents/MacOS/agent"
    cp target/release/connection "$OUT/connection"
    cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>$ID</string>
<key>CFBundleExecutable</key><string>agent</string>
<key>CFBundleName</key><string>Session Agent</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>LSUIElement</key><true/>
</dict></plist>
PLIST
    codesign --force -s "$identity" --identifier "$LABEL.connection" "$OUT/connection"
    codesign --force -s "$identity" "$APP"
    team="$(codesign -dv "$APP" 2>&1 | sed -n 's/^TeamIdentifier=//p')"
    # The virtual touch screen needs an entitlement, which macOS takes only with the installed app's profile.
    local entitled=()
    rm -f "$OUT/entitlements" "$APP/Contents/embedded.provisionprofile"
    if [ -e "$INSTALLED/Contents/embedded.provisionprofile" ]; then
        cp "$INSTALLED/Contents/embedded.provisionprofile" "$APP/Contents/"
        codesign -d --entitlements "$OUT/entitlements" --xml "$INSTALLED" 2>/dev/null
        entitled=(--entitlements "$OUT/entitlements")
    fi
    codesign --force --options library -s "$identity" ${entitled[@]+"${entitled[@]}"} \
        -r="designated => anchor apple generic and identifier \"$ID\" and certificate leaf[subject.OU] = \"$team\"" "$APP"
    codesign --verify --strict "$APP"
    echo "built $OUT"
}

# The value of an option in the installed server's settings.
setting() {
    awk -v name="$1" 'found { print; exit } $0 == name { found = 1 } index($0, name "=") == 1 { print substr($0, length(name) + 2); exit }' \
        "$SETTINGS/arguments"
}

stop() {
    launchctl remove "$LABEL" 2>/dev/null || true
    # Without the service, the agent locks the desktop if it was shown. It gets a moment for that.
    sleep 1
    pkill -U "$(id -u)" -f "^$APP/Contents/MacOS/agent $SOCKET" || true
    rm -f "$RUN"
}

start() {
    local address user names kdc arguments option keys=()
    # Those for the keyboard and the mouse, as in the installed server.
    for option in map-ctrl-to-cmd windows-shortcuts unminimize-on-switch alt-tab-switch alt-backtick-switch \
        alt-space-spotlight alt-q-quit reverse-scroll; do
        ! grep -qxe "--$option" "$SETTINGS/arguments" || keys+=("--$option")
    done
    address="$(ipconfig getifaddr "$(route -n get default | awk '/interface:/{print $2}')"):3392"
    user="$(setting --kerberos-user)" names="$(setting --kerberos-names)" kdc="$(setting --kerberos-kdc)"
    arguments=(--listen "$address" --keytab "$SETTINGS/macrdp.keytab" --cert-dir "$SETTINGS/trial-cert" --agent "$SOCKET")
    [ -z "$user" ] || arguments+=(--user "$user")
    [ -z "$names" ] || arguments+=(--names "$names")
    [ -z "$kdc" ] || arguments+=(--kdc "$kdc")
    stop
    cp "$OUT/connection" "$RUN"
    # By "open", so that macOS asks about the app's permissions and not about those of the terminal.
    open -n -g --stderr "$LOGS/macrdp-trial-agent.log" "$APP" --args "$SOCKET" ${keys[@]+"${keys[@]}"}
    launchctl submit -l "$LABEL" -e "$LOGS/macrdp-trial.log" -- "$RUN" "${arguments[@]}" "$@"
    echo "started on $address; logs: $LOGS/macrdp-trial.log and macrdp-trial-agent.log"
}

command="${1:-}"
[ $# -eq 0 ] || shift
case "$command" in
    build | stop) "$command" ;;
    start) start "$@" ;;
    *) sed -n '2,6p' "$0"; exit 2 ;;
esac
