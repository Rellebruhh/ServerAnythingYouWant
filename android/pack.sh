#!/bin/bash
# Makes an app for Android.
#
# Usage: android/pack.sh SOURCES CONTENT APP.apk
#
# SOURCES has the manifest, the Kotlin files (or a folder `src` with them), and resources in
# `res` if there are any. CONTENT goes into the app as it is: programs, such as
# lib/x86_64/libsayw.so, and other files in `assets`.
#
# The app is signed with the key in the file $APP_KEY, whose password is $APP_KEY_PASSWORD. If
# there is none, it gets a key that is thrown away, so it can't be updated by another build.
set -euo pipefail
# There may be no resources.
shopt -s nullglob

sources=$(realpath "$1")
content=$(realpath "$2")
app=$(realpath "$3")
version=$(cargo pkgid --locked --package sayw)
version=${version##*#}
IFS=. read -r major minor patch <<< "$version"
newest() { printf '%s\n' "$@" | sort --version-sort | tail --lines=1; }
tools=$(newest "$ANDROID_HOME"/build-tools/[0-9]*)
# The app keeps to the rules of this version. Newer ones ask for a permission before an app
# can reach other devices at home.
api=36
platform=$ANDROID_HOME/platforms/android-$api/android.jar
key=${APP_KEY:+$(realpath "$APP_KEY")}
work=$(mktemp --directory)
trap 'rm --recursive "$work"' EXIT
cd "$work"

mkdir names classes resources
[ ! -d "$sources/res" ] || "$tools/aapt2" compile --dir "$sources/res" -o resources
"$tools/aapt2" link -o app.apk -I "$platform" --manifest "$sources/AndroidManifest.xml" \
    --min-sdk-version 26 --target-sdk-version "$api" --version-name "$version" \
    --version-code $((major * 10000 + minor * 100 + patch)) --java names resources/*
find names -name '*.java' -exec javac --release 17 -Xlint:-options -classpath "$platform" -d classes {} +
mapfile -t files < <(find "$sources" -maxdepth 2 -name '*.kt' | sort)
kotlinc -no-reflect -Werror -jvm-target 17 -classpath "$platform:classes" -d classes "${files[@]}"
library=$(dirname "$(readlink --canonicalize "$(command -v kotlinc)")")/../lib/kotlin-stdlib.jar
(cd classes && zip --quiet --recurse-paths ../classes.jar .)
cp --recursive "$content" content
# It has thousands of warnings about details that only matter to its makers.
"$tools/d8" --release --lib "$platform" --min-api 26 --output content classes.jar "$library" \
    > d8.log 2>&1 || { cat d8.log; exit 1; }
(cd content && zip --quiet --recurse-paths ../app.apk .)
"$tools/zipalign" -f 4 app.apk aligned.apk
if [ -z "$key" ]; then
    key=key
    export APP_KEY_PASSWORD=only-for-tests
    keytool -genkeypair -keystore "$key" -storepass:env APP_KEY_PASSWORD -dname CN=tests \
        -keyalg EC -groupname secp256r1 -validity 10000 2> /dev/null
fi
# Only Android 6 and older need the first version of signatures.
"$tools/apksigner" sign --ks "$key" --ks-pass env:APP_KEY_PASSWORD --v1-signing-enabled false \
    --out "$app" aligned.apk
