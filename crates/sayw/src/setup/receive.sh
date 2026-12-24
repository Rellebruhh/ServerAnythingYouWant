#!/bin/sh
# Takes a package, and says where it is and what it is.
set -eu
export LC_ALL=C
# An earlier setup may have been interrupted.
find -H "${TMPDIR:-/tmp}" -maxdepth 1 -name 'sayw-setup.*' -user "$(id -u)" -exec rm -r {} +
folder=$(mktemp -d --tmpdir sayw-setup.XXXXXX)
trap 'rm -r "$folder"' EXIT
cat > "$folder/sayw.deb"
echo "folder=$folder"
echo "size=$(wc -c < "$folder/sayw.deb")"
dpkg-deb --field "$folder/sayw.deb" Package Version Architecture | sed 's/: /=/'
trap - EXIT
