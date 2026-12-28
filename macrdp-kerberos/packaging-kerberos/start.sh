#!/bin/bash
# (Re)start "macOS RDP Server" with the settings in use.
# The session gets a display of its own, at the client's size, scaled to fit it; the Mac's own screen stays on.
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
pkill -f '^/Applications/macOS RDP Server.app/Contents/MacOS/macrdp'; sleep 2
open --env MACRDP_BLANK_RECOVERY=0 --env RUST_LOG="${MACRDP_LOG:-info,sspi=info,ironrdp_acceptor::connection=debug}" \
    -a '/Applications/macOS RDP Server.app' --args --bind "$BIND" \
    --kerberos-keytab "$D/macrdp.keytab" --cert-dir "$D/cert" --bitrate 20 --client-display --capture-nv12 --map-ctrl-to-cmd --windows-shortcuts --webauthn --security-key \
    --virtual-display --width 2880 --height 1920 --virtual-display-hidpi=fit --main-display-while-connected --multi-monitor \
    --enable-drive-redirection --enable-camera-redirection --enable-microphone-redirection "$@"
