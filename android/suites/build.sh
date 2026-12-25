#!/bin/bash
# Builds the tests of the parts that a phone needs, and the program itself, and packs them into
# an app for the emulator. Needs the variables that android/compilers.sh prints.
# Usage: android/suites/build.sh APP.apk
set -euo pipefail

app=$1
here=$(dirname "$0")
system=x86_64-linux-android
content=$(mktemp --directory)
trap 'rm --recursive "$content"' EXIT
programs=$content/lib/x86_64
mkdir --parents "$programs"
add() { "$ANDROID_TOOLS/llvm-strip" --strip-debug -o "$programs/lib$1.so" "$2"; }

cargo build --locked --target "$system" --package sayw
add sayw "${CARGO_TARGET_DIR:-target}/$system/debug/sayw"
cargo test --no-run --locked --target "$system" --message-format=json \
    --package sayw --package sayw-core --package sayw-net --package sayw-runtime --lib \
    --test change_no_files --test keep_to_udp --test link --test lockdown --test pairing \
    --test phone --test ram_limit |
    jq --raw-output 'select(.profile.test and .executable) | [.target.name, .executable] | @tsv' |
    while IFS=$'\t' read -r name file; do
        add "test_$name" "$file"
    done
"$here/../pack.sh" "$here" "$content" "$app"
