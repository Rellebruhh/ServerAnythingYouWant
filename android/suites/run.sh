#!/bin/bash
# Runs all tests in the app from build.sh on the phone or emulator that is connected.
# Usage: android/suites/run.sh APP.apk
set -Eeuo pipefail
trap 'echo "exit code $? of: $BASH_COMMAND" >&2' ERR

package=io.github.rellebruhh.sayw.suites
# What Android says when it ends a program, or refuses something.
messages='Fatal signal|[Ss]cudo|type=1326|avc: *denied.*:untrusted_app'
export PATH=$ANDROID_HOME/platform-tools:$PATH

# Runs a command as the app. It has to be one that can run twice, because the connection to old
# versions sometimes breaks off. 255 says so.
in_app() {
    local said code
    for _ in 1 2 3; do
        code=0
        said=$(adb shell run-as "$package" "$@") || code=$?
        [ "$code" = 255 ] || break
        echo "The connection broke off during: $*" >&2
        adb wait-for-device
    done
    [ -z "$said" ] || printf '%s\n' "$said"
    return "$code"
}

start() {
    in_app rm -f "files/$1.txt" "files/$1.end"
    # It only makes the messages shorter, and old versions sometimes can't.
    adb logcat -c || true
    adb shell am start -S -W -n "$package/.Suites" --es program "$1" --es arguments "'$2'" > /dev/null
}

# Waits up to this many seconds until a file of the app holds this.
wait_for() {
    for _ in $(seq "$3"); do
        if in_app cat "files/$1" 2> /dev/null | grep --quiet "$2"; then return; fi
        sleep 1
    done
    return 1
}

# Shows what a program has printed. If there is a problem, Android may know more.
show() {
    echo "::group::$1"
    in_app cat "files/$1.txt"
    if [ "$2" != fine ]; then
        problems+=("$1")
        # There may be nothing.
        adb logcat -d | grep --extended-regexp "$messages" | tail --lines=50 || true
    fi
    echo "::endgroup::"
}

adb install "$1"
problems=()
programs=$(unzip -Z1 "$1" | sed --quiet 's|.*/libtest_\(.*\)\.so|test_\1|p')
[ "$(wc --lines <<< "$programs")" = 10 ] || { echo "there are other tests: $programs"; exit 1; }
for program in $programs; do
    start "$program" ''
    how=bad
    if wait_for "$program.end" . 300 && [ "$(in_app cat "files/$program.end")" = 0 ] &&
        wait_for "$program.txt" '^test result: ok' 5; then how=fine; fi
    show "$program" "$how"
done

# The program itself, which looks for networks here.
start sayw pair
how=bad
if wait_for sayw.txt 'sayw pair sayw1' 30 && ! in_app cat files/sayw.txt | grep panicked; then
    how=fine
fi
show sayw "$how"

[ "${#problems[@]}" = 0 ] || { echo "There are problems with: ${problems[*]}"; exit 1; }
