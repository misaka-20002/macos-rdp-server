#!/bin/bash
# (Re)start "macOS RDP Server" with the settings in use.
# The session gets a display of its own, at the client's size and 2x scaling; the Mac's own screen stays on.
# BIND=address:port picks the address; by default the one of the network interface in use.
D="$HOME/Library/Application Support/macOS RDP Server"
BIND="${BIND:-$(ipconfig getifaddr "$(route -n get default | awk '/interface:/{print $2}')"):3389}"
[ "${BIND%%:*}" ] || { echo "no network address found; set BIND=address:port" >&2; exit 1; }
pkill -f '^/Applications/macOS RDP Server.app/Contents/MacOS/macrdp'; sleep 2
open --env MACRDP_BLANK_RECOVERY=0 --env RUST_LOG="${MACRDP_LOG:-info,sspi=info,ironrdp_acceptor::connection=debug}" \
    -a '/Applications/macOS RDP Server.app' --args --bind "$BIND" \
    --kerberos-keytab "$D/macrdp.keytab" --cert-dir "$D/cert" --bitrate 20 --client-display --capture-nv12 --map-ctrl-to-cmd --windows-shortcuts --webauthn --security-key \
    --virtual-display --width 2880 --height 1920 --virtual-display-hidpi=on --main-display-while-connected "$@"
