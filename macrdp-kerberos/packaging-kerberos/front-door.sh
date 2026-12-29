#!/bin/bash
# Share this Mac between several people, each with a Mac account of their own (docs/several-users.md). Run with sudo.
#   front-door.sh on <keytab> [<list of users>] [--kerberos-names a,b] [--kerberos-kdc host]
#   front-door.sh off
# Administrators may log on, and the members of the group macrdp_remote_users, which "on" creates:
#   sudo dseditgroup -o edit -a <Mac account> -t user macrdp_remote_users
# The list is for people whose Mac account Platform SSO didn't link to them. Without it, the one from before counts.
# "on" installs the front door on port 3389, which runs as root, and starts the server in every account at login. A
# server at the Mac's login window lets clients log in there.
# Run it again after an update of the app, or to change the list. "off" removes all of that; the group,
# the certificate that clients know and people's own settings stay.
# After the first time, run the copy that only root can change:
#   sudo bash "/Library/Application Support/macOS RDP Server/front-door/front-door.sh" on ...
# It takes only an app signed by the same developer team as before. ANY_TEAM=1 accepts another one, and an app without
# a certificate.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
APP='/Applications/macOS RDP Server.app'
case "$HERE" in *.app/Contents/Resources) APP="${HERE%/Contents/Resources}" ;; esac
ID="$(plutil -extract CFBundleIdentifier raw "$APP/Contents/Info.plist")"
D='/Library/Application Support/macOS RDP Server/front-door'
DAEMON="/Library/LaunchDaemons/$ID.front-door.plist"
AGENT="/Library/LaunchAgents/$ID.server.plist"
LOGIN="/Library/LaunchAgents/$ID.login-window.plist"
LOGIN_LOGS='/Library/Logs/macOS RDP Server'
usage() { sed -n '2,16s/^# //p' "$0" >&2; exit 2; }
[ "$(id -u)" = 0 ] || { echo "run this with sudo" >&2; exit 1; }

stop() {
    launchctl print "system/$ID.front-door" > /dev/null 2>&1 || return 0
    launchctl bootout "system/$ID.front-door"
    for ((i = 0; i < 20; i++)); do launchctl print "system/$ID.front-door" > /dev/null 2>&1 || return 0; sleep 0.5; done
    echo "the front door doesn't stop" >&2
    exit 1
}
# launchd ends the server at the login window with the login window. This is for one that is there right now.
stop_login() { pkill -U 0 -f "^$D/macrdp.app/Contents/MacOS/macrdp --session-socket" || true; }

case "${1:-}" in
off)
    stop
    rm -f "$LOGIN"
    stop_login
    rm -f "$DAEMON" "$AGENT"
    # Clients remember the certificate, and an open connection doesn't reconnect to another one (error 0x907).
    [ ! -d "$D" ] || find "$D" -mindepth 1 -maxdepth 1 ! -name cert -exec rm -rf {} +
    echo "removed; run start.sh in an account to let clients connect to it directly again"
    exit 0 ;;
on) [ $# -ge 2 ] || usage ;;
*) usage ;;
esac
KEYTAB="$2" USERS=
shift 2
case "${1:-}" in "" | --*) ;; *) USERS="$1"; shift ;; esac
for FILE in "$KEYTAB" ${USERS:+"$USERS"}; do [ -f "$FILE" ] || { echo "no file $FILE" >&2; exit 1; }; done
GROUP=macrdp_remote_users

# Its own copy, which only root can change: anyone who could replace the program would otherwise become root.
mkdir -p "$D"
chown root:wheel "$D"
chmod 700 "$D"
NEW="$D/new.app"
rm -rf "$NEW"
ditto "$APP" "$NEW"
chown -R root:wheel "$NEW"
chmod -R go-w "$NEW"
# Checked in the copy, which can't change any more. The signature must be of the team that signed the app before.
TEAM="$({ codesign -dv "$NEW" 2>&1 || true; } | sed -n 's/^TeamIdentifier=//p')"
BEFORE="$(cat "$D/team" 2> /dev/null || true)"
refuse() { rm -rf "$NEW"; echo "$1" >&2; exit 1; }
if [[ "$TEAM" =~ ^[A-Z0-9]{10}$ ]]; then
    codesign --verify --deep --strict \
        -R="anchor apple generic and identifier \"$ID\" and certificate leaf[subject.OU] = \"$TEAM\"" "$NEW" ||
        refuse "the app was changed after it was signed"
    [ -z "$BEFORE" ] || [ "$TEAM" = "$BEFORE" ] || [ "${ANY_TEAM:-0}" = 1 ] ||
        refuse "the app is signed by the team $TEAM, not $BEFORE as before; ANY_TEAM=1 accepts it"
    echo "The app is signed by the team $TEAM."
else
    [ "${ANY_TEAM:-0}" = 1 ] || refuse "the app isn't signed with a developer certificate; ANY_TEAM=1 accepts it"
    codesign --verify --deep --strict "$NEW" || refuse "the app was changed after it was signed"
    TEAM=none
