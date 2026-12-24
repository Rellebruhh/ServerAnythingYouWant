#!/usr/bin/env bash
# Runs packaging/test.sh with an app on Debian 13, and turns the computer off and on again in
# between. Then runs tests there, also with real containers. This is also the system of the
# Arduino UNO Q, and its Podman is older than the one of Ubuntu 26.04.
#
# Usage: packaging/test-in-virtual-machine.sh PACKAGE NEWER_PACKAGE [TEST]...
#
# Each TEST is a program that cargo has built from crates/sayw/tests. Everything happens in a
# virtual machine. Read virtual-machine.sh for what that needs.
set -euo pipefail

package=$1 newer=$2
shift 2
here=$(dirname "$0")
person=tester
# shellcheck source=packaging/virtual-machine.sh
. "$here/virtual-machine.sh"

make_debian linux-image-cloud-amd64 debian
# QEMU answers questions about names there.
echo "nameserver 10.0.2.3" > "$files/etc/resolv.conf"
printf '[Match]\nType=ether\n[Network]\nDHCP=ipv4\n' > "$files/etc/systemd/network/home.network"
systemctl --quiet --root="$files" enable systemd-networkd
install --mode=755 "$here/test.sh" "$files/opt/test.sh"
install --mode=644 "$package" "$files/opt/old.deb"
install --mode=644 "$newer" "$files/opt/new.deb"
# The tests look for the program, and for a folder of their own, where cargo has put them.
for program in target/debug/sayw "$@"; do
    install -D --mode=755 "$program" "$files$(realpath "$program")"
done
mkdir -p "$files$PWD/target/tmp"
make_disk

use() { as root THROWAWAY=yes APPS=yes /opt/test.sh "$1" /opt/old.deb /opt/new.deb; }

turn_on
use before-restart
as root "uname --kernel-release; podman --version; pasta --version | head -1; /usr/sbin/nft --version"
turn_off
turn_on
use after-restart

as root "
    install -D --owner=$person --mode=600 /root/.ssh/authorized_keys /home/$person/.ssh/authorized_keys
    chown --recursive $person: /home/$person/.ssh '$PWD/target'
    loginctl enable-linger $person"
failed=
for test in "$@"; do
    as "$person" "$(realpath "$test")" --include-ignored || failed="$failed $(basename "$test")"
done
turn_off
if [ -n "$failed" ]; then
    echo "These tests failed on Debian:$failed" >&2
    exit 1
fi
