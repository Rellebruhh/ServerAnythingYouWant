#!/usr/bin/env bash
# Sets up a board like a new Arduino UNO Q, the way people do it. It is connected to this
# computer with a cable. Its account has no password yet, it is on no network, and it doesn't
# know the time. Turns it off and on again afterwards, and also signs in over the network.
#
# Usage: packaging/test-setup.sh PACKAGE NEWER_PACKAGE
#
# The board is a virtual machine. Read virtual-machine.sh for what that needs, and Android's
# tool "adb". This computer gets an account and the package, so it has to be one that is
# thrown away afterwards. To say that it is, set THROWAWAY=yes.
set -euo pipefail

if [ "${THROWAWAY:-}" != yes ] || [ "$(id -u)" != 0 ]; then
    echo "This changes the whole computer. Read the beginning of $0 first." >&2
    exit 1
fi
package=$(realpath "$1") newer=$(realpath "$2")
# shellcheck source=packaging/virtual-machine.sh
. "$(dirname "$0")/virtual-machine.sh"
# Android's tool looks for a device here, and calls it so.
ports=$ports,hostfwd=tcp:127.0.0.1:5555-:5555
serial=emulator-5554
person=tester
board_password="board password"
network="Café: second floor (left)"
# In some places, a space at the beginning and a backslash have a meaning.
network_password=' network \ password'

step() { printf '\n== %s\n' "$*"; }

# Waits until a command succeeds.
soon() {
    for _ in {1..300}; do
        if "$@" >/dev/null 2>&1; then return; fi
        sleep 0.2
    done
    echo "This never worked: $*" >&2
    "$@"
}

# What the person types in a terminal.
as_person() {
    local folder
    folder=/run/user/$(id -u "$person")
    setpriv --reuid="$person" --regid="$person" --init-groups --reset-env \
        env XDG_RUNTIME_DIR="$folder" DBUS_SESSION_BUS_ADDRESS="unix:path=$folder/bus" "$@"
}

make_board() {
    # The same as in Arduino's own recipe for the board.
    chroot "$files" sh -c "
        useradd --create-home --shell /bin/bash --user-group --groups sudo arduino
        passwd --delete arduino
        chage --lastday 0 arduino"
    # The second radio belongs to the router.
    cat > "$files/etc/NetworkManager/conf.d/board.conf" <<'CONF'
[main]
auth-polkit=false
[keyfile]
unmanaged-devices=interface-name:eth*;interface-name:wlan1
CONF
    # Whoever has the board in their hands may choose the first password.
    install --mode=755 /dev/stdin "$files/usr/local/bin/arduino-passwd" <<'SCRIPT'
#!/bin/bash
read -s password
printf 'arduino:%s\n' "$password" | chpasswd
SCRIPT
    install --mode=440 /dev/stdin "$files/etc/sudoers.d/arduino-passwd" \
        <<< '#1000 ALL=(ALL) NOPASSWD: /usr/local/bin/arduino-passwd'
    # Arduino has changed the program so that it does these things by itself.
    ln -sf /dev/null "$files/etc/systemd/system/adbd.service"
    mkdir -p "$files/data/local"
    ln -s /tmp "$files/data/local/tmp"
    cat > "$files/etc/systemd/system/board-adbd.service" <<'UNIT'
[Service]
User=arduino
UMask=0002
WorkingDirectory=~
ExecStart=/usr/lib/android-sdk/platform-tools/adbd
Restart=always
RestartSec=1
[Install]
WantedBy=multi-user.target
UNIT
    systemctl --quiet --root="$files" enable board-adbd.service
}

