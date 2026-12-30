#!/bin/bash
# The connection service on Linux with a real client and a domain of its own. For SKILL.md beside this.
#   try.sh start [keytab]     builds and starts everything: a Samba domain, the service on port 3394, a fake Mac. The
#                             Mac has a computer account, or the keytab of a service account
#   try.sh join               after "start keytab": makes the computer account with domain.sh and joins with it
#   try.sh name new|old       gives the Mac's name to the computer account, or back to the service account, the same way
#   try.sh domain <command> [options of domain.sh]    as the domain's administrator
#   try.sh connect <user> [seconds] [options of xfreerdp3]
#                             logs on as alice or bob, takes a picture after 5 seconds, then presses Esc
#                             TRY_NAME=mac-old.example.com is the keytab's own name
#   try.sh restart            the service again, with the password that it has kept
#   try.sh log                what the service said, and the account's password changes
#   try.sh stop               stops it all and deletes the domain
# Needs root in a container that may be thrown away: samba-ad-dc winbind freerdp3-x11 xvfb xdotool imagemagick
# heimdal-clients ldap-utils libsasl2-modules-gssapi-heimdal bind9-host.
set -euo pipefail
cd "$(dirname "$0")/../../.."
W="${TRY_DIR:-/tmp/macrdp-try}" NAME=mac-trial.example.com
# What the keytab is for: a Mac may have been known by another name before.
OLD=mac-old.example.com
SAMBA_PYTHON="$(ls /usr/bin/python3.* | grep -E '/python3\.[0-9]+$' | while read -r p; do "$p" -c 'import samba, ldb' 2>/dev/null && echo "$p" && break; done || true)"
tool() { "$SAMBA_PYTHON" /usr/bin/samba-tool "$@" -H "$W/dc/private/sam.ldb" -s "$W/dc/etc/smb.conf" >> "$W/tool.log" 2>&1; }
background() { local name="$1"; shift; setsid "$@" > "$W/$name.log" 2>&1 & echo $! >> "$W/pids"; }

service() {
    local key=()
    [ ! -f "$W/private/keytab" ] || key=(--keytab "$W/private/keytab" --names "$NAME")
    background service target/debug/connection --listen 127.0.0.1:3394 --computer "$W/private/computer" \
        ${key[@]+"${key[@]}"} --kdc 127.0.0.1 --cert-dir "$W/certs" --run "$W/run" --agent-identifier none
    tail -1 "$W/pids" > "$W/service.pid"
}

# set_on <account> <attribute> <value>
set_on() {
    "$SAMBA_PYTHON" - "$W" "$@" <<'PY'
import sys
from samba.samdb import SamDB
from samba.auth import system_session
from samba.param import LoadParm
folder, account, attribute, value = sys.argv[1:]
lp = LoadParm()
lp.load(folder + "/dc/etc/smb.conf")
db = SamDB(url=folder + "/dc/private/sam.ldb", session_info=system_session(), lp=lp)
dn = db.search(expression=f"(sAMAccountName={account})", attrs=[])[0].dn
db.modify_ldif(f"dn: {dn}\nchangetype: modify\nreplace: {attribute}\n{attribute}: {value}\n")
PY
}

domain() {
    local command="$1"
    shift
    # Heimdal's, as on a Mac.
    mkdir -p "$W/bin"
    ln -sf /usr/bin/kinit.heimdal "$W/bin/kinit"
    ln -sf /usr/bin/kdestroy.heimdal "$W/bin/kdestroy"
    printf 'Only-a-trial-1\nOne-time-trial-1\n' | PATH="$W/bin:$PATH" ./domain.sh "$command" --realm EXAMPLE.COM --admin Administrator \
        --name "$NAME" --account MAC-TRIAL --kdc 127.0.0.1 "$@"
}

join() {
    local services=()
    [ -f "$W/private/keytab" ] || services=(--services "TERMSRV/$NAME,TERMSRV/mac-trial")
    domain join ${services[@]+"${services[@]}"}
    (umask 077; echo "{\"name\":\"$NAME\",\"realm\":\"EXAMPLE.COM\",\"account\":\"MAC-TRIAL\",\"password\":\"One-time-trial-1\"}" > "$W/private/from")
    target/debug/connection join --from "$W/private/from" --computer "$W/private/computer" --kdc 127.0.0.1
}

name() {
    local which=(take)
    [ "$1" = new ] || which=(give --name "$OLD")
    domain "${which[@]}" --services "TERMSRV/$NAME,TERMSRV/mac-trial,TERMSRV/$OLD,TERMSRV/mac-old"
}

restart() {
    kill -- "-$(cat "$W/service.pid")"
    sleep 1
    service
    sleep 1
    cat "$W/service.log"
}

