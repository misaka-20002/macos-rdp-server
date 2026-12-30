#!/bin/bash
# Installs the main service on this Mac, and changes who may use it. For the setup window, and for the Terminal:
#   sudo service.sh on --from <folder> [--keytab file] [--computer file] [--names a,b] [--kdc host] [--port 3393]
#                                      installs or updates; what isn't given stays as it was
#   sudo service.sh join <file>        makes a computer account of the domain this Mac's, and disconnects nobody. The
#                                      file, which "--computer" takes too, has what the administrator chose, as JSON:
#                                      name (mac.example.com), realm, account (without the $) and one-time password, and
#                                      if need be kdc, the domain controller to join at.
#                                      Beside a keytab, the account is used as soon as the name is its in the domain
#   sudo service.sh add <Mac account> [user@REALM]    may log on from now on, as that domain user
#   sudo service.sh allow <Mac account>               the same without naming the domain user
#   sudo service.sh pair <Mac account>                makes its login card, so that nobody types the Mac's password
#   sudo service.sh awake                             keeps the Mac from going to sleep
#   sudo service.sh take               moves to port 3389 and puts the front door away; if nobody gets to a desktop in
#                                      10 minutes, everything goes back by itself
#   sudo service.sh back               back to port 3393, and the front door is on again
#   service.sh check [--json]                         says what works, for administrators
#   sudo service.sh off                               removes all of it but the logs
# "on" installs, for everyone on this Mac:
#   - the hidden account _macrdp, which runs the connection service and can do nothing else;
#   - a copy of the keytab, or the password of the computer account, which only that account (and root) can read;
#   - the manager, which runs as root, and an agent in each login session and at the login window.
# The first time, the keytab and the list of users can come from the front door of macrdp-kerberos.
set -euo pipefail
# Names the jobs and signs the programs without a window. The agent has the App ID of whoever built it.
ID=io.github.misaka-20002.macos-rdp-server
FRONT_DOOR='/Library/Application Support/macOS RDP Server/front-door'
D='/Library/Application Support/macrdp-main-service'
RUN="/var/run/$ID" LOGS=/Library/Logs/macrdp-main-service
MANAGER=$ID.manager CONNECTION=$ID.connection AGENT=$ID.agent
ACCOUNT=_macrdp
# The front door's jobs (macrdp-kerberos/packaging-kerberos/front-door.sh), and where "take" keeps them.
DOOR="/Library/LaunchDaemons/$ID.front-door.plist"
DOOR_AGENTS=("/Library/LaunchAgents/$ID.server.plist" "/Library/LaunchAgents/$ID.login-window.plist")
OLD="$D/old"
# As in macrdp-kerberos/src/rights.rs.
GROUP=macrdp_remote_users

root() { [ "$(id -u)" = 0 ] || { echo "run this with sudo" >&2; exit 1; }; }

# The log of the agent of user $1, which can't make files there.
agent_log() {
    touch "$LOGS/agent-$1.log"
    chown "$1" "$LOGS/agent-$1.log"
}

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
    ! [ -d "$OLD" ] || door_back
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

team() { { codesign -dv "$1" 2>&1 || true; } | sed -n 's/^TeamIdentifier=//p'; }

# The programs in folder $1, whose agent has the App ID $2, are ours, unchanged, and of the same developer team as those
# before.
ours() {
    local team before program
    team="$(team "$1/manager")"
    [[ "$team" =~ ^[A-Z0-9]{10}$ ]] || { echo "the programs aren't signed by a developer team" >&2; exit 1; }
    before="$(cat "$D/team" 2> /dev/null || true)"
    [ -z "$before" ] || [ "$team" = "$before" ] ||
        { echo "the programs are signed by the team $team, not $before as before" >&2; exit 1; }
    for program in "manager:$MANAGER" "connection:$CONNECTION" "Session Agent.app:$2"; do
        codesign --verify --strict -R="anchor apple generic and identifier \"${program#*:}\" and certificate leaf[subject.OU] = \"$team\"" \
            "$1/${program%%:*}" || { echo "${program%%:*} was changed after it was signed" >&2; exit 1; }
    done
    echo "$team" > "$D/team"
}

