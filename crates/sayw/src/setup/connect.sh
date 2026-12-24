#!/bin/sh
# Connects the board to a wireless network. Its password is read, because everyone on the
# board can see how a program was started.
set -eu
export LC_ALL=C.UTF-8
name=$1 protection=$2

# Writes a setting to a file. A backslash has a meaning there, and a space at the beginning
# would be lost.
setting() {
    printf '%s=' "$1"
    printf '%s\n' "$2" | sed 's/\\/\\\\/g; s/^ /\\s/'
}

id=$(cat /proc/sys/kernel/random/uuid)
# Tests have a folder of their own.
file=${NETWORKS:-/etc/NetworkManager/system-connections}/$id.nmconnection
umask 077
# With the password in there from the start, it takes seconds to notice that it is wrong.
# If NetworkManager asked for it, it would ask again and again.
{
    printf '[connection]\ntype=wifi\nuuid=%s\n' "$id"
    setting id "$name"
    # The numbers of its bytes, so that nothing in the name can have a meaning.
    printf '[wifi]\nssid='
    printf '%s' "$name" | od -An -v -tu1 | tr -s ' \n' ';' | sed 's/^;//'
    printf '\n'
    if [ -n "$protection" ]; then
        IFS= read -r password
        printf '[wifi-security]\nkey-mgmt=%s\n' "$protection"
        setting psk "$password"
    fi
} > "$file"
nmcli connection load "$file"
nmcli --wait 60 connection up uuid "$id" || {
    nmcli connection delete uuid "$id" || rm "$file"
    exit 1
}
