#!/bin/bash
# Installs the main service on this Mac, and changes who may use it. For the Admin Console, and for the Terminal:
#   sudo service.sh on --from <folder> [--logon domain|local] [--computer file] [--names a,b] [--kdc host] [--port 3389]
#                   [--udp on|off] [--idle 0] [--longest 0] [--keys a,b] [--certificate file|self]
#                   [--certificate-password file]
#                                      installs or updates; what isn't given stays as it was. People log on with
#                                      "domain", as at first, with their accounts in Active Directory and Kerberos; with
#                                      "local", without a domain, as their Mac accounts, with a password that "password"
#                                      gives them, and NTLM. Never with both. "keys" are options of the
#                                      agent for the keyboard and the mouse, without their "--", for people who
#                                      haven't chosen their own in "macOS RDP". With "udp", which is off at first,
#                                      pictures can go over UDP, on the same port.
#                                      "idle" and "longest" are minutes after which a client is disconnected that does
#                                      nothing, or at all: 5 or more, or 0 for never. The "certificate" that clients see
#                                      is a PKCS#12 file (.pfx) with its password in another file, or a PEM file with its
#                                      key, or what somebody issued for a "request"; "self", as at first, is one that this
#                                      Mac signs itself
#   sudo service.sh request            prints a request for a certificate with this Mac's names, for a certificate
#                                      authority. The key stays here
#   sudo service.sh join <file>        makes a computer account of the domain this Mac's, and disconnects nobody. The
#                                      file, which "--computer" takes too, has what domain.sh or the administrator
#                                      chose, as JSON: name (mac.example.com), realm, account (without the $) and
#                                      one-time password, and if need be kdc, the domain controller to join at
#   sudo service.sh add <Mac account> [user@REALM]    may log on from now on, as that domain user
#   sudo service.sh allow <Mac account>               the same without naming the domain user
#   sudo service.sh password <Mac account> [file]     may log on without a domain from now on, with the password in the file
#                                                     or typed here. It takes effect at once
#   sudo service.sh pair <Mac account>                makes its login card, so that nobody types the Mac's password
#   sudo service.sh reader                            installs the reader of the login cards, as "pair" does if need be
#   sudo service.sh forget <Mac account>              takes all of that back. Administrators whom Platform SSO links to
#                                                     a domain user can still log on
#   sudo service.sh back                              what was there before the last update, while that isn't proven
#   sudo service.sh awake                             keeps the Mac from going to sleep
#   service.sh check [--json]                         says what works, for administrators
#   sudo service.sh off                               removes all of it but the logs, and login cards with their reader
# "on" installs, for everyone on this Mac:
#   - the hidden account _macrdp, which runs the connection service and can do nothing else;
#   - the password of the Mac's computer account, or the hashes of the remote passwords, which only that account (and
#     root) can read;
#   - the manager, which runs as root, and an agent in each login session and at the login window;
#   - in /Applications, the Admin Console, and "macOS RDP" for everybody's own choices. That one has the drivers, because
#     macOS takes them only from there.
# After an update somebody has to get to a desktop within 10 minutes. Otherwise the programs and settings from before come
# back by themselves: nobody could repair a logon that doesn't work from afar. Both apps stay the new ones.
set -euo pipefail
# Names the jobs, and signs all but the agent and "macOS RDP", which have the App ID of whoever built them.
ID=io.github.misaka-20002.macos-rdp-server
D='/Library/Application Support/macrdp-main-service'
CONSOLE='/Applications/macOS RDP Admin Console.app' APP='/Applications/macOS RDP.app'
# What both were in before.
SETUP='/Applications/macOS RDP Setup.app'
RUN="/var/run/$ID" LOGS=/Library/Logs/macrdp-main-service
MANAGER=$ID.manager CONNECTION=$ID.connection AGENT=$ID.agent WATCH=$ID.update-watch
# What an update replaced, until the update is proven.
BEFORE="$D/before"
ACCOUNT=_macrdp
# As in macrdp-kerberos/src/rights.rs.
GROUP=macrdp_remote_users
# As in macrdp-kerberos/src/login_card/mod.rs. Nothing here reads what is in it.
CARDS='/Library/Application Support/macOS RDP Server/login-cards'
# macOS takes readers only from there. It keeps its reader service running while the second file exists. The first line of
# that is the one of macrdp-kerberos/packaging/install-ifd-handler.sh.
READER=/usr/local/libexec/SmartCardServices/drivers/ifd-macrdp.bundle READERS=/etc/reader.conf
READER_MARK='# Written by install-ifd-handler.sh of macrdp'