# The connection service $1 checks the computer account in the file $2 with the domain, and takes it over.
join_with() {
    local uid what
    [ -f "$2" ] || { echo "no such file: $2" >&2; exit 1; }
    uid="$(account)"
    [ -d "$D/private" ] || mkdir -m 700 "$D/private"
    chown "$uid:$uid" "$D/private"
    install -m 400 -o "$uid" -g "$uid" "$2" "$D/private/from"
    # The domain controller that has just made the account: the others may not have heard of it.
    what="$(plutil -extract kdc raw "$D/private/from" 2>/dev/null)" || what="${3:-}"
    # Not as root: it speaks with the network.
    if ! (cd / && sudo -u "$ACCOUNT" "$1" join --from "$D/private/from" --computer "$D/private/computer" ${what:+--kdc "$what"}); then
        rm -f "$D/private/from"
        exit 1
    fi
    # For the settings window. The password isn't in it.
    for what in name realm account; do echo "$what=$(plutil -extract "$what" raw "$D/private/from")"; done > "$D/computer"
    chmod 644 "$D/computer"
    rm -f "$D/private/from"
}

join() {
    root
    [ $# -eq 1 ] || usage
    [ -x "$D/connection" ] || { echo "the main service isn't installed" >&2; exit 1; }
    join_with "$D/connection" "$1" "$(sed -n 's/^kdc=//p' "$D/settings")"
}

on() {
    root
    local port=3393 names='' kdc='' keytab='' computer='' from='' keys_of="${SUDO_USER:-root}" options=() keys=() uid file settings name value app_id
    # What was chosen before. Only root can write there.
    while IFS='=' read -r name value; do
        case "$name" in port) port="$value" ;; names) names="$value" ;; kdc) kdc="$value" ;; esac
    done < <(cat "$D/settings" 2> /dev/null || true)
    while [ $# -gt 1 ]; do
        case "$1" in
            --from) from="$2" ;;
            --keytab) keytab="$2" ;;
            --computer) computer="$2" ;;
            --names) names="$2" ;;
            --kdc) kdc="$2" ;;
            --port) port="$2" ;;
            --keys-of) keys_of="$2" ;;
            *) usage ;;
        esac
        shift 2
    done
    [ $# -eq 0 ] && [ -n "$from" ] || usage
    [[ "$port" =~ ^[0-9]{1,5}$ && "$names$kdc" =~ ^[A-Za-z0-9.,:_/-]*$ ]] || { echo "not a port or a name" >&2; exit 1; }
    [ "$port" != 3389 ] || [ ! -f "$DOOR" ] || { echo "the front door has port 3389: use \"take\"" >&2; exit 1; }
    if [ -z "$keytab" ] && [ ! -f "$D/keytab" ] && [ -f "$FRONT_DOOR/keytab" ]; then keytab="$FRONT_DOOR/keytab"; fi
    [ -n "$keytab$computer" ] || [ -f "$D/keytab" ] || [ -f "$D/private/computer" ] ||
        { echo "neither a keytab nor a computer account" >&2; exit 1; }
    [ -z "$keytab" ] || [ -f "$keytab" ] || { echo "no keytab: $keytab" >&2; exit 1; }

    # Everyone may read the programs, and only root may change them. They are checked where nobody else can.
    mkdir -p "$D"
    chown root:wheel "$D"
    chmod 755 "$D"
    rm -rf "$D/new"
    mkdir -m 755 "$D/new"
    ditto "$from/Session Agent.app" "$D/new/Session Agent.app"
    cp "$from/manager" "$from/connection" "$D/new/"
    cp "$HERE/service.sh" "$D/new/"
    chown -R root:wheel "$D/new"
    chmod -R u=rwX,go=rX "$D/new"
    chmod 755 "$D/new/service.sh"
    app_id="$(plutil -extract CFBundleIdentifier raw "$D/new/Session Agent.app/Contents/Info.plist")"
    [[ "$app_id" =~ ^[A-Za-z0-9.-]+$ ]] || { echo "not an App ID: $app_id" >&2; exit 1; }
    ours "$D/new" "$app_id"
    # Before anything stops.
    [ -z "$computer" ] || join_with "$D/new/connection" "$computer" "$kdc"

    # The keyboard and the mouse as in the installed server of the person who runs this, if that can be found. A long
    # name is on a line of its own.
    settings="$({ dscl /Search -read "/Users/$keys_of" NFSHomeDirectory 2> /dev/null || true; } |
        sed -n 's/^NFSHomeDirectory: *//; s/^ //; /^\//p' | head -1)/Library/Application Support/macOS RDP Server/arguments"

    stop
    uid="$(account)"
    dscl . -read "/Groups/$GROUP" > /dev/null 2>&1 || dseditgroup -o create -r "Remote Desktop Users" "$GROUP"
    rm -rf "$D/Session Agent.app"
    for file in "Session Agent.app" manager connection service.sh; do mv -f "$D/new/$file" "$D/$file"; done
    rmdir "$D/new"
    # The certificate, which clients remember, stays there.
    [ -d "$D/private" ] || mkdir -m 700 "$D/private"
    chown "$uid:$uid" "$D/private"
    rm -f "$D/private/keytab"
    [ -z "$keytab" ] || install -m 400 -o "$uid" -g "$uid" "$keytab" "$D/keytab"
    if [ -f "$D/keytab" ]; then
        chown "$uid:$uid" "$D/keytab"
        options+=(--keytab "$D/keytab")
        # For the settings window, which can't read the keytab: whose name it is.
        /usr/sbin/ktutil -k "$D/keytab" list 2>/dev/null | sed -n 's|.*TERMSRV/\([^@ ]*\)@.*|\1|p' | head -1 > "$D/keytab-name" || true
        chmod 644 "$D/keytab-name"
    fi
    if [ ! -f "$D/users" ]; then
        file="$FRONT_DOOR/users"
        [ -f "$file" ] || file=/dev/null
        (umask 077; cat "$file" > "$D/users")
    fi
    printf 'port=%s\nnames=%s\nkdc=%s\n' "$port" "$names" "$kdc" > "$D/settings"
    chmod 644 "$D/settings" "$D/team"
    [ -z "$names" ] || options+=(--names "$names")
    [ -z "$kdc" ] || options+=(--kdc "$kdc")

    mkdir -p "$LOGS"
    chown root:wheel "$LOGS"
    chmod 755 "$LOGS"
    for person in 0 $(people); do agent_log "$person"; done
    # launchd opens it as the job's account, which can't make files there.
    touch "$LOGS/connection.log"
    chown "$uid" "$LOGS/connection.log"

    file="/Library/LaunchDaemons/$MANAGER.plist"
    job "$file" "$MANAGER" "$D/manager" --run "$RUN" --service-uid "$uid" --service-identifier "$CONNECTION" \
        --agent-identifier "$app_id" --agent-job "$AGENT" --users "$D/users"
    plutil -insert StandardErrorPath -string "$LOGS/manager.log" "$file"

    file="/Library/LaunchDaemons/$CONNECTION.plist"
    job "$file" "$CONNECTION" "$D/connection" --listen "0.0.0.0:$port" --computer "$D/private/computer" \
        --cert-dir "$D/private/cert" --run "$RUN" --agent-identifier "$app_id" ${options[@]+"${options[@]}"}
    plutil -insert UserName -string "$ACCOUNT" "$file"
    plutil -insert StandardErrorPath -string "$LOGS/connection.log" "$file"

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

