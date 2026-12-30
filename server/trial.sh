#!/bin/bash
# The main service on this Mac, beside the installed server and without changing it:
#   trial.sh build                 builds and signs target/main-service
#   sudo trial.sh on [--names a,b] [--kdc host] [--port 3393]
#   trial.sh check                 says whether everything is in place, for administrators
#   sudo trial.sh off              removes all of it but the logs
# "on" installs what "build" made, for everyone on this Mac:
#   - the hidden account _macrdp, which runs the connection service and can do nothing else;
#   - a copy of the front door's keytab, which only that account (and root) can read;
#   - the manager, which runs as root, and an agent in each login session and at the login window.
# People, their Mac accounts and their right to log on are those of the front door (macrdp-kerberos/docs/several-users.md).
set -euo pipefail
cd "$(dirname "$0")"
OUT="$PWD/target/main-service"
# The installed app's, so that its permissions for Screen Recording and Accessibility count.
ID=io.github.misaka-20002.macos-rdp-server
INSTALLED="/Applications/macOS RDP Server.app"
FRONT_DOOR='/Library/Application Support/macOS RDP Server/front-door'
D='/Library/Application Support/macrdp-main-service'
RUN="/var/run/$ID" LOGS=/Library/Logs/macrdp-main-service
MANAGER=$ID.manager CONNECTION=$ID.connection AGENT=$ID.agent
ACCOUNT=_macrdp

build() {
    cargo build --release --locked
    local identity team app="$OUT/Session Agent.app"
    identity="${CODESIGN_IDENTITY:-$(security find-identity -v -p codesigning |
        awk '/Developer ID Application/ {d=$2} /Apple Development/ {a=$2} END {print d ? d : a}')}"
    [ -n "$identity" ] || { echo "no Apple developer certificate" >&2; exit 1; }
    mkdir -p "$app/Contents/MacOS"
    cp target/release/agent "$app/Contents/MacOS/agent"
    cp target/release/connection target/release/manager "$OUT/"
    cat > "$app/Contents/Info.plist" <<PLIST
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
    codesign --force --options runtime -s "$identity" --identifier "$CONNECTION" "$OUT/connection"
    codesign --force --options runtime -s "$identity" --identifier "$MANAGER" "$OUT/manager"
    team="$(codesign -dv "$OUT/manager" 2>&1 | sed -n 's/^TeamIdentifier=//p')"
    # The virtual touch screen needs an entitlement, which macOS takes only with the installed app's profile.
    local entitled=()
    rm -f "$OUT/entitlements" "$app/Contents/embedded.provisionprofile"
    if [ -e "$INSTALLED/Contents/embedded.provisionprofile" ]; then
        cp "$INSTALLED/Contents/embedded.provisionprofile" "$app/Contents/"
        codesign -d --entitlements "$OUT/entitlements" --xml "$INSTALLED" 2>/dev/null
        entitled=(--entitlements "$OUT/entitlements")
    fi
    codesign --force --options library -s "$identity" ${entitled[@]+"${entitled[@]}"} \
        -r="designated => anchor apple generic and identifier \"$ID\" and certificate leaf[subject.OU] = \"$team\"" "$app"
    codesign --verify --strict "$app"
    echo "built $OUT"
}

root() { [ "$(id -u)" = 0 ] || { echo "run this with sudo" >&2; exit 1; }; }

# The user IDs of the people of this Mac.
people() { dscl . -list /Users UniqueID | awk '$2 >= 500 { print $2 }'; }

gone() {
    launchctl print "$1" > /dev/null 2>&1 || return 0
    launchctl bootout "$1" 2> /dev/null || true
    for ((i = 0; i < 20; i++)); do launchctl print "$1" > /dev/null 2>&1 || return 0; sleep 0.5; done
    echo "$1 doesn't stop" >&2
    exit 1
}

stop() {
    # First the manager: agents then lock a desktop that is shown.
    gone "system/$MANAGER"
    gone "system/$CONNECTION"
    sleep 1
    rm -f "/Library/LaunchDaemons/$MANAGER.plist" "/Library/LaunchDaemons/$CONNECTION.plist" "/Library/LaunchAgents/$AGENT.plist"
    for uid in $(people); do gone "gui/$uid/$AGENT"; done
    # The one at a login window that is there right now.
    pkill -U 0 -f "^$D/Session Agent.app/Contents/MacOS/agent " || true
    rm -rf "$RUN"
}

off() {
    root
    stop
    rm -rf "$D"
    ! dscl . -read "/Users/$ACCOUNT" UniqueID > /dev/null 2>&1 || dscl . -delete "/Users/$ACCOUNT"
    ! dscl . -read "/Groups/$ACCOUNT" PrimaryGroupID > /dev/null 2>&1 || dscl . -delete "/Groups/$ACCOUNT"
    echo "removed; the logs are in $LOGS"
}

# Prints the user ID of the account, and makes it if it isn't there.
account() {
    local uid
    uid="$(dscl . -read "/Users/$ACCOUNT" UniqueID 2> /dev/null | awk '{ print $2 }' || true)"
    if [ -z "$uid" ]; then
        # macOS keeps the lower ones for itself.
        uid="$({ dscl . -list /Users UniqueID; dscl . -list /Groups PrimaryGroupID; } |
            awk '{ used[$2] = 1 } END { for (i = 350; i < 390; i++) if (!used[i]) { print i; exit } }')"
        [ -n "$uid" ] || { echo "no free user ID" >&2; exit 1; }
        dscl . -create "/Groups/$ACCOUNT"
        dscl . -create "/Groups/$ACCOUNT" PrimaryGroupID "$uid"
        dscl . -create "/Users/$ACCOUNT"
        dscl . -create "/Users/$ACCOUNT" UniqueID "$uid"
        dscl . -create "/Users/$ACCOUNT" PrimaryGroupID "$uid"
        dscl . -create "/Users/$ACCOUNT" UserShell /usr/bin/false
        dscl . -create "/Users/$ACCOUNT" NFSHomeDirectory /var/empty
        dscl . -create "/Users/$ACCOUNT" RealName "macOS RDP Server"
        dscl . -create "/Users/$ACCOUNT" Password '*'
        dscl . -create "/Users/$ACCOUNT" IsHidden 1
    fi
    echo "$uid"
}

