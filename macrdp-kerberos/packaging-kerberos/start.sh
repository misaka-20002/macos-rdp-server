#!/bin/bash
# (Re)start "macOS RDP Server" with the settings in use.
# BIND=address:port picks the address; by default the one of the network interface in use.
D="$HOME/Library/Application Support/macOS RDP Server"
# WAIT=seconds waits that long for the network; DRY_RUN=1 only prints the address.
address() { ipconfig getifaddr "$(route -n get default 2>/dev/null | awk '/interface:/{print $2}')" 2>/dev/null; }
if [ -z "${BIND:-}" ]; then
    IP="$(address)"
    for ((i = 0; i < ${WAIT:-0} && ${#IP} == 0; i += 2)); do sleep 2; IP="$(address)"; done
    BIND="$IP:3389"
fi
[ "${BIND%%:*}" ] || { echo "no network address found; set BIND=address:port" >&2; exit 1; }
[ "${DRY_RUN:-0}" = 1 ] && { echo "would start on $BIND"; exit 0; }
# Login runs a copy of this script (see start-at-login.sh); keep it current.
[ -e "$D/start.sh" ] && ! [ "$0" -ef "$D/start.sh" ] && cp "$0" "$D/start.sh"
# Inside an app this starts that app; the copy that login runs is told which one.
case "$(cd "$(dirname "$0")" && pwd)" in
    *.app/Contents/Resources) MACRDP_APP="$(cd "$(dirname "$0")/../.." && pwd)" ;;
esac
APP="${MACRDP_APP:-/Applications/macOS RDP Server.app}"
# Not the same program as the browser's helper for passkeys, or while it installs a plug-in.
SERVER="^$(printf %s "$APP" | sed 's/[][\.*^$+?(){}|]/\\&/g')/Contents/MacOS/macrdp --bind "
# The settings app writes "arguments", one per line; until then the app's defaults count.
ARGS=(); FILE="$D/arguments"; [ -e "$FILE" ] || FILE="$APP/Contents/Resources/default-arguments"
while IFS= read -r LINE || [ "$LINE" ]; do [ "$LINE" ] && ARGS+=("$LINE"); done < "$FILE"
pkill -f "$SERVER"
for ((i = 0; i < 20; i++)); do pgrep -qf "$SERVER" || break; sleep 0.5; done
sleep 1
open --env MACRDP_BLANK_RECOVERY=0 --env RUST_LOG="${MACRDP_LOG:-info,sspi=info,ironrdp_acceptor::connection=debug}" \
    -a "$APP" --args --bind "$BIND" --kerberos-keytab "$D/macrdp.keytab" --cert-dir "$D/cert" --stats-endpoint \
    ${ARGS[@]+"${ARGS[@]}"} "$@"
STARTED=$?
# Its menu bar item.
GUI="$APP/Contents/Helpers/Settings.app"
pgrep -qf "${SERVER%/Contents/MacOS/*}/Contents/Helpers/Settings\.app/" || [ ! -d "$GUI" ] || open -g "$GUI" --args --background
exit $STARTED