# A Mac account of a person, and not one of the system.
person() {
    [[ "$1" =~ ^[A-Za-z0-9._-]+$ ]] && [ "$(id -u "$1" 2> /dev/null || echo 0)" -ge 500 ] ||
        { echo "there is no account $1" >&2; exit 1; }
}

add() {
    root
    local account="${1:-}" user="${2:-}" list
    person "$account"
    if [ -n "$user" ]; then
        [[ "$user" =~ ^[A-Za-z0-9._-]+@[A-Za-z0-9.-]+$ ]] || { echo "not of the form user@REALM: $user" >&2; exit 1; }
        list="$(awk -F= -v user="$user" '{ name = $1; gsub(/[ \t]/, "", name) } tolower(name) != tolower(user)' "$D/users")"
        (umask 077; printf '%s\n' "$list" "$user = $account" > "$D/users.new")
        mv -f "$D/users.new" "$D/users"
    fi
    dseditgroup -o edit -a "$account" -t user "$GROUP"
    ! [ -d "$LOGS" ] || agent_log "$(id -u "$account")"
}

pair() {
    root
    person "${1:-}"
    "$D/manager" card pair "$1"
}

awake() {
    root
    pmset -c sleep 0
}

# Makes the connection service listen on another port.
listen() {
    local file="/Library/LaunchDaemons/$CONNECTION.plist" i
    gone "system/$CONNECTION"
    # In an array, "-replace" only inserts.
    plutil -remove ProgramArguments.2 "$file"
    plutil -insert ProgramArguments.2 -string "0.0.0.0:$1" "$file"
    sed -i '' "s/^port=.*/port=$1/" "$D/settings"
    launchctl bootstrap system "$file"
    for ((i = 0; i < 40; i++)); do
        [ -z "$(netstat -anv -p tcp | grep LISTEN | grep "\*\.$1 " | grep " connection:" || true)" ] || return 0
        sleep 0.5
    done
    return 1
}