root() { [ "$(id -u)" = 0 ] || { echo "run this with sudo" >&2; exit 1; }; }

# The log of the agent of user $1, which can't make files there.
agent_log() {
    touch "$LOGS/agent-$1.log"
    chown "$1" "$LOGS/agent-$1.log"
}

# The user IDs of the people of this Mac.
people() { dscl . -list /Users UniqueID | awk '$2 >= 500 { print $2 }'; }

# Whether one of the accounts on standard input may log on remotely, as macrdp-kerberos/src/rights.rs decides it.
anyone() {
    local account
    while read -r account; do
        id "$account" > /dev/null 2>&1 || continue
        [[ "$(dscl /Search -read "/Users/$account" AuthenticationAuthority 2> /dev/null < /dev/null || true)" != *";DisabledUser;"* ]] || continue
        ! dseditgroup -o checkmember -m "$account" admin > /dev/null 2>&1 < /dev/null || return 0
        ! dseditgroup -o checkmember -m "$account" "$GROUP" > /dev/null 2>&1 < /dev/null || return 0
    done
    return 1
}

gone() {
    launchctl print "$1" > /dev/null 2>&1 || return 0
    launchctl bootout "$1" 2> /dev/null || true
    for ((i = 0; i < 100; i++)); do launchctl print "$1" > /dev/null 2>&1 || return 0; sleep 0.1; done
    echo "$1 doesn't stop" >&2
    return 1
}

# launchd runs the job in the file $2 in its domain $1. It doesn't always take one right after it ended.
begin() {
    local label i
    label="$(basename "$2" .plist)"
    for ((i = 0; i < 50; i++)); do
        ! launchctl print "$1/$label" > /dev/null 2>&1 || return 0
        ! launchctl bootstrap "$1" "$2" 2> /dev/null || return 0
        sleep 0.1
    done
    launchctl bootstrap "$1" "$2"
}

# All but the connection service.
stop_desktops() {
    # First the manager: agents then lock a desktop that is shown.
    gone "system/$MANAGER"
    sleep 1
    for uid in $(people); do gone "gui/$uid/$AGENT"; done
    # The one at a login window that is there right now.
    pkill -U 0 -f "^$D/Session Agent.app/Contents/MacOS/agent " || true
    rm -rf "$RUN"
}

stop() {
    stop_desktops
    gone "system/$CONNECTION"
    rm -f "/Library/LaunchDaemons/$MANAGER.plist" "/Library/LaunchDaemons/$CONNECTION.plist" "/Library/LaunchAgents/$AGENT.plist"
}

# First the connection service, which lets clients wait until the manager is there.
start() {
    begin system "/Library/LaunchDaemons/$CONNECTION.plist"
    begin system "/Library/LaunchDaemons/$MANAGER.plist"
    for uid in $(people); do
        ! launchctl print "gui/$uid" > /dev/null 2>&1 || begin "gui/$uid" "/Library/LaunchAgents/$AGENT.plist" || true
    done
}

