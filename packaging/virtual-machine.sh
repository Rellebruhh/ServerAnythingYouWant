# Runs Debian 13 in a virtual machine. This is also the system of the Arduino UNO Q. For the
# scripts here that need a computer to turn off and on, or to throw away.
#
# They need mmdebstrap, qemu-system-x86, the administrator's rights, and a processor that can
# run virtual machines.
# shellcheck shell=bash

work=$(mktemp -d)
# What will be on its disk.
files=$work/files
# Which ports of this computer lead there. The first one is the way in for `as`.
ports=hostfwd=tcp:127.0.0.1:2222-:22
machine=

# Installs Debian with these packages, separated by commas.
make_debian() {
    local have=apparmor,apt,ca-certificates,curl,dbus,dbus-user-session,libpam-systemd,procps
    have=$have,systemd,systemd-sysv,busybox-static,iproute2,openssh-server
    mmdebstrap --quiet --variant=minbase --include="$have,$1" \
        --keyring=/usr/share/keyrings/debian-archive-keyring.gpg \
        trixie "$files" https://deb.debian.org/debian
    echo "/dev/vda / ext4 defaults 0 0" > "$files/etc/fstab"
    echo "$2" > "$files/etc/hostname"
    echo "127.0.0.1 localhost $2" > "$files/etc/hosts"
    ssh-keygen -q -t ed25519 -N "" -f "$work/key"
    install -D --mode=600 "$work/key.pub" "$files/root/.ssh/authorized_keys"
}

make_disk() {
    truncate --size=12G "$work/disk"
    mke2fs -q -t ext4 -d "$files" "$work/disk"
}

# Runs a command there, as this person.
as() {
    local who=$1
    shift
    ssh -q -i "$work/key" -p 2222 -o BatchMode=yes -o ConnectTimeout=5 \
        -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null "$who@127.0.0.1" "$@"
}

wait_until_it_runs() {
    for _ in {1..120}; do
        if as root true; then return; fi
        kill -0 "$machine" || break
        sleep 1
    done
    echo "Debian didn't start:" >&2
    tail --lines=50 "$work/console" >&2
    exit 1
}

# Any options are for QEMU.
turn_on() {
    qemu-system-x86_64 -enable-kvm -cpu host -smp "$(nproc)" -m 8G -display none \
        -serial "file:$work/console" -drive "file=$work/disk,format=raw,if=virtio" \
        -nic "user,model=virtio-net-pci,$ports" \
        -kernel "$files/vmlinuz" -initrd "$files/initrd.img" \
        -append "root=/dev/vda rw console=ttyS0 net.ifnames=0" "$@" &
    machine=$!
    wait_until_it_runs
}

turn_off() {
    # This also ends the connection, which is an error here.
    as root systemctl poweroff || true
    wait "$machine"
    machine=
}

clean_up() {
    local code=$?
    [ -n "$machine" ] || return "$code"
    if [ "$code" != 0 ]; then
        echo "This is what Debian says:" >&2
        as root journalctl --boot --no-pager --lines=200 >&2 || true
    fi
    kill "$machine"
    return "$code"
}
trap clean_up EXIT