door_back() {
    local file uid
    for file in "$DOOR" "${DOOR_AGENTS[@]}"; do
        [ ! -f "$OLD/${file##*/}" ] || mv "$OLD/${file##*/}" "$file"
    done
    for uid in $(people); do launchctl enable "user/$uid/$ID.login" || true; done
    # It starts the server of an account when somebody connects.
    (gone "system/$ID.front-door") || true
    launchctl bootstrap system "$DOOR"
    rm -rf "$OLD"
}

take() {
    root
    [ -f "/Library/LaunchDaemons/$CONNECTION.plist" ] || { echo "the main service isn't installed" >&2; exit 1; }
    [ -f "$DOOR" ] && [ ! -d "$OLD" ] || { echo "there is no front door to take over from" >&2; exit 1; }
    local file uid i server='^/Applications/macOS RDP Server.app/Contents/MacOS/macrdp --bind '
    # Whatever fails from here on, clients must be able to connect afterwards.
    trap 'echo "it failed; everything goes back" >&2; back' EXIT
    mkdir -m 700 "$OLD"
    opened > "$OLD/opened"
    gone "system/$ID.front-door"
    for file in "$DOOR" "${DOOR_AGENTS[@]}"; do [ ! -f "$file" ] || mv "$file" "$OLD/"; done
    pkill -U 0 -f "^/Library/Application Support/macOS RDP Server/front-door/macrdp.app/Contents/MacOS/macrdp " || true
    # Without the front door, the server of an account would listen on port 3389 itself.
    for uid in $(people); do launchctl disable "user/$uid/$ID.login" || true; done
    pkill -f "$server" || true
    for ((i = 0; i < 60; i++)); do pgrep -qf "$server" || break; sleep 0.5; done
    pkill -KILL -f "$server" || true
    listen 3389 || { echo "the main service doesn't get port 3389" >&2; exit 1; }
    trap - EXIT
    # Not with nohup, which fails when it has no login session, as from the setup window.
    (trap '' HUP; exec /bin/bash "$D/service.sh" watch) < /dev/null >> "$LOGS/take.log" 2>&1 &
    echo "The main service has port 3389. Connect within 10 minutes, or it goes back by itself."
}

# How often a desktop was opened so far. The words are those of manager/src/turns.rs.
opened() { grep -c "the desktop is in use" "$LOGS/manager.log" || true; }

# Runs after "take".
watch() {
    root
    local i
    for ((i = 0; i < 120; i++)); do
        [ -f "$OLD/opened" ] || return 0
        if [ "$(opened)" -gt "$(cat "$OLD/opened")" ]; then
            rm -f "$OLD/opened"
            echo "$(date -u +%FT%TZ) somebody got to a desktop: port 3389 stays with the main service"
            return 0
        fi
        sleep 5
    done
    echo "$(date -u +%FT%TZ) nobody got to a desktop: going back"
    back
}

back() {
    root
    [ -d "$OLD" ] || { echo "the front door isn't put away" >&2; exit 1; }
    (listen 3393) || echo "the main service doesn't listen on port 3393" >&2
    door_back
    echo "The front door has port 3389 again, and the main service port 3393."
}

check() {
    [ -x "$D/manager" ] || { echo "The main service isn't installed." >&2; exit 1; }
    "$D/manager" check "$RUN" "$@"
}

usage() { sed -n '2,19s/^# //p' "$0" >&2; exit 2; }

main() {
    local command="${1:-}"
    [ $# -eq 0 ] || shift
    case "$command" in
        on | off | join | add | pair | awake | take | back | watch | check) "$command" "$@" ;;
        allow) add "${1:-}" ;;
        *) usage ;;
    esac
}

HERE="$(cd "$(dirname "$0")" && pwd)"
# On one line, because "off" and "on" change this file while it runs.
main "$@"; exit