# Keeps what is installed, and watches from now on whether the update works. An update that isn't proven is not kept.
keep() {
    gone "system/$WATCH"
    if [ ! -d "$BEFORE" ]; then
        rm -rf "$BEFORE.new"
        mkdir -m 755 "$BEFORE.new"
        ditto "$D/Session Agent.app" "$BEFORE.new/Session Agent.app"
        cp -p "$D/manager" "$D/connection" "$D/service.sh" "$D/settings" "/Library/LaunchDaemons/$MANAGER.plist" \
            "/Library/LaunchDaemons/$CONNECTION.plist" "/Library/LaunchAgents/$AGENT.plist" "$BEFORE.new/"
        mv "$BEFORE.new" "$BEFORE"
    fi
    rm -f "$BEFORE/shown"
    # The one from before doesn't have to know how to watch. launchd runs it, so that it survives this script.
    cp "$HERE/service.sh" "$BEFORE/watch.sh"
    job "/Library/LaunchDaemons/$WATCH.plist" "$WATCH" /bin/bash "$BEFORE/watch.sh" watch
    plutil -replace KeepAlive -bool false "/Library/LaunchDaemons/$WATCH.plist"
    plutil -insert StandardErrorPath -string "$LOGS/update.log" "/Library/LaunchDaemons/$WATCH.plist"
    launchctl bootstrap system "/Library/LaunchDaemons/$WATCH.plist"
}

# How often a client has shown a person's desktop so far, and not only the login window. The words are those of
# connection/src/stage.rs.
shown() { grep "the client shows the desktop uid=" "$LOGS/connection.log" 2> /dev/null | grep -vc "uid=0 " || true; }

say() { echo "$(date -u +%FT%TZ) $1" >&2; }

# Has to be the last thing, because it ends the watch itself.
unwatch() {
    rm -f "/Library/LaunchDaemons/$WATCH.plist"
    launchctl bootout "system/$WATCH" 2> /dev/null || true
}

watch() {
    root
    local i
    for ((i = 0; i < 120; i++)); do
        [ -d "$BEFORE" ] || { unwatch; return 0; }
        if [ -f "$BEFORE/shown" ] && [ "$(shown)" -gt "$(cat "$BEFORE/shown")" ]; then
            say "somebody got to a desktop: the update stays"
            rm -rf "$BEFORE"
            unwatch
            return 0
        fi
        sleep 5
    done
    say "nobody got to a desktop within 10 minutes"
    back
}

back() {
    root
    [ -d "$BEFORE" ] || { echo "there is no update to take back" >&2; exit 1; }
    local file i
    say "going back to what was there before the update"
    # Each step is tried, whatever became of the one before.
    set +e
    stop
    rm -rf "$D/Session Agent.app" "$D/new"
    for file in "Session Agent.app" manager connection service.sh settings; do ditto "$BEFORE/$file" "$D/$file"; done
    cp -p "$BEFORE/$MANAGER.plist" "$BEFORE/$CONNECTION.plist" /Library/LaunchDaemons/
    cp -p "$BEFORE/$AGENT.plist" /Library/LaunchAgents/
    # launchd doesn't always take a job right after it ended.
    for ((i = 0; i < 10; i++)); do
        start 2> /dev/null
        launchctl print "system/$MANAGER" > /dev/null 2>&1 && launchctl print "system/$CONNECTION" > /dev/null 2>&1 && break
        sleep 2
    done
    if ((i < 10)); then
        rm -rf "$BEFORE"
        say "the service from before is on again"
    else
        say "the service from before didn't start; its files are in $BEFORE"
    fi
    unwatch
}

off() {
    root
    gone "system/$WATCH"
    rm -f "/Library/LaunchDaemons/$WATCH.plist"
    stop
    rm -rf "$D" "$CONSOLE" "$APP" "$SETUP"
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

# job <file> <label> <program> [argument ...], with $app_id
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
    # In System Settings it goes by the name of "macOS RDP". Without this, macOS shows the name on the signing certificate,
    # which can be that of a person.
    plutil -insert AssociatedBundleIdentifiers -json "[\"$app_id\"]" "$file"
    chown root:wheel "$file"
    chmod 644 "$file"
}