start() {
    [ "$(uname)" = Linux ] && [ "$(id -u)" = 0 ] || { echo "only as root on Linux" >&2; exit 1; }
    [ -n "$SAMBA_PYTHON" ] || { echo "samba-ad-dc isn't installed" >&2; exit 1; }
    [ ! -e "$W" ] || { echo "$W exists: try.sh stop" >&2; exit 1; }
    cargo build --locked -p connection --features verify --bin connection --example fake_mac
    mkdir -p "$W/run/connection" "$W/certs" "$W/private"
    chmod 700 "$W/private"
    : > "$W/pids"
    "$SAMBA_PYTHON" /usr/bin/samba-tool domain provision --realm=EXAMPLE.COM --domain=EXAMPLE --server-role=dc \
        --dns-backend=SAMBA_INTERNAL --adminpass='Only-a-trial-1' --host-name=dc --host-ip=127.0.0.1 \
        --targetdir="$W/dc" --option="interfaces=lo" --option="bind interfaces only=yes" > "$W/tool.log" 2>&1
    sed -i 's/^\[global\]/[global]\n\tserver services = kdc, ldap/' "$W/dc/etc/smb.conf"
    if [ "${1:-}" = keytab ]; then
        tool user create svc-mac 'Service-trial-1'
        tool spn add "TERMSRV/$NAME" svc-mac
        tool spn add "TERMSRV/$OLD" svc-mac
        # What ktpass does.
        set_on svc-mac userPrincipalName "TERMSRV/$OLD@EXAMPLE.COM"
        set_on svc-mac msDS-SupportedEncryptionTypes 16
        "$SAMBA_PYTHON" /usr/bin/samba-tool domain exportkeytab "$W/private/keytab" --principal="TERMSRV/$OLD" -s "$W/dc/etc/smb.conf" >> "$W/tool.log" 2>&1
        chmod 600 "$W/private/keytab"
    fi
    # A real domain controller has it from the start.
    tool spn add ldap/dc.example.com 'DC$'
    tool user create alice 'Alice-trial-1'
    tool user create bob 'Bob-trial-1'
    background dc samba -i -M standard -s "$W/dc/etc/smb.conf"
    printf '[libdefaults]\n default_realm = EXAMPLE.COM\n dns_lookup_kdc = false\n rdns = false\n[realms]\n EXAMPLE.COM = {\n  kdc = 127.0.0.1\n }\n' > "$W/krb5.conf"
    grep -q "$NAME" /etc/hosts || echo "127.0.0.1 $NAME" >> /etc/hosts
    grep -q "$OLD" /etc/hosts || echo "127.0.0.1 $OLD" >> /etc/hosts
    grep -q dc.example.com /etc/hosts || echo "127.0.0.1 dc.example.com" >> /etc/hosts
    for _ in $(seq 50); do (exec 3<>/dev/tcp/127.0.0.1/88 4<>/dev/tcp/127.0.0.1/389) 2>/dev/null && break; sleep 0.2; done
    background mac target/debug/examples/fake_mac "$W/run"
    [ "${1:-}" = keytab ] || join
    service
    background screen Xvfb :94 -screen 0 1280x800x24
    for _ in $(seq 50); do grep -q "ready" "$W/service.log" && break; sleep 0.2; done
    grep -h "ready\|changed the password\|WARN" "$W/service.log" || true
}

connect() {
    local user="$1" seconds="${2:-5}" password client
    shift $(($# < 2 ? $# : 2))
    password="$(echo "${user:0:1}" | tr a-z A-Z)${user:1}-trial-1"
    # The web proxy of a container is not for this.
    env -u http_proxy -u https_proxy -u HTTP_PROXY -u HTTPS_PROXY -u all_proxy -u ALL_PROXY \
        DISPLAY=:94 KRB5_CONFIG="$W/krb5.conf" KRB5CCNAME="$W/tickets-$user" timeout $((seconds + 3)) \
        xfreerdp3 "/v:${TRY_NAME:-$NAME}:3394" "/u:$user" /d:EXAMPLE.COM "/p:$password" /cert:ignore /sec:nla /size:1200x700 /gfx \
        '/auth-pkg-list:!ntlm' /timeout:30000 "$@" > "$W/client.log" 2>&1 &
    client=$!
    sleep "$seconds"
    DISPLAY=:94 import -window root "$W/$user.png"
    DISPLAY=:94 xdotool key Escape
    sleep 1
    kill -0 "$client" 2>/dev/null && echo "after Esc: still connected" || echo "after Esc, or before: the client ended"
    wait "$client" || true
    grep "ERRCONNECT\|ERRINFO" "$W/client.log" | head -2 | cut -c1-200 || true
    grep "connects\|a page\|the client is gone\|refused\|WARN\|ERROR" "$W/service.log" | grep -v USE_SESSION_KEY | tail -4 || true
    echo "picture: $W/$user.png"
}

stop() {
    [ -e "$W/pids" ] || { echo "nothing to stop in $W"; return; }
    while read -r pid; do kill -- "-$pid" 2>/dev/null || true; done < "$W/pids"
    rm -rf "$W"
}

case "${1:-}" in
    start) start "${2:-}" ;;
    name) name "${2:?new or old}" ;;
    stop | restart | join) "$1" ;;
    domain) shift; domain "$@" ;;
    connect) shift; connect "$@" ;;
    log) cat "$W/service.log" ;;
    *) sed -n '2,14p' "$0"; exit 1 ;;
esac
