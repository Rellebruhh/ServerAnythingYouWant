#!/bin/bash
# Starts an emulator with this version of Android, and waits until it is ready. For CI.
# Usage: android/emulate.sh API
set -euo pipefail

export ANDROID_AVD_HOME=$HOME/.android/avd
export PATH=$ANDROID_HOME/cmdline-tools/latest/bin:$ANDROID_HOME/emulator:$ANDROID_HOME/platform-tools:$PATH
log=${RUNNER_TEMP:-/tmp}/emulator.log
image="system-images;android-$1;google_apis;x86_64"

# Lets this user run virtual machines.
sudo chmod 666 /dev/kvm
(yes || true) | sdkmanager --install emulator platform-tools "$image" > /dev/null
# The camera at the back sees a room. A picture hangs there, which tests can change with
# `adb emu virtualscene-image wall FILE`. This hangs it right in front of the camera.
sed --in-place '/^poster wall/,/^$/ {
    s/^size .*/size 1 1/; s/^position .*/position 0 0 -1.5/; s/^rotation .*/rotation 0 0 0/
}' "$ANDROID_HOME/emulator/resources/Toren1BD.posters"
mkdir --parents "$ANDROID_AVD_HOME"
echo no | avdmanager create avd --name phone --package "$image" --device pixel_5 > /dev/null
nohup emulator -avd phone -no-window -no-audio -no-boot-anim -no-snapshot \
    -gpu swiftshader_indirect -memory 3072 -camera-back virtualscene > "$log" 2>&1 &
is_ready() { [ "$(adb shell getprop sys.boot_completed 2>/dev/null)" = 1 ]; }
for _ in $(seq 200); do
    if is_ready; then
        echo "Android $(adb shell getprop ro.build.version.release), $(adb shell uname -srm)"
        exit
    fi
    sleep 2
done
echo "the emulator didn't start:" >&2
tail --lines=50 "$log" >&2
exit 1
