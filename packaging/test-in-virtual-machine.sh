#!/usr/bin/env bash
# Runs packaging/test.sh with an app on Debian 13, and turns the computer off and on again in
# between. Then runs tests there, also with real containers. This is also the system of the
# Arduino UNO Q, and its Podman is older than the one of Ubuntu 26.04.
#
# Usage: packaging/test-in-virtual-machine.sh PACKAGE NEWER_PACKAGE [TEST]...
#
# Each TEST is a program that cargo has built from crates/sayw/tests. Everything happens in a
# virtual machine. That needs mmdebstrap, qemu-system-x86, the administrator's rights, and a
# processor that can run virtual machines.
set -euo pipefail

package=$1 newer=$2
shift 2
here=$(dirname "$0")
work=$(mktemp -d)
files=$work/files
person=tester
machine=

# Every person has the first ones. The others are for the tests, and to get in from here.
have=apparmor,apt,ca-certificates,curl,dbus,dbus-user-session,libpam-systemd,procps,systemd
have=$have,systemd-sysv,busybox-static,iproute2,linux-image-cloud-amd64,openssh-server
mmdebstrap --quiet --variant=minbase --include="$have" \
    --keyring=/usr/share/keyrings/debian-archive-keyring.gpg \
    trixie "$files" https://deb.debian.org/debian
echo "/dev/vda / ext4 defaults 0 0" > "$files/etc/fstab"
echo "debian" > "$files/etc/hostname"
echo "127.0.0.1 localhost debian" > "$files/etc/hosts"
# QEMU answers questions about names there.
echo "nameserver 10.0.2.3" > "$files/etc/resolv.conf"
printf '[Match]\nType=ether\n[Network]\nDHCP=ipv4\n' > "$files/etc/systemd/network/home.network"
systemctl --quiet --root="$files" enable systemd-networkd
ssh-keygen -q -t ed25519 -N "" -f "$work/key"
install -D --mode=600 "$work/key.pub" "$files/root/.ssh/authorized_keys"
install --mode=755 "$here/test.sh" "$files/opt/test.sh"
install --mode=644 "$package" "$files/opt/old.deb"
install --mode=644 "$newer" "$files/opt/new.deb"
# The tests look for the program, and for a folder of their own, where cargo has put them.
for program in target/debug/sayw "$@"; do
    install -D --mode=755 "$program" "$files$(realpath "$program")"
done
mkdir -p "$files$PWD/target/tmp"
truncate --size=12G "$work/disk"
mke2fs -q -t ext4 -d "$files" "$work/disk"

as() {
    local who=$1
    shift
    ssh -q -i "$work/key" -p 2222 -o BatchMode=yes -o ConnectTimeout=5 \
        -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null "$who@127.0.0.1" "$@"
}

turn_on() {
    qemu-system-x86_64 -enable-kvm -cpu host -smp "$(nproc)" -m 8G -display none \
        -serial "file:$work/console" -drive "file=$work/disk,format=raw,if=virtio" \
        -nic user,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:2222-:22 \
        -kernel "$files/vmlinuz" -initrd "$files/initrd.img" \
        -append "root=/dev/vda rw console=ttyS0" &
    machine=$!
    for _ in {1..120}; do
        if as root true; then return; fi
        kill -0 "$machine" || break
        sleep 1
    done
    echo "Debian didn't start:" >&2
    tail --lines=50 "$work/console" >&2
    exit 1
}

turn_off() {
    # This also ends the connection, which is an error here.
    as root systemctl poweroff || true
    wait "$machine"
    machine=
}

trap '[ -z "$machine" ] || kill "$machine"' EXIT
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