# Who signed the program $1: the ID of a developer team, or else the SHA-1 of the certificate, as of one that people made
# on their own.
signer() {
    local team folder
    team="$({ codesign -dv "$1" 2>&1 || true; } | sed -n 's/^TeamIdentifier=//p')"
    if [[ "$team" =~ ^[A-Z0-9]{10}$ ]]; then echo "$team"; return; fi
    folder="$(mktemp -d)"
    if codesign -d --extract-certificates="$folder/c" "$1" 2> /dev/null && [ -s "$folder/c0" ]; then
        shasum -a 1 "$folder/c0" | cut -d ' ' -f 1
    fi
    rm -rf "$folder"
}

# The code requirement for what $1, as "signer" prints it, signed.
by() {
    if [ "${#1}" = 10 ]; then echo "anchor apple generic and certificate leaf[subject.OU] = \"$1\""
    else echo "certificate leaf = H\"$1\""; fi
}

# The programs in folder $1, whose agent has the App ID $2, are ours, unchanged, and signed by the same people as those
# before.
ours() {
    local team before program
    team="$(signer "$1/manager")"
    [[ "$team" =~ ^([A-Z0-9]{10}|[0-9a-f]{40})$ ]] || { echo "the programs aren't signed with a certificate" >&2; exit 1; }
    before="$(cat "$D/team" 2> /dev/null || true)"
    [ -z "$before" ] || [ "$team" = "$before" ] ||
        { echo "the programs are signed by $team, not by $before as before" >&2; exit 1; }
    for program in "manager:$MANAGER" "connection:$CONNECTION" "Session Agent.app:$2" \
        "macOS RDP Admin Console.app:$ID.admin-console" "macOS RDP.app:$2"; do
        codesign --verify --strict -R="$(by "$team") and identifier \"${program#*:}\"" \
            "$1/${program%%:*}" || { echo "${program%%:*} was changed after it was signed" >&2; exit 1; }
    done
    echo "$team" > "$D/team"
}

# macOS kills the app $1 at its start if it says that it may have drivers without a profile from Apple that allows it, and
# nobody would get to a desktop. Only with System Integrity Protection off it doesn't.
can_run() {
    local says status
    [ ! -f "$1/Contents/embedded.provisionprofile" ] || return 0
    says="$(codesign -d --entitlements - --xml "$1" 2> /dev/null || true)"
    [[ "$says" == *com.apple.developer.* ]] || return 0
    status="$(csrutil status)"
    [[ "$status" != *"status: enabled." ]] ||
        { echo "this build has drivers without a profile from Apple, which needs System Integrity Protection off: see docs/setup-guide.md, or build with DRIVERS=0" >&2; exit 1; }
}

# Prints the user ID of the account, and makes its folder, which nobody else can read.
private() {
    local uid
    uid="$(account)"
    [ -d "$D/private" ] || mkdir -m 700 "$D/private"
    chown "$uid:$uid" "$D/private"
    echo "$uid"
}

# The connection service $1 takes the certificate in the file $2, whose password is in the file $3 if it has one, and
# prints what it calls it. As its own account, which alone can read the keys. An update that isn't proven can go back to
# the certificate from before.
take_certificate() {
    local file keep
    for file in "$2" ${3:+"$3"}; do [ -f "$file" ] || { echo "no such file: $file" >&2; exit 1; }; done
    private > /dev/null
    keep="$({ cat "$D/settings" "$BEFORE/settings" 2> /dev/null || true; } | sed -n 's/^certificate=\(..*\)$/\1/p' | paste -sd, -)"
    { printf '%s\n' "$([ -z "$3" ] || cat "$3")"; cat "$2"; } |
        (cd / && sudo -u "$ACCOUNT" "$1" certificate --cert-dir "$D/private/cert" ${keep:+--keep "$keep"})
}

