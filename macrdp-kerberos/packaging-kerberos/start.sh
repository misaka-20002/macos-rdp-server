#!/bin/bash
# (Re)start "macOS RDP Server" with the settings in use.
# BIND=address:port picks the address; by default the one of the network interface in use.
# Behind the front door (front-door.sh) it doesn't listen on any address, and BIND is not used.
D="$HOME/Library/Application Support/macOS RDP Server"
# WAIT=seconds waits that long for the network; DRY_RUN=1 only prints the address.
address() { ipconfig getifaddr "$(route -n get default 2>/dev/null | awk '/interface:/{print $2}')" 2>/dev/null; }
# Inside an app this starts that app; the copy that login runs is told which one.
case "$(cd "$(dirname "$0")" && pwd)" in
    *.app/Contents/Resources) MACRDP_APP="$(cd "$(dirname "$0")/../.." && pwd)" ;;
esac
APP="${MACRDP_APP:-/Applications/macOS RDP Server.app}"
ID="$(plutil -extract CFBundleIdentifier raw "$APP/Contents/Info.plist")"
# The login item that front-door.sh makes for every account leaves the start to the account's own, if it has one.
[ "${FOR_ALL:-0}" = 1 ] && [ -e "$HOME/Library/LaunchAgents/$ID.login.plist" ] && exit 0
FRONT_DOOR=0; [ -e "${LAUNCH_DAEMONS:-/Library/LaunchDaemons}/$ID.front-door.plist" ] && FRONT_DOOR=1
[ "$FRONT_DOOR" = 1 ] && BIND=127.0.0.1:3389
if [ -z "${BIND:-}" ]; then
    IP="$(address)"
    for ((i = 0; i < ${WAIT:-0} && ${#IP} == 0; i += 2)); do sleep 2; IP="$(address)"; done
    BIND="$IP:3389"
fi
[ "${BIND%%:*}" ] || { echo "no network address found; set BIND=address:port" >&2; exit 1; }
[ "${DRY_RUN:-0}" = 1 ] && { echo "would start on $BIND"; exit 0; }
# Login runs a copy of this script (see start-at-login.sh); keep it current.
[ -e "$D/start.sh" ] && ! [ "$0" -ef "$D/start.sh" ] && cp "$0" "$D/start.sh"
# Not the same program while it installs a plug-in or checks settings.
SERVER="^$(printf %s "$APP" | sed 's/[][\.*^$+?(){}|]/\\&/g')/Contents/MacOS/macrdp --bind "
# The settings app writes "arguments", one per line; until then the app's defaults count.
ARGS=(); FILE="$D/arguments"; [ -e "$FILE" ] || FILE="$APP/Contents/Resources/default-arguments"
# The server puts in what a configuration profile fixes, and refuses to start otherwise.
EFFECTIVE="$("$APP/Contents/MacOS/macrdp" --managed-arguments "$FILE")" || exit 1
while IFS= read -r LINE; do [ "$LINE" ] && ARGS+=("$LINE"); done <<< "$EFFECTIVE"
# Either a password that is only for remote logons, or the keytab. The server refuses Kerberos settings without a
# keytab, so with a password they stay in the file but aren't passed.
SIGN_IN=(--kerberos-keytab "$D/macrdp.keytab"); PASSED=()
case " ${ARGS[*]-} " in
    *" --separate-password "*)
        SIGN_IN=(--password-file "$D/password")
        for ARG in "${ARGS[@]}"; do case "$ARG" in --kerberos-*) ;; *) PASSED+=("$ARG") ;; esac; done ;;
    *) PASSED=(${ARGS[@]+"${ARGS[@]}"}) ;;
esac
if [ "$FRONT_DOOR" = 1 ]; then
    SIGN_IN=(--session-socket); PASSED=()
    for ARG in ${ARGS[@]+"${ARGS[@]}"}; do
        case "$ARG" in
            --kerberos-*|--separate-password|--enable-udp-multitransport|--udp-migrate-egfx|--enable-lossy-audio) ;;
            *) PASSED+=("$ARG") ;;
        esac
    done
fi
# Only this account's: others may have theirs running.
ME="$(id -u)"
pkill -U "$ME" -f "$SERVER"
# It locks the desktop and takes its printers away first. One that is still there after that hangs, and "open" would
# only bring it to the front.
for ((i = 0; i < 120; i++)); do pgrep -U "$ME" -qf "$SERVER" || break; sleep 0.5; done
pkill -KILL -U "$ME" -f "$SERVER" && echo "the server didn't stop in time and was ended" >&2
sleep 1
open --env MACRDP_BLANK_RECOVERY=0 --env RUST_LOG="${MACRDP_LOG:-info,sspi=info,ironrdp_acceptor::connection=debug}" \
    -a "$APP" --args --bind "$BIND" "${SIGN_IN[@]}" --cert-dir "$D/cert" --stats-endpoint \
    ${PASSED[@]+"${PASSED[@]}"} "$@"
STARTED=$?
# Its menu bar item.
GUI="$APP/Contents/Helpers/Settings.app"
pgrep -U "$ME" -qf "${SERVER%/Contents/MacOS/*}/Contents/Helpers/Settings\.app/" || [ ! -d "$GUI" ] || open -g "$GUI" --args --background
exit $STARTED
