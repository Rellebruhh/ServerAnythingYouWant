#!/usr/bin/env bash
# Builds a package for Debian and Ubuntu, for the kind of processor that this computer
# has. Says at the end where it is.
#
# Usage: packaging/build.sh [VERSION]
#
# Another version than the program's own is only for testing upgrades.
set -euo pipefail
umask 022
export LC_ALL=C
cd "$(dirname "$0")/.."

own_version=$(cargo pkgid --locked --package sayw)
own_version=${own_version##*#}
version=${1:-$own_version}
if [ "$(dpkg-parsechangelog --file packaging/changelog --show-field Version)" != "$own_version" ]; then
    echo "packaging/changelog doesn't start with version $own_version" >&2
    exit 1
fi

# The same code should give the same package, wherever and whenever it is built.
SOURCE_DATE_EPOCH=$(git log -1 --format=%ct)
export SOURCE_DATE_EPOCH
about_rust() { rustc --version --verbose | sed -n "s/^$1: //p"; }
rust=$(rustc --print sysroot)
libraries=${CARGO_HOME:-$HOME/.cargo}
flags=(
    "--remap-path-prefix=$PWD=/sayw"
    "--remap-path-prefix=$libraries=/cargo"
    # Where the source code of Rust is installed, its paths would be real ones.
    "--remap-path-prefix=$rust/lib/rustlib/src/rust=/rustc/$(about_rust commit-hash)"
)
CARGO_ENCODED_RUSTFLAGS=$(IFS=$'\x1f' && echo "${flags[*]}")
export CARGO_ENCODED_RUSTFLAGS CFLAGS="-ffile-prefix-map=$libraries=/cargo"
cargo build --release --locked --package sayw --target-dir target
if grep --quiet --text --fixed-strings "$HOME" target/release/sayw; then
    echo "the program says who built it: it contains $HOME" >&2
    exit 1
fi

work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
files=$work/files
install -D --mode=755 target/release/sayw "$files/usr/bin/sayw"
install -D --mode=644 packaging/sayw.service "$files/usr/lib/systemd/user/sayw.service"
install -D --mode=644 packaging/70-sayw.rules "$files/usr/lib/udev/rules.d/70-sayw.rules"
install -D --mode=644 packaging/sayw.desktop "$files/usr/share/applications/sayw.desktop"
install -D --mode=644 packaging/sayw.metainfo.xml \
    "$files/usr/share/metainfo/io.github.rellebruhh.sayw.metainfo.xml"
install -D --mode=644 ui/icon.svg "$files/usr/share/icons/hicolor/scalable/apps/sayw.svg"

mkdir -p "$files/usr/share/man/man1"
gzip -9n < packaging/sayw.1 > "$files/usr/share/man/man1/sayw.1.gz"

documents=$files/usr/share/doc/sayw
mkdir -p "$documents"
install --mode=644 packaging/copyright "$documents/copyright"
packaging/licences.py "$(about_rust host)" | gzip -9n > "$documents/libraries.txt.gz"
gzip -9n < "$rust/share/doc/rust/COPYRIGHT-library.html" > "$documents/rust-library.html.gz"
gzip -9n < packaging/changelog > "$documents/changelog.gz"

mkdir "$files/DEBIAN" "$work/debian"
install --mode=755 packaging/scripts/* "$files/DEBIAN/"
(cd "$files" && find usr -type f -print0 | sort -z | xargs -0 md5sum > DEBIAN/md5sums)

# The oldest versions of the system's libraries that the program works with.
printf 'Source: sayw\n\nPackage: sayw\nArchitecture: any\n' > "$work/debian/control"
needs=$(cd "$work" && dpkg-shlibdeps -O files/usr/bin/sayw)
architecture=$(dpkg --print-architecture)
cat > "$files/DEBIAN/control" <<CONTROL
Package: sayw
Version: $version
Architecture: $architecture
Maintainer: Rellebruhh <113329088+Rellebruhh@users.noreply.github.com>
Installed-Size: $(du --summarize --apparent-size --block-size=1024 "$files/usr" | cut -f1)
Depends: ${needs#shlibs:Depends=}, dbus-user-session, libpam-systemd, systemd (>= 254)
Recommends: nftables, passt, podman (>= 5), polkitd, uidmap, xdg-utils
Suggests: adb, openssh-client
Section: net
Priority: optional
Homepage: https://github.com/Rellebruhh/ServerAnythingYouWant
Description: turn a device you already own into a home server
 ServerAnythingYouWant runs your own websites and apps on a computer or small
 board that you already have, so that you don't have to rent a server.
 .
 It checks how much RAM the device can spare, and holds each server to the
 amount that you choose. Apps can't reach your home network. Your other devices
 can open your servers once you have paired them, over an encrypted connection.
 With your own Tailscale account, you can make a server public.
 .
 Websites need nothing else. Apps and public servers need the recommended
 packages. Setting up an Arduino UNO Q over USB needs adb.
CONTROL

find "$files" -exec touch --no-dereference --date="@$SOURCE_DATE_EPOCH" {} +
package=target/package/sayw_${version}_$architecture.deb
mkdir -p target/package
# Every version of dpkg that matters can read xz.
dpkg-deb --root-owner-group -Zxz --build "$files" "$package" >&2
echo "$package"