fi
(umask 077; echo "$TEAM" > "$D/team")
# Moved into place, since it may be the script that runs right now.
install -m 700 -o root -g wheel "$NEW/Contents/Resources/front-door.sh" "$D/front-door.new"
mv -f "$D/front-door.new" "$D/front-door.sh"
[ "$KEYTAB" -ef "$D/keytab" ] || install -m 600 -o root -g wheel "$KEYTAB" "$D/keytab"
[ -z "$USERS" ] || [ "$USERS" -ef "$D/users" ] || install -m 600 -o root -g wheel "$USERS" "$D/users"
[ ! -f "$D/users" ] || set -- --users "$D/users" "$@"
dscl . -read "/Groups/$GROUP" > /dev/null 2>&1 || dseditgroup -o create -r "Remote Desktop Users" "$GROUP"
stop
stop_login
rm -rf "$D/macrdp.app"
mv "$NEW" "$D/macrdp.app"

plutil -create xml1 "$DAEMON"
plutil -insert Label -string "$ID.front-door" "$DAEMON"
plutil -insert ProgramArguments -array "$DAEMON"
for ARG in "$D/macrdp.app/Contents/MacOS/macrdp" --front-door --kerberos-keytab "$D/keytab" \
    --cert-dir "$D/cert" "$@"; do
    plutil -insert ProgramArguments -string "$ARG" -append "$DAEMON"
done
plutil -insert RunAtLoad -bool true "$DAEMON"
plutil -insert KeepAlive -bool true "$DAEMON"
# Otherwise macOS takes it for a background job, whose timers run late (docs/macos-gotchas.md).
plutil -insert ProcessType -string Interactive "$DAEMON"
plutil -insert StandardErrorPath -string /Library/Logs/macrdp-front-door.log "$DAEMON"

plutil -create xml1 "$AGENT"
plutil -insert Label -string "$ID.server" "$AGENT"
plutil -insert ProgramArguments -array "$AGENT"
for ARG in /bin/bash "$APP/Contents/Resources/start.sh"; do
    plutil -insert ProgramArguments -string "$ARG" -append "$AGENT"
done
plutil -insert EnvironmentVariables -dictionary "$AGENT"
plutil -insert EnvironmentVariables.FOR_ALL -string 1 "$AGENT"
plutil -insert RunAtLoad -bool true "$AGENT"
plutil -insert LimitLoadToSessionType -string Aqua "$AGENT"

# At the login window. It runs as root, so it gets nothing that isn't needed there: no clipboard, files or devices.
mkdir -p "$LOGIN_LOGS"
plutil -create xml1 "$LOGIN"
plutil -insert Label -string "$ID.login-window" "$LOGIN"
plutil -insert ProgramArguments -array "$LOGIN"
for ARG in "$D/macrdp.app/Contents/MacOS/macrdp" --session-socket --no-clipboard --bind 127.0.0.1:3389 \
    --cert-dir "$D/login-cert" --log-dir "$LOGIN_LOGS" --bitrate=20 --client-display --capture-nv12 \
    --virtual-display --width=1920 --height=1080 --virtual-display-hidpi=fit --main-display-while-connected; do
    plutil -insert ProgramArguments -string "$ARG" -append "$LOGIN"
done
plutil -insert EnvironmentVariables -dictionary "$LOGIN"
# The front door looks for the server's sockets there (src/turns.rs).
plutil -insert EnvironmentVariables.HOME -string /var/root "$LOGIN"
plutil -insert EnvironmentVariables.MACRDP_BLANK_RECOVERY -string 0 "$LOGIN"
plutil -insert RunAtLoad -bool true "$LOGIN"
plutil -insert KeepAlive -bool true "$LOGIN"
plutil -insert ProcessType -string Interactive "$LOGIN"
plutil -insert LimitLoadToSessionType -string LoginWindow "$LOGIN"

chown root:wheel "$DAEMON" "$AGENT" "$LOGIN"
chmod 644 "$DAEMON" "$AGENT" "$LOGIN"
launchctl bootstrap system "$DAEMON"
echo "The front door is on. It starts the server in each account at the next login; in accounts that are logged in"
echo "now, run start.sh. Log: /Library/Logs/macrdp-front-door.log"
echo "Administrators may log on, and these accounts of the group $GROUP:"
dscl . -read "/Groups/$GROUP" GroupMembership 2> /dev/null | sed -n 's/^GroupMembership: /  /p'
echo "To add one: sudo dseditgroup -o edit -a <Mac account> -t user $GROUP"
echo
echo "One more step, so that nobody else is asked: choose Login Window... in this Mac's user menu, connect once with"
echo "Remote Desktop, and click Allow when macOS asks whether the server may record the screen."
echo
echo "To log people in without the password of their Mac account, see docs/login-card.md."
