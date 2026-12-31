#!/bin/sh
set -eu
umask 077
PATH=/usr/bin:/bin:/usr/syno/bin
export PATH

deny() {
    printf 'Status: 403 Forbidden\r\nCache-Control: no-store\r\nContent-Type: text/plain\r\n\r\nOpen TwinSync from DSM over HTTPS as an administrator.\n'
    exit 0
}

[ "${REQUEST_METHOD:-}" = GET ] && [ "${HTTPS:-}" = on ] || deny
user=$(/usr/syno/synoman/webman/modules/authenticate.cgi) || deny
case "$user" in ''|-*|*'
'*) deny ;; esac
gid=$(awk -F: '$1=="administrators" { print $3 }' /etc/group) || deny
case "$gid" in ''|*[!0-9]*) deny ;; esac
[ "$(id -un "$user")" = "$user" ] || deny
groups=$(id -G "$user") || deny
case " $groups " in *" $gid "*) ;; *) deny ;; esac

cd /var/packages/TwinSync/var/data || deny
port=8743
if [ -f port ]; then port=$(cat port) || deny; fi
case "$port" in ''|0*|*[!0-9]*) deny ;; esac
[ "$port" -ge 1024 ] && [ "$port" -le 65535 ] || deny
random_hex() {
    od -An -v -N32 -tx1 /dev/urandom | tr -d ' \n'
}
token=$(random_hex) || deny
nonce=$(random_hex) || deny
[ "${#token}" -eq 64 ] && [ "${#nonce}" -eq 64 ] || deny
case "$token$nonce" in *[!0-9a-f]*) deny ;; esac
find . -maxdepth 1 -type f -name 'login-*' -mmin +1 -exec rm -f {} \;
frame=
if [ "${QUERY_STRING:-}" = window=1 ]; then
    case "${HTTP_HOST:-}" in
        *:*) dsm_port=${HTTP_HOST##*:} ;;
        *) dsm_port=443 ;;
    esac
    case "$dsm_port" in ''|0*|*[!0-9]*) deny ;; esac
    [ "$dsm_port" -le 65535 ] || deny
    find . -maxdepth 1 -type f -name 'frame-*' -mmin +1 -exec rm -f {} \;
    (set -C; printf '%s\n' "$dsm_port" > "frame-$nonce") || deny
    frame="window/$nonce"
fi
(set -C; printf '%s\n' "$user" > "login-$token") || deny

# Use the browser origin, never a Host or forwarded header, as the handoff destination.
printf 'Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Type: text/html; charset=UTF-8\r\n'
printf "Content-Security-Policy: default-src 'none'; script-src 'nonce-%s'; frame-ancestors 'self'\r\n\r\n" "$nonce"
printf '<!doctype html><title>TwinSync</title><script nonce="%s">window.opener=null;location.replace("https://"+location.hostname+":%s/%s#login=%s")</script>\n' "$nonce" "$port" "$frame" "$token"