# What is around the board: the cable to this computer, and a router that leads to the
# internet and has a wireless network. That is in a network namespace of its own.
make_home() {
    cat > "$files/etc/hostapd.conf" <<CONF
interface=wlan1
driver=nl80211
hw_mode=g
channel=1
utf8_ssid=1
ssid2="$network"
wpa=2
wpa_key_mgmt=WPA-PSK
rsn_pairwise=CCMP
wpa_passphrase=$network_password
bss=wlan1_guests
ssid=Guests
CONF
    install --mode=755 /dev/stdin "$files/opt/home.sh" <<'SCRIPT'
#!/bin/sh
set -eux
if [ "${1:-}" != router ]; then
    # Boards have no battery, so they forget the time when they are off.
    date --set="6 months ago"
    sysctl net.ipv6.conf.eth0.disable_ipv6=1
    ip address add 10.0.2.15/24 dev eth0
    ip link set eth0 up
    modprobe mac80211_hwsim radios=2
    ip netns add home
    ip link set eth1 netns home
    iw phy "$(cat /sys/class/net/wlan1/phy80211/name)" set netns name home
    exec ip netns exec home "$0" router
fi
ip link set lo up
ip address add 10.0.3.15/24 dev eth1
ip link set eth1 up
ip route add default via 10.0.3.2
sysctl net.ipv4.ip_forward=1
nft 'add table ip home
add chain ip home out { type nat hook postrouting priority srcnat; }
add rule ip home out oifname eth1 masquerade'
hostapd -B /etc/hostapd.conf
ip address add 192.168.77.1/24 dev wlan1
exec dnsmasq --keep-in-foreground --conf-file=/dev/null --port=0 --interface=wlan1 \
    --dhcp-range=192.168.77.10,192.168.77.99 --dhcp-leasefile=/run/home-leases \
    --dhcp-option=option:router,192.168.77.1 --dhcp-option=option:dns-server,10.0.3.3
SCRIPT
    cat > "$files/etc/systemd/system/home.service" <<'UNIT'
[Unit]
Before=NetworkManager.service
[Service]
ExecStart=/opt/home.sh
[Install]
WantedBy=multi-user.target
UNIT
    systemctl --quiet --root="$files" enable home.service
    rm -f "$files/etc/resolv.conf"
}

# With as little RAM as the smallest UNO Q, and without a screen.
turn_board_on() {
    turn_on -m 2G -vga none -nic user,model=virtio-net-pci,net=10.0.3.0/24
}

# Starts the setup. What it says and what is typed go through pipes, one after the other.
mkfifo "$work/typed" "$work/said"
begin_setup() {
    as_person sayw setup --usb "/home/$person/usb" "$@" < "$work/typed" > "$work/said" 2>&1 &
    setup=$!
    exec 3> "$work/typed" 4< "$work/said"
}

# Shows what the setup says, up to a line with this text.
until_it_says() {
    while IFS= read -r -t 900 line <&4; do
        printf '%s\n' "$line"
        case $line in *"$1"*) return ;; esac
    done
    echo "It never said: $1" >&2
    exit 1
}

answer() {
    until_it_says "$1"
    printf '%s\n' "$2" >&3
}

# Types the number of the network. If it isn't in the list yet, this searches again.
choose_network() {
    local number=
    for _ in {1..10}; do
        until_it_says "These are nearby"
        until [[ $line = *"Type the number"* ]]; do
            until_it_says ""
            [[ $line != *"  $network" ]] || number=$(awk '{print $1}' <<< "$line")
        done
        printf '%s\n' "$number" >&3
        if [ -n "$number" ]; then return; fi
    done
    echo "The network never showed up" >&2
    exit 1
}

finish_setup() {
    exec 3>&-
    cat <&4
    wait "$setup"
}

# Neither the package nor a password may stay on the board.
nothing_is_left_behind() {
    local left
    left=$(as root find /tmp -maxdepth 1 -name "'sayw-setup.*'")
    if [ -n "$left" ]; then
        echo "The setup has left this on the board: $left" >&2
        exit 1
    fi
    as root journalctl --boot --no-pager > "$work/journal"
    if grep --fixed-strings --regexp="$board_password" --regexp="$network_password" "$work/journal"; then
        echo "The board has written down a password" >&2
        exit 1
    fi
    # Everyone on this computer could use the board through it.
    if pgrep adb; then
        echo "Android's tool is still running" >&2
        exit 1
    fi
}

