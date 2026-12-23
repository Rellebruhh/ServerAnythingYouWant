#!/usr/bin/env bash
# Runs packaging/test.sh in a fresh system of its own, and turns that off and on again in
# between.
#
# Usage: packaging/test-in-machine.sh SYSTEM PACKAGE NEWER_PACKAGE
#
# SYSTEM is trixie (Debian 13), noble (Ubuntu 24.04) or resolute (Ubuntu 26.04). It needs
# mmdebstrap, systemd-container and the administrator's rights.
set -euo pipefail

system=$1 package=$2 newer=$3
files=/var/lib/machines/$system
here=$(dirname "$0")

case "$system-$(dpkg --print-architecture)" in
trixie-*) mirror=https://deb.debian.org/debian keys=debian-archive-keyring.gpg ;;
*-amd64) mirror=http://archive.ubuntu.com/ubuntu keys=ubuntu-archive-keyring.gpg ;;
*) mirror=http://ports.ubuntu.com/ubuntu-ports keys=ubuntu-archive-keyring.gpg ;;
esac

# Every person has these. All else has to come with the package.
have=apt,ca-certificates,curl,dbus,dbus-user-session,libpam-systemd,procps,systemd,systemd-sysv
# Only main and universe, as on a new Ubuntu.
parts=main
[ "$system" = trixie ] || parts=main,universe
mmdebstrap --quiet --variant=minbase --include="$have" --components="$parts" \
    --keyring="/usr/share/keyrings/$keys" "$system" "$files" "$mirror"
# It shares this computer's network, so it mustn't manage that. Without "Timezone=off",
# it would also share a file that the package "tzdata" replaces.
ln -s /dev/null "$files/etc/systemd/system/systemd-networkd.service"
install --mode=755 "$here/test.sh" "$files/opt/test.sh"
install --mode=644 "$package" "$files/opt/old.deb"
install --mode=644 "$newer" "$files/opt/new.deb"
mkdir -p /etc/systemd/nspawn
cat > "/etc/systemd/nspawn/$system.nspawn" <<'SETTINGS'
[Exec]
PrivateUsers=no
Timezone=off
[Network]
VirtualEthernet=no
SETTINGS

turn_on() {
    machinectl start "$system"
    for _ in {1..150}; do
        if systemd-run --quiet --machine="$system" --wait true 2>/dev/null; then return; fi
        sleep 0.2
    done
    echo "$system didn't start" >&2
    exit 1
}

turn_off() {
    machinectl poweroff "$system"
    for _ in {1..300}; do
        if ! machinectl show "$system" >/dev/null 2>&1; then return; fi
        sleep 0.2
    done
    echo "$system didn't turn off" >&2
    exit 1
}

run_part() {
    systemd-run --quiet --machine="$system" --pipe --wait --setenv=THROWAWAY=yes \
        /opt/test.sh "$1" /opt/old.deb /opt/new.deb
}

turn_on
run_part before-restart
turn_off
turn_on
run_part after-restart
turn_off
