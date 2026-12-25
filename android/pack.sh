#!/bin/bash
# Makes an app for Android out of a folder with its manifest and Kotlin files, and a folder
# with programs, such as x86_64/libsayw.so. It is signed with a key that is thrown away, so
# it is only for tests.
# Usage: android/pack.sh SOURCES PROGRAMS APP.apk
set -euo pipefail

sources=$(realpath "$1")
programs=$(realpath "$2")
app=$(realpath "$3")
newest() { printf '%s\n' "$@" | sort --version-sort | tail --lines=1; }
tools=$(newest "$ANDROID_HOME"/build-tools/[0-9]*)
# The app keeps to the rules of this version. Newer ones ask for a permission before an app
# can reach other devices at home.
api=36
platform=$ANDROID_HOME/platforms/android-$api/android.jar
work=$(mktemp --directory)
trap 'rm --recursive "$work"' EXIT
cd "$work"

mkdir content
kotlinc -no-reflect -jvm-target 17 -classpath "$platform" -d classes.jar "$sources"/*.kt
library=$(dirname "$(readlink --canonicalize "$(command -v kotlinc)")")/../lib/kotlin-stdlib.jar
# It has thousands of warnings about details that only matter to its makers.
"$tools/d8" --lib "$platform" --min-api 26 --output content classes.jar "$library" \
    > d8.log 2>&1 || { cat d8.log; exit 1; }
"$tools/aapt2" link -o app.apk -I "$platform" --manifest "$sources/AndroidManifest.xml" \
    --min-sdk-version 26 --target-sdk-version "$api"
cp --recursive "$programs" content/lib
(cd content && zip --quiet --recurse-paths ../app.apk .)
"$tools/zipalign" -f 4 app.apk aligned.apk
keytool -genkeypair -keystore key -storepass only-for-tests -dname CN=tests -keyalg EC \
    -validity 100 2>/dev/null
"$tools/apksigner" sign --ks key --ks-pass pass:only-for-tests --out "$app" aligned.apk
