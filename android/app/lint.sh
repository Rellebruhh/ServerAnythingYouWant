#!/bin/bash
# Looks for common mistakes in the app, such as something that older versions of Android don't
# have. Uses the lint of the Android SDK.
set -euo pipefail

here=$(realpath "$(dirname "$0")")
kotlin=$(dirname "$(readlink --canonicalize "$(command -v kotlinc)")")/../lib/kotlin-stdlib.jar
newest() { printf '%s\n' "$@" | sort --version-sort | tail --lines=1; }
tools=$(newest "$ANDROID_HOME"/build-tools/[0-9]*)
platform=$ANDROID_HOME/platforms/android-36/android.jar
work=$(mktemp --directory)
trap 'rm --recursive "$work"' EXIT

mkdir "$work/names" "$work/classes"
"$tools/aapt2" compile --dir "$here/res" -o "$work/resources.zip"
"$tools/aapt2" link -o "$work/app.apk" -I "$platform" --manifest "$here/AndroidManifest.xml" \
    --java "$work/names" "$work/resources.zip"
find "$work/names" -name '*.java' -exec javac --release 17 -Xlint:-options \
    -classpath "$platform" -d "$work/classes" {} +
(cd "$work/classes" && zip --quiet --recurse-paths ../names.jar .)
{
    echo "<project><sdk dir=\"$ANDROID_HOME\" />"
    echo '<module name="app" android="true" library="false" compile-sdk-version="36">'
    echo "<manifest file=\"$here/AndroidManifest.xml\" />"
    find "$here/src" -name '*.kt' -printf '<src file="%p" />\n'
    find "$here/res" -name '*.xml' -printf '<resource file="%p" />\n'
    echo "<classpath jar=\"$kotlin\" /><classpath jar=\"$work/names.jar\" />"
    echo '</module></project>'
} > "$work/project.xml"
"$ANDROID_HOME/cmdline-tools/latest/bin/lint" --project "$work/project.xml" \
    --config "$here/lint.xml" --exitcode -Werror
