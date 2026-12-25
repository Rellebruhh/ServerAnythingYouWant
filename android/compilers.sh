#!/bin/bash
# Prints the variables that cargo needs to build programs for Android phones and for the
# emulator, given the NDK of the Android SDK. In CI: android/compilers.sh >> "$GITHUB_ENV"
set -euo pipefail

ndk=${ANDROID_NDK_LATEST_HOME:-${ANDROID_NDK_HOME:?"set this to the folder of the NDK"}}
tools=$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin
# Android 8, the oldest version that the app supports.
api=26
[ -x "$tools/clang" ] || { echo "there is no compiler in $tools" >&2; exit 1; }
echo "ANDROID_TOOLS=$tools"
for processor in aarch64 x86_64; do
    compiler=$tools/$processor-linux-android$api-clang
    echo "CARGO_TARGET_${processor^^}_LINUX_ANDROID_LINKER=$compiler"
    echo "CC_${processor}_linux_android=$compiler"
    echo "AR_${processor}_linux_android=$tools/llvm-ar"
done