# Only the person who has paired the board can open its servers here.
page() {
    local address
    address=$(as_person sayw devices | sed -n 's|^  my-site .*http://||p')
    as_person curl --silent --fail --max-time 2 "http://$address"
}
site_works() { [ "$(page)" = "My site" ]; }

step "Make the board"
# The last ones are for what is around it.
have=adbd,linux-image-amd64,network-manager,sudo,systemd-timesyncd,wpasupplicant
make_debian "$have,dnsmasq-base,hostapd,iw,nftables" uno-q
make_board
make_home
make_disk
turn_board_on
as root "uname --kernel-release; date; ip route; passwd --status arduino"

step "Make the account of a person"
apt-get install --yes --no-install-recommends "$package"
useradd --create-home --shell /bin/bash "$person"
loginctl enable-linger "$person"
soon as_person systemctl --user show-environment
install --mode=644 "$package" "/home/$person/sayw.deb"
install --mode=644 "$newer" "/home/$person/newer.deb"
# The cable isn't real, so this says what Linux would.
usb=/home/$person/usb/1-1
as_person mkdir -p "$usb"
as_person tee "$usb/idVendor" <<< 2341
as_person tee "$usb/idProduct" <<< 0078
as_person tee "$usb/serial" <<< "$serial"

step "Someone else pretends to be the helper that Android's tool talks to"
setpriv --reuid=nobody --regid=nogroup --clear-groups python3 - <<'SCRIPT' &
import socketserver
class Helper(socketserver.BaseRequestHandler):
    def handle(self):
        while self.request.recv(4096):
            self.request.sendall(b"OKAY")
socketserver.ThreadingTCPServer(("127.0.0.1", 5037), Helper).serve_forever()
SCRIPT
impostor=$!
soon bash -c "exec 3<> /dev/tcp/127.0.0.1/5037"

step "Set up the new board"
begin_setup --package "/home/$person/sayw.deb"
answer "New password:" "$board_password"
answer "Repeat it:" "$board_password"
choose_network
answer "Password of $network:" "not the password"
until_it_says "couldn't connect"
choose_network
answer "Password of $network:" "$network_password"
until_it_says "It is connected"
until_it_says "Installing sayw"
until_it_says "uno-q is ready"
finish_setup
nothing_is_left_behind
kill "$impostor"

step "Run a website on it"
as_person mkdir "/home/$person/my-site"
as_person tee "/home/$person/my-site/index.html" <<< "My site"
as_person sayw run my-site "/home/$person/my-site" --ram 128MB --on uno-q
soon site_works

step "Turn it off and on again"
turn_off
turn_board_on
soon site_works
as_person sayw devices

step "Set it up again, when there is nothing left to do"
begin_setup
until_it_says "uno-q is ready"
finish_setup

step "The same through a helper that is already running"
as_person adb start-server
begin_setup
until_it_says "uno-q is ready"
finish_setup
as_person adb devices
as_person adb kill-server

step "Upgrade it over the network"
as root "install -D --owner=arduino --mode=600 /root/.ssh/authorized_keys /home/arduino/.ssh/authorized_keys
    chown arduino: /home/arduino/.ssh"
ssh_folder=/home/$person/.ssh
as_person mkdir --mode=700 "$ssh_folder"
install --owner="$person" --mode=600 "$work/key" "$ssh_folder/key"
as_person tee "$ssh_folder/config" <<CONF
Host board
    HostName 127.0.0.1
    Port 2222
    User arduino
    IdentityFile ~/.ssh/key
    StrictHostKeyChecking accept-new
CONF
begin_setup board --package "/home/$person/newer.deb"
answer "Password of arduino" "$board_password"
until_it_says "Installing sayw"
until_it_says "uno-q is ready"
finish_setup
nothing_is_left_behind
soon site_works
turn_off
printf '\nEverything worked.\n'
