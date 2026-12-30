#!/bin/bash
# Changes the Mac's computer account in Active Directory with the rights of a domain user who may, as joining any
# computer to a domain does. For the setup window; not for root.
#   domain.sh join --realm R --admin U --account A --name N [--kdc host] [--services S,S]
#                   makes the account A for the Mac N, or takes over the one that N had. It gets those of the service
#                   names that nobody has, and "held=<name> <account>" is printed for the others
#   domain.sh take --realm R --admin U --account A [--kdc host] --services S,S
#                   gives the service names to A, whoever has them, and prints "from=<name> <account>"
#   domain.sh give --realm R --admin U --name N [--kdc host] --services S,S
#                   the same for the account that ktpass made a keytab for
# The first line of the standard input is the password of U. With "join" the second is the account's new password.
# "dc=<host>" is printed too: the other domain controllers hear of the change later.
set -euo pipefail
umask 077
export LC_ALL=C
die() { echo "$*" >&2; exit 1; }

command="${1:-}" realm='' admin='' account='' name='' kdc='' services=''
[ $# -eq 0 ] || shift
while [ $# -ge 2 ]; do
    case "$1" in
        --realm) realm="$2" ;;
        --admin) admin="$2" ;;
        --account) account="$2" ;;
        --name) name="$2" ;;
        --kdc) kdc="$2" ;;
        --services) services="$2" ;;
        *) die "what is $1?" ;;
    esac
    shift 2
done
# They become a part of LDAP filters and of names in the directory.
plain() { case "$2" in *[!A-Za-z0-9./,_-]*) die "$1 has characters that can't be used" ;; esac; }
plain realm "$realm"; plain account "$account"; plain name "$name"; plain services "$services"; plain kdc "$kdc"
case "$command" in
    join) [ -n "$realm" ] && [ -n "$admin" ] && [ -n "$account" ] && [ -n "$name" ] ;;
    take) [ -n "$realm" ] && [ -n "$admin" ] && [ -n "$account" ] && [ -n "$services" ] ;;
    give) [ -n "$realm" ] && [ -n "$admin" ] && [ -n "$name" ] && [ -n "$services" ] ;;
    *) false ;;
esac || { sed -n '2,13s/^# //p' "$0" >&2; exit 2; }
IFS= read -r secret || die "no password"
new=''
[ "$command" != join ] || IFS= read -r new || die "no password for the account"

# The ticket is only for this, and the person's own tickets aren't touched.
W="$(mktemp -d)"
export KRB5_CONFIG="$W/krb5.conf" KRB5CCNAME="FILE:$W/ticket"
trap 'kdestroy > /dev/null 2>&1 || true; rm -rf "$W"' EXIT

# All that follows is asked of one domain controller.
candidates="$kdc"
[ -n "$kdc" ] || candidates="$(host -t SRV "_ldap._tcp.dc._msdcs.$realm" 2>/dev/null | sed -n 's/.* SRV record //p' | sort -n | awk '{ sub(/\.$/, "", $4); print $4 }')"
dc=''
for candidate in $candidates; do
    about="$(ldapsearch -x -LLL -o nettimeout=5 -H "ldap://$candidate" -s base -b '' dnsHostName defaultNamingContext 2>/dev/null)" || continue
    dc="$(sed -n 's/^dnsHostName: //p' <<< "$about")"
    base="$(sed -n 's/^defaultNamingContext: //p' <<< "$about")"
    break
done
[ -n "$dc" ] || die "no domain controller answers"
printf '[libdefaults]\n default_realm = %s\n rdns = false\n[realms]\n %s = {\n  kdc = %s\n }\n[domain_realm]\n %s = %s\n' \
    "$realm" "$realm" "$dc" "$dc" "$realm" > "$W/krb5.conf"

