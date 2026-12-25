#!/bin/bash
# Builds the app for phones and for the emulator. Needs the variables that android/compilers.sh
# prints. See android/pack.sh for the key that it is signed with.
# Usage: android/app/build.sh APP.apk
set -euo pipefail

app=$1
here=$(dirname "$0")
content=$(mktemp --directory)
trap 'rm --recursive "$content"' EXIT

# Where it was built is nobody's business, and the same code should give the same program.
about_rust() { rustc --version --verbose | sed --quiet "s/^$1: //p"; }
rust=$(rustc --print sysroot)
libraries=${CARGO_HOME:-$HOME/.cargo}
flags=(
    "--remap-path-prefix=$PWD=/sayw"
    "--remap-path-prefix=$libraries=/cargo"
    "--remap-path-prefix=$rust/lib/rustlib/src/rust=/rustc/$(about_rust commit-hash)"
    # Some phones have pages of 16 KB.
    "-Clink-arg=-Wl,-z,max-page-size=16384"
)
CARGO_ENCODED_RUSTFLAGS=$(IFS=$'\x1f' && echo "${flags[*]}")
export CARGO_ENCODED_RUSTFLAGS CFLAGS="-ffile-prefix-map=$libraries=/cargo"

add() {
    local processor=$1 system=$2-linux-android
    cargo build --release --locked --package sayw --target "$system"
    local program=${CARGO_TARGET_DIR:-target}/$system/release/sayw
    if grep --quiet --text --fixed-strings "$HOME" "$program"; then
        echo "the program says who built it: it contains $HOME" >&2
        exit 1
    fi
    if "$ANDROID_TOOLS/llvm-readelf" --program-headers --wide "$program" |
        awk '$1 == "LOAD" && $NF != "0x4000" { found = 1 } END { exit !found }'; then
        echo "the program for $processor doesn't fit pages of 16 KB" >&2
        exit 1
    fi
    install -D "$program" "$content/lib/$processor/libsayw.so"
}
add arm64-v8a aarch64
add x86_64 x86_64
mkdir "$content/assets"
"$here/licences.py" aarch64-linux-android x86_64-linux-android > "$content/assets/licences.txt"
"$here/../pack.sh" "$here" "$content" "$app"