request() {
    root
    local names
    [ -x "$D/connection" ] && [ -d "$D/private" ] || { echo "the main service isn't installed" >&2; exit 1; }
    names="$({ sed -n 's/^name=//p' "$D/computer" 2> /dev/null || true; sed -n 's/^names=//p' "$D/settings" | tr ',' '\n'; } |
        awk 'NF && !seen[tolower($0)]++' | paste -sd, -)"
    [[ "$names" =~ ^[A-Za-z0-9.,-]+$ ]] || { echo "this Mac has no names for clients yet" >&2; exit 1; }
    (cd / && sudo -u "$ACCOUNT" "$D/connection" certificate --cert-dir "$D/private/cert" --request "$names")
}

# The connection service $1 checks the computer account in the file $2 with the domain, and takes it over.
join_with() {
    local uid what
    [ -f "$2" ] || { echo "no such file: $2" >&2; exit 1; }
    uid="$(private)"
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
    local port=3389 logon=domain udp=off idle=0 longest=0 names='' kdc='' keys='' computer='' certificate='' take='' take_password='' from='' was console options=() uid file name value app_id
    # The client is warned 2 minutes before.
    local minutes='^(0|[5-9]|[1-9][0-9]{1,4})$'
    # What was chosen before. Only root can write there.
    while IFS='=' read -r name value; do
        case "$name" in port) port="$value" ;; logon) logon="$value" ;; names) names="$value" ;; kdc) kdc="$value" ;; udp) udp="$value" ;;
            idle) idle="$value" ;; longest) longest="$value" ;; certificate) certificate="$value" ;; esac
    done < <(cat "$D/settings" 2> /dev/null || true)
    was="$logon"
    # At first, Ctrl+C and Win+E do what someone from Windows expects.
    keys=map-ctrl-to-cmd,windows-shortcuts
    file="/Library/LaunchAgents/$AGENT.plist"
    [ ! -f "$file" ] || keys="$({ plutil -extract ProgramArguments json -o - "$file" 2> /dev/null || true; } |
        tr ',' '\n' | sed -n 's/^"--\([a-z-]*\)".*/\1/p' | paste -sd, -)"
    while [ $# -gt 1 ]; do
        case "$1" in
            --from) from="$2" ;;
            --logon) logon="$2" ;;
            --computer) computer="$2" ;;
            --names) names="$2" ;;
            --kdc) kdc="$2" ;;
            --port) port="$2" ;;
            --udp) udp="$2" ;;
            --idle) idle="$2" ;;
            --longest) longest="$2" ;;
            --keys) keys="$2" ;;
            --certificate) take="$2" ;;
            --certificate-password) take_password="$2" ;;
            *) usage ;;
        esac
        shift 2
    done
    [ $# -eq 0 ] && [ -n "$from" ] || usage
    [[ "$port" =~ ^[0-9]{1,5}$ && "$names$kdc" =~ ^[A-Za-z0-9.,:_/-]*$ && "$keys" =~ ^[a-z,-]*$ && "$udp" =~ ^(on|off)$ && "$logon" =~ ^(domain|local)$ && "$idle" =~ $minutes && "$longest" =~ $minutes ]] || { echo "not a port, a name or a switch" >&2; exit 1; }
    if [ "$logon" = domain ]; then
        [ -n "$computer" ] || [ -f "$D/private/computer" ] || { echo "this Mac has no computer account" >&2; exit 1; }
    fi
    # Whoever is connected right now couldn't come back.
    if [ -f "$D/settings" ] && [ "$logon" != "$was" ]; then
        if [ "$logon" = local ]; then
            anyone < <(cat "$D/passwords" 2> /dev/null || true) ||
                { echo "nobody could log on: give yourself a remote password first" >&2; exit 1; }
        else
            anyone < <(sed -n '/^[[:space:]]*#/d; s/^[^=]*=[[:space:]]*//p' "$D/users" 2> /dev/null || true
                dscl . -list /Users AltSecurityIdentities 2> /dev/null | awk '/ PlatformSSO:/ { print $1 }' || true) ||
                { echo "nobody could log on: add your domain account first" >&2; exit 1; }
        fi
    fi

    # Everyone may read the programs, and only root may change them. They are checked where nobody else can.
    mkdir -p "$D"
    chown root:wheel "$D"
    chmod 755 "$D"
    rm -rf "$D/new"
    mkdir -m 755 "$D/new"
    ditto "$from/Session Agent.app" "$D/new/Session Agent.app"
    cp "$from/manager" "$from/connection" "$D/new/"
    cp "$HERE/service.sh" "$D/new/"
    # The console has the programs inside.
    console="${from%/Contents/Resources/service}"
    [ "$console" != "$from" ] || console="$from/macOS RDP Admin Console.app"
    ditto "$console" "$D/new/macOS RDP Admin Console.app"
    ditto "$console/Contents/Resources/service/macOS RDP.app" "$D/new/macOS RDP.app"
    chown -R root:wheel "$D/new"
    chmod -R u=rwX,go=rX "$D/new"
    chmod 755 "$D/new/service.sh"
    app_id="$(plutil -extract CFBundleIdentifier raw "$D/new/Session Agent.app/Contents/Info.plist")"
    [[ "$app_id" =~ ^[A-Za-z0-9.-]+$ ]] || { echo "not an App ID: $app_id" >&2; exit 1; }
    ours "$D/new" "$app_id"
    can_run "$D/new/Session Agent.app"
    # launchd doesn't start programs that macOS still has to ask somebody about, as it does after a download. Whoever
    # installs this has opened the window that they are in.
    xattr -dr com.apple.quarantine "$D/new" 2> /dev/null || true
    # Before anything stops.
    [ -z "$computer" ] || join_with "$D/new/connection" "$computer" "$kdc"
    case "$take" in
        '') ;;
        self) certificate='' ;;
        *) certificate="$(take_certificate "$D/new/connection" "$take" "$take_password")" ;;
    esac
    [[ "$certificate" =~ ^([0-9a-f]{16})?$ ]] || { echo "not a certificate: $certificate" >&2; exit 1; }

    # From the console, whose signature covers it.
    rm -rf "$D/ifd-macrdp.bundle"
    ditto "$D/new/macOS RDP Admin Console.app/Contents/Resources/service/ifd-macrdp.bundle" "$D/ifd-macrdp.bundle"

    # Not when it installs itself.
    if [ "$console" -ef "$CONSOLE" ]; then rm -rf "$D/new/macOS RDP Admin Console.app"; else
        rm -rf "$CONSOLE"
        mv "$D/new/macOS RDP Admin Console.app" "$CONSOLE"
    fi
    rm -rf "$APP"
    mv "$D/new/macOS RDP.app" "$APP"
    rm -rf "$SETUP"

    mkdir -p "$LOGS"
    chown root:wheel "$LOGS"
    chmod 755 "$LOGS"
    if [ -x "$D/manager" ] && [ -f "/Library/LaunchDaemons/$CONNECTION.plist" ]; then
        keep
        trap 'say "the update failed"; back' EXIT
    fi
    uid="$(private)"
    dscl . -read "/Groups/$GROUP" > /dev/null 2>&1 || dseditgroup -o create -r "Remote Desktop Users" "$GROUP"
    [ -f "$D/users" ] || (umask 077; : > "$D/users")
    printf 'logon=%s\nport=%s\nnames=%s\nkdc=%s\nudp=%s\nidle=%s\nlongest=%s\ncertificate=%s\n' "$logon" "$port" "$names" "$kdc" "$udp" "$idle" "$longest" "$certificate" > "$D/settings"
    chmod 644 "$D/settings" "$D/team"
    options=(--computer "$D/private/computer")
    [ "$logon" = domain ] || options=(--passwords "$D/private/passwords")
    [ -z "$names" ] || options+=(--names "$names")
    [ -z "$kdc" ] || [ "$logon" = local ] || options+=(--kdc "$kdc")
    [ "$udp" = off ] || options+=(--udp)
    [ -z "$certificate" ] || options+=(--certificate "$certificate")
    options+=(--idle-minutes "$idle" --session-minutes "$longest")

    for person in 0 $(people); do agent_log "$person"; done
    # launchd opens it as the job's account, which can't make files there.
    touch "$LOGS/connection.log"
    chown "$uid" "$LOGS/connection.log"

    local people=(--users "$D/users")
    [ "$logon" = domain ] || people=(--local)
    file="/Library/LaunchDaemons/$MANAGER.plist"
    job "$file" "$MANAGER" "$D/manager" --run "$RUN" --service-uid "$uid" --service-identifier "$CONNECTION" \
        --agent-identifier "$app_id" --agent-job "$AGENT" "${people[@]}"
    plutil -insert StandardErrorPath -string "$LOGS/manager.log" "$file"

    file="/Library/LaunchDaemons/$CONNECTION.plist"
    job "$file" "$CONNECTION" "$D/connection" --listen "0.0.0.0:$port" "${options[@]}" \
        --cert-dir "$D/private/cert" --run "$RUN" --agent-identifier "$app_id"
    plutil -insert UserName -string "$ACCOUNT" "$file"
    plutil -insert StandardErrorPath -string "$LOGS/connection.log" "$file"

    options=()
    for name in ${keys//,/ }; do options+=("--$name"); done
    file="/Library/LaunchAgents/$AGENT.plist"
    job "$file" "$AGENT" "$D/Session Agent.app/Contents/MacOS/agent" "$RUN" "$uid" ${options[@]+"${options[@]}"}
    plutil -insert LimitLoadToSessionType -json '["Aqua", "LoginWindow"]' "$file"
    plutil -insert EnvironmentVariables -json "{\"MACRDP_LOGS\": \"$LOGS\"}" "$file"

    stop_desktops
    # Nobody gets to a desktop now, until the new ones run.
    [ ! -d "$BEFORE" ] || shown > "$BEFORE/shown"
    rm -rf "$D/Session Agent.app"
    for file in "Session Agent.app" manager connection service.sh; do mv -f "$D/new/$file" "$D/$file"; done
    rmdir "$D/new"
    # Everything else is ready by now, so nobody listens only for a moment.
    gone "system/$CONNECTION"
    start
    trap - EXIT
    echo "The main service is on, on port $port. Logs: $LOGS"
    [ ! -d "$BEFORE" ] || echo "Connect within 10 minutes, or what was there before comes back."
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
    # Its own name, not another way to write it: the links of Platform SSO have that one.
    account="$(id -un "$account")"
    if [ -n "$user" ]; then
        [[ "$user" =~ ^[A-Za-z0-9._-]+@[A-Za-z0-9.-]+$ ]] || { echo "not of the form user@REALM: $user" >&2; exit 1; }
        list="$(awk -F= -v user="$user" '{ name = $1; gsub(/[ \t]/, "", name) } tolower(name) != tolower(user)' "$D/users")"
        (umask 077; printf '%s\n' "$list" "$user = $account" > "$D/users.new")
        mv -f "$D/users.new" "$D/users"
    fi
    dseditgroup -o edit -a "$account" -t user "$GROUP"
    ! [ -d "$LOGS" ] || agent_log "$(id -u "$account")"
}