# EXAMPLE\ann, ann@example.com and ann are the same.
admin="${admin##*\\}"
case "$admin" in
    *@*) if [ "$(tr a-z A-Z <<< "${admin##*@}")" = "$realm" ]; then admin="${admin%@*}@$realm"; fi ;;
    *) admin="$admin@$realm" ;;
esac
# Only macOS's kinit would make it the person's own ticket.
own=()
[ "$(uname)" != Darwin ] || own=(--no-change-default)
printf '%s\n' "$secret" | kinit --password-file=STDIN ${own[@]+"${own[@]}"} -l 10m -c "$KRB5CCNAME" "$admin" > /dev/null 2> "$W/error" ||
    die "can't log on as $admin: $(grep . "$W/error" | tail -1)"
secret=''

# Encrypted: the directory takes passwords in no other way.
ldap() { local program="$1"; shift; "$program" -Q -N -Y GSSAPI -O minssf=56 -H "ldap://$dc" "$@"; }
# find <scope> <base> <filter> <attribute> puts what is found into $found. Not through a pipe, in which a failure would
# look like nothing found.
find() {
    found="$(ldap ldapsearch -LLL -o ldif-wrap=no -s "$1" -b "$2" "$3" "$4" 2> "$W/error")" ||
        die "the directory doesn't answer: $(tail -1 "$W/error")"
}
# find_one <filter> <attribute> also puts the account into $dn and $who, which are empty if there is none. $dn is as LDIF
# has it, so that it can go back into LDIF: "dn: ..." or, in base64, "dn:: ...".
find_one() {
    find sub "$base" "$1" sAMAccountName
    dn="$(sed -n '/^dn:/p' <<< "$found")"
    who="$(sed -n 's/^sAMAccountName: //p' <<< "$found")"
    [ "$(sed -n '$=' <<< "$dn")" -le 1 ] || die "several accounts fit $1"
}
change() { ldap ldapmodify > /dev/null 2> "$W/error"; }
why() { grep -v '^$' "$W/error" | tail -2 | tr '\n' ' '; }
# service <dn> add|delete <name>
service() { printf '%s\nchangetype: modify\n%s: servicePrincipalName\nservicePrincipalName: %s\n' "$1" "$2" "$3" | change; }

# To the account $1.
move() {
    local to="$1" service problem
    for service in ${services//,/ }; do
        find_one "(servicePrincipalName=$service)"
        [ "$dn" != "$to" ] || continue
        [ -z "$dn" ] || service "$dn" delete "$service" || die "$service can't be taken from $who: $(why)"
        if ! service "$to" add "$service"; then
            problem="$(why)"
            [ -z "$dn" ] || service "$dn" add "$service" ||
                die "$service belongs to nobody now, and has to go back to $who by hand: $problem"
            die "$service can't be given to the account: $problem"
        fi
        [ -z "$dn" ] || echo "from=$service $who"
    done
}

join() {
    local to password place service has
    # As the directory wants it: in quotes, in UTF-16.
    password="$(printf '"%s"' "$new" | iconv -f UTF-8 -t UTF-16LE | base64 | tr -d '\n')"
    find_one "(sAMAccountName=$account\$)"
    to="$dn"
    if [ -n "$to" ]; then
        find sub "$base" "(sAMAccountName=$account\$)" dNSHostName
        has="$(sed -n 's/^dNSHostName: //p' <<< "$found" | tr A-Z a-z)"
        # Somebody's computer would lose the domain.
        [ "$has" = "$(tr A-Z a-z <<< "$name")" ] || die "the account $account is another computer's: ${has:-without a name}"
        printf '%s\nchangetype: modify\nreplace: unicodePwd\nunicodePwd:: %s\n-\nreplace: userAccountControl\nuserAccountControl: 4096\n-\nreplace: msDS-SupportedEncryptionTypes\nmsDS-SupportedEncryptionTypes: 16\n' \
            "$to" "$password" | change || die "can't change the account $account: $(why)"
    else
        # Where new computers go in this domain.
        find base "<WKGUID=aa312825768811d1aded00c04fd8d5cd,$base>" '(objectClass=*)' name
        place="$(sed -n 's/^dn: //p' <<< "$found")"
        [ -n "$place" ] || die "the domain doesn't say where computers go"
        to="dn: CN=$account,$place"
        printf '%s\nchangetype: add\nobjectClass: computer\nsAMAccountName: %s$\nuserAccountControl: 4096\ndNSHostName: %s\nmsDS-SupportedEncryptionTypes: 16\nunicodePwd:: %s\n' \
            "$to" "$account" "$name" "$password" | change || die "can't make the account $account: $(why)"
    fi
    for service in ${services//,/ }; do
        find_one "(servicePrincipalName=$service)"
        if [ -z "$dn" ]; then
            service "$to" add "$service" || die "$service can't be given to the account: $(why)"
        elif [ "$who" != "$account\$" ]; then
            echo "held=$service $who"
        fi
    done
}

case "$command" in
    join) join ;;
    take)
        find_one "(sAMAccountName=$account\$)"
        [ -n "$dn" ] || die "the domain has no account $account"
        move "$dn" ;;
    give)
        find_one "(userPrincipalName=TERMSRV/$name@$realm)"
        [ -n "$dn" ] || die "the domain has no account of a keytab for $name"
        move "$dn" ;;
esac
echo "dc=$dc"
