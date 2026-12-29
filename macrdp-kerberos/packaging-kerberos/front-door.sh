#!/bin/bash
# Share this Mac between several people, each with a Mac account of their own (docs/several-users.md). Run with sudo.
#   front-door.sh on <keytab> <list of users> [--kerberos-names a,b] [--kerberos-kdc host]
#   front-door.sh off
# "on" installs the front door on port 3389, which runs as root, and starts the server in every account at login.
# Run it again after an update of the app, or to change the list. "off" removes all of that; people's own settings stay.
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
usage() { sed -n '2,11s/^# //p' "$0" >&2; exit 2; }
[ "$(id -u)" = 0 ] || { echo "run this with sudo" >&2; exit 1; }

stop() {
    launchctl print "system/$ID.front-door" > /dev/null 2>&1 || return 0
    launchctl bootout "system/$ID.front-door"
    for ((i = 0; i < 20; i++)); do launchctl print "system/$ID.front-door" > /dev/null 2>&1 || return 0; sleep 0.5; done
    echo "the front door doesn't stop" >&2
    exit 1
}

case "${1:-}" in
off)
    stop
    rm -rf "$DAEMON" "$AGENT" "$D"
    echo "removed; run start.sh in an account to let clients connect to it directly again"
    exit 0 ;;
on) [ $# -ge 3 ] || usage ;;
*) usage ;;
esac
KEYTAB="$2" USERS="$3"
shift 3
for FILE in "$KEYTAB" "$USERS"; do [ -f "$FILE" ] || { echo "no file $FILE" >&2; exit 1; }; done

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
[ "$USERS" -ef "$D/users" ] || install -m 600 -o root -g wheel "$USERS" "$D/users"
stop
rm -rf "$D/macrdp.app"
mv "$NEW" "$D/macrdp.app"

plutil -create xml1 "$DAEMON"
plutil -insert Label -string "$ID.front-door" "$DAEMON"
plutil -insert ProgramArguments -array "$DAEMON"
for ARG in "$D/macrdp.app/Contents/MacOS/macrdp" --front-door --kerberos-keytab "$D/keytab" --users "$D/users" \
    --cert-dir "$D/cert" "$@"; do
    plutil -insert ProgramArguments -string "$ARG" -append "$DAEMON"
done
plutil -insert RunAtLoad -bool true "$DAEMON"
plutil -insert KeepAlive -bool true "$DAEMON"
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
chown root:wheel "$DAEMON" "$AGENT"
chmod 644 "$DAEMON" "$AGENT"
launchctl bootstrap system "$DAEMON"
echo "The front door is on. It starts the server in each account at the next login; in accounts that are logged in"
echo "now, run start.sh. Log: /Library/Logs/macrdp-front-door.log"
