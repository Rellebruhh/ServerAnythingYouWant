#!/bin/sh
# Says what this board is like, one thing on each line. Changes nothing.
export LC_ALL=C

tell() {
    printf '%s=%s\n' "$1" "$(shift && "$@" 2>/dev/null | head -n 1)"
}

me=$(id -un)
tell user id -un
tell architecture dpkg --print-architecture
# Such as "arduino NP 1970-01-01 0 99999 7 -1".
tell password passwd --status
tell sudo sudo -n echo free
tell sayw dpkg-query --show --showformat='${db:Status-Status} ${Version}' sayw
tell lingers loginctl show-user "$me" --property=Linger --value
tell route ip route show default
tell route6 ip -6 route show default