# Has the program that reads them write the remote passwords, as its own account, and lists who has one for the console. A
# new one comes from standard input: root writes nothing in a folder of that account, where it could have put a link.
passwords() {
    (cd / && sudo -u "$ACCOUNT" "$D/connection" password --passwords "$D/private/passwords" "$@") > "$D/passwords.new" ||
        { rm -f "$D/passwords.new"; exit 1; }
    chmod 644 "$D/passwords.new"
    mv -f "$D/passwords.new" "$D/passwords"
}

password() {
    root
    local account="${1:-}" from="${2:-}" typed again
    person "$account"
    [ -x "$D/connection" ] && [ -d "$D/private" ] || { echo "the main service isn't installed" >&2; exit 1; }
    [ -z "$from" ] || [ -f "$from" ] || { echo "no such file: $from" >&2; exit 1; }
    if [ -z "$from" ]; then
        read -rsp "Remote password for $account, 12 characters or more, and not the Mac's: " typed && echo >&2
        read -rsp "Again: " again && echo >&2
        [ "$typed" = "$again" ] || { echo "they aren't the same" >&2; exit 1; }
    fi
    # As macOS writes it.
    account="$(id -un "$account")"
    if [ -n "$from" ]; then passwords --account "$account" --set < "$from"; else
        printf '%s' "$typed" | passwords --account "$account" --set
    fi
    add "$account"
}

