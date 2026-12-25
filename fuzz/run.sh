#!/bin/sh
# Makes up input for everything that reads data from outside. It keeps changing what
# reaches new parts of the code, and stops at the first broken promise.
#
#   fuzz/run.sh [SECONDS FOR EACH TEST] [TEST]...
set -eu
cd "$(dirname "$0")"

seconds=${1:-60}
[ $# -eq 0 ] || shift
[ $# -gt 0 ] || set -- address code message name picture request tailscale upload

# The same versions as in the program. cargo only adds what the tests need on top.
cp ../Cargo.lock .
# Shows the tests which code an input reaches, and what it is compared with there.
export RUSTFLAGS="-Ccodegen-units=1 -Cpasses=sancov-module \
    -Cllvm-args=-sanitizer-coverage-level=4 \
    -Cllvm-args=-sanitizer-coverage-inline-8bit-counters \
    -Cllvm-args=-sanitizer-coverage-pc-table \
    -Cllvm-args=-sanitizer-coverage-trace-compares"
# With a target, this leaves out programs that only run during the build.
host=$(rustc --version --verbose | sed -n 's/^host: //p')
output=../target/fuzz
cargo build --quiet --release --target "$host" --target-dir "$output"

for test in "$@"; do
    echo "== $test, for $seconds seconds"
    words=
    case $test in address | request | upload) words=-dict=website.dict ;; esac
    # What it finds stays there, and is where the next run starts.
    found=$output/found/$test
    mkdir -p "$found"
    # shellcheck disable=SC2086 # Without words, there is no such option.
    "$output/$host/release/$test" -max_total_time="$seconds" -timeout=10 -verbosity=0 $words \
        -print_final_stats=1 -artifact_prefix="$found/failed-" "$found" "seeds/$test"
done