# job <file> <label> <program> [argument ...]
job() {
    local file="$1" label="$2"
    shift 2
    plutil -create xml1 "$file"
    plutil -insert Label -string "$label" "$file"
    plutil -insert ProgramArguments -array "$file"
    for argument in "$@"; do plutil -insert ProgramArguments -string "$argument" -append "$file"; done
    plutil -insert RunAtLoad -bool true "$file"
    plutil -insert KeepAlive -bool true "$file"
    # Otherwise macOS takes it for a background job, whose timers run late (docs/macos-gotchas.md).
    plutil -insert ProcessType -string Interactive "$file"
    chown root:wheel "$file"
    chmod 644 "$file"
}

on() {
    root
    local port=3393 options=() users=() keys=() uid file settings
    while [ $# -gt 1 ]; do
        case "$1" in
            --port) port="$2" ;;
            --names | --kdc) options+=("$1" "$2") ;;
            *) usage ;;
        esac
        shift 2
    done
    [ $# -eq 0 ] || usage
    for file in manager connection "Session Agent.app"; do
        codesign --verify --strict "$OUT/$file" || { echo "run trial.sh build first" >&2; exit 1; }
    done
    [ -f "$FRONT_DOOR/keytab" ] || { echo "the front door isn't installed" >&2; exit 1; }
    stop
    uid="$(account)"

    # Everyone may read the programs, and only root may change them.
    rm -rf "$D"
    mkdir -m 755 "$D"
    ditto "$OUT/Session Agent.app" "$D/Session Agent.app"
    cp "$OUT/manager" "$OUT/connection" "$D/"
    chown -R root:wheel "$D"
    chmod -R u=rwX,go=rX "$D"
    mkdir -m 700 "$D/private"
    chown "$uid:$uid" "$D/private"
    install -m 400 -o "$uid" -g "$uid" "$FRONT_DOOR/keytab" "$D/private/keytab"

    mkdir -p "$LOGS"
    chown root:wheel "$LOGS"
    chmod 755 "$LOGS"
    for person in 0 $(people); do
        touch "$LOGS/agent-$person.log"
        chown "$person" "$LOGS/agent-$person.log"
    done
    # launchd opens it as the job's account, which can't make files there.
    touch "$LOGS/connection.log"
    chown "$uid" "$LOGS/connection.log"

    [ ! -f "$FRONT_DOOR/users" ] || users=(--users "$FRONT_DOOR/users")
    file="/Library/LaunchDaemons/$MANAGER.plist"
    job "$file" "$MANAGER" "$D/manager" --run "$RUN" --service-uid "$uid" --service-identifier "$CONNECTION" \
        --agent-identifier "$ID" --agent-job "$AGENT" ${users[@]+"${users[@]}"}
    plutil -insert StandardErrorPath -string "$LOGS/manager.log" "$file"

    file="/Library/LaunchDaemons/$CONNECTION.plist"
    job "$file" "$CONNECTION" "$D/connection" --listen "0.0.0.0:$port" --keytab "$D/private/keytab" \
        --cert-dir "$D/private/cert" --run "$RUN" --agent-identifier "$ID" ${options[@]+"${options[@]}"}
    plutil -insert UserName -string "$ACCOUNT" "$file"
    plutil -insert StandardErrorPath -string "$LOGS/connection.log" "$file"

    # The keyboard and the mouse as in the installed server of the person who runs this.
    settings="$(dscl . -read "/Users/${SUDO_USER:-root}" NFSHomeDirectory | awk '{ print $2 }')/Library/Application Support/macOS RDP Server/arguments"
    for option in map-ctrl-to-cmd windows-shortcuts unminimize-on-switch alt-tab-switch alt-backtick-switch \
        alt-space-spotlight alt-q-quit reverse-scroll; do
        ! grep -qxe "--$option" "$settings" 2> /dev/null || keys+=("--$option")
    done
    file="/Library/LaunchAgents/$AGENT.plist"
    job "$file" "$AGENT" "$D/Session Agent.app/Contents/MacOS/agent" "$RUN" "$uid" ${keys[@]+"${keys[@]}"}
    plutil -insert LimitLoadToSessionType -json '["Aqua", "LoginWindow"]' "$file"
    plutil -insert EnvironmentVariables -json "{\"MACRDP_LOGS\": \"$LOGS\"}" "$file"

    launchctl bootstrap system "/Library/LaunchDaemons/$MANAGER.plist"
    launchctl bootstrap system "/Library/LaunchDaemons/$CONNECTION.plist"
    for person in $(people); do
        ! launchctl print "gui/$person" > /dev/null 2>&1 || launchctl bootstrap "gui/$person" "$file" || true
    done
    echo "The main service is on, on port $port. Logs: $LOGS"
}

usage() { sed -n '2,11s/^# //p' "$0" >&2; exit 2; }

check() {
    [ -x "$D/manager" ] || { echo "The main service isn't installed." >&2; exit 1; }
    "$D/manager" check "$RUN" "$@"
}

command="${1:-}"
[ $# -eq 0 ] || shift
case "$command" in
    build | on | off | check) "$command" "$@" ;;
    *) usage ;;
esac