pair() {
    root
    person "${1:-}"
    [ -d "$READER" ] && [ -f "$READERS" ] || reader
    "$D/manager" card pair "$1"
}

reader() {
    root
    [ -d "$D/ifd-macrdp.bundle" ] || { echo "install the main service again: it has no reader" >&2; exit 1; }
    [ ! -e "$READERS" ] || [ "$(head -n 1 "$READERS")" = "$READER_MARK" ] ||
        { echo "$READERS is there already and isn't ours; add the reader to it by hand" >&2; exit 1; }
    mkdir -p "${READER%/*}"
    rm -rf "$READER"
    ditto "$D/ifd-macrdp.bundle" "$READER"
    chown -R root:wheel "$READER"
    printf '%s\n' "$READER_MARK" 'FRIENDLYNAME "macrdp"' 'DEVICENAME /dev/null' "LIBPATH $READER" 'CHANNELID 1' > "$READERS.new"
    chown root:wheel "$READERS.new"
    chmod 644 "$READERS.new"
    mv -f "$READERS.new" "$READERS"
    # It keeps a reader that it has loaded, and ends in no other way. launchd starts it again.
    launchctl kill SIGKILL system/com.apple.ifdreader 2> /dev/null || true
}

forget() {
    root
    local account="${1:-}" uid list
    person "$account"
    uid="$(id -u "$account")"
    list="$(awk -F= -v account="$account" '{ whose = $2; gsub(/[ \t]/, "", whose) } /^[ \t]*#/ || tolower(whose) != tolower(account)' "$D/users")"
    (umask 077; printf '%s\n' "$list" > "$D/users.new")
    mv -f "$D/users.new" "$D/users"
    ! dseditgroup -o checkmember -m "$account" "$GROUP" > /dev/null 2>&1 || dseditgroup -o edit -d "$account" -t user "$GROUP"
    [ ! -f "$D/private/passwords" ] || passwords --account "$account"
    [ ! -e "$CARDS/$uid" ] || "$D/manager" card unpair "$account"
}

awake() {
    root
    pmset -c sleep 0
}

check() {
    [ -x "$D/manager" ] || { echo "The main service isn't installed." >&2; exit 1; }
    "$D/manager" check "$RUN" "$@"
}

usage() { sed -n '2,35s/^# //p' "$0" >&2; exit 2; }

main() {
    local command="${1:-}"
    [ $# -eq 0 ] || shift
    case "$command" in
        on | off | join | request | add | password | pair | reader | forget | back | watch | awake | check) "$command" "$@" ;;
        allow) add "${1:-}" ;;
        *) usage ;;
    esac
}

HERE="$(cd "$(dirname "$0")" && pwd)"
# On one line, because "off" and "on" change this file while it runs.
main "$@"; exit
