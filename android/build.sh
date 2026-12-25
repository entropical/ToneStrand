#!/bin/sh
# Builds the Android app (cargo-ndk, strip, Gradle), installs it and starts it: build.ps1 for macOS and Linux.
#   android/build.sh [--abi arm64-v8a|x86_64] [--device <serial>] [--no-install] [--release] [--version V] [--version-code N]
# Defaults: arm64-v8a (a phone or tablet) and the one device `adb devices` lists. --release builds the release variant,
# signed when ANDROID_KEYSTORE_FILE, ANDROID_KEYSTORE_PASSWORD, ANDROID_KEY_ALIAS and ANDROID_KEY_PASSWORD are all set.
# Tools (see docs/ANDROID.md): ANDROID_HOME (default ~/Library/Android/sdk on macOS, ~/Android/Sdk elsewhere) with NDK
# 27.2.12479018, JAVA_HOME a JDK 17 (default Homebrew's openjdk@17 on macOS), GRADLE the Gradle 8.9 launcher (default
# $ANDROID_HOME/../gradle-8.9/bin/gradle, else `gradle` on PATH), cargo-ndk and the rustup target for the ABI.
set -eu
cd "$(dirname "$0")"
ABI=arm64-v8a DEVICE= INSTALL=1 RELEASE=0 VERSION= CODE=
while [ $# -gt 0 ]; do
    case "$1" in
        --abi) ABI=$2; shift ;;
        --device) DEVICE=$2; shift ;;
        --no-install) INSTALL=0 ;;
        --release) RELEASE=1 ;;
        --version) VERSION=$2; shift ;;
        --version-code) CODE=$2; shift ;;
        *) echo "unknown option $1" >&2; exit 2 ;;
    esac
    shift
done
if [ "$(uname)" = Darwin ]; then
    : "${ANDROID_HOME:=$HOME/Library/Android/sdk}"
    : "${JAVA_HOME:=/opt/homebrew/opt/openjdk@17}"
    HOST=darwin-x86_64
else
    : "${ANDROID_HOME:=$HOME/Android/Sdk}"
    HOST=linux-x86_64
fi
export ANDROID_HOME JAVA_HOME
export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/27.2.12479018"
[ -d "$ANDROID_NDK_HOME" ] || { echo "NDK 27.2.12479018 not found under $ANDROID_HOME/ndk (docs/ANDROID.md)" >&2; exit 1; }
GRADLE=${GRADLE:-$ANDROID_HOME/../gradle-8.9/bin/gradle}
[ -x "$GRADLE" ] || GRADLE=gradle

rm -rf app/jniLibs
cargo ndk -t "$ABI" -P 26 -o app/jniLibs --link-libcxx-shared build --release
"$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/$HOST/bin/llvm-strip" --strip-unneeded "app/jniLibs/$ABI/libtonestrand_android.so"
echo "sdk.dir=$ANDROID_HOME" > app/local.properties

TASK=assembleDebug
[ "$RELEASE" = 1 ] && TASK=assembleRelease
SIGNED=0
if [ "$RELEASE" = 1 ]; then
    if [ -n "${ANDROID_KEYSTORE_FILE:-}" ] && [ -n "${ANDROID_KEYSTORE_PASSWORD:-}" ] && [ -n "${ANDROID_KEY_ALIAS:-}" ] && [ -n "${ANDROID_KEY_PASSWORD:-}" ]; then
        SIGNED=1
    else
        echo "warning: release signing variables are not all set: building an UNSIGNED release APK" >&2
    fi
fi
set -- --no-daemon -q "$TASK"
[ -n "$VERSION" ] && set -- "$@" "-PappVersion=$VERSION"
[ -n "$CODE" ] && set -- "$@" "-PappVersionCode=$CODE"
(cd app && "$GRADLE" "$@")

if [ "$RELEASE" = 0 ]; then APK=app/app/build/outputs/apk/debug/app-debug.apk
elif [ "$SIGNED" = 1 ]; then APK=app/app/build/outputs/apk/release/app-release.apk
else APK=app/app/build/outputs/apk/release/app-release-unsigned.apk; fi
echo "APK $(du -h "$APK" | cut -f1): $(cd "$(dirname "$APK")" && pwd)/$(basename "$APK")"

[ "$INSTALL" = 1 ] || exit 0
[ "$RELEASE" = 1 ] && [ "$SIGNED" = 0 ] && { echo "an unsigned APK cannot be installed; not installing" >&2; exit 0; }
ADB="$ANDROID_HOME/platform-tools/adb"
if [ -z "$DEVICE" ]; then
    DEVICE=$("$ADB" devices | awk 'NR > 1 && $2 == "device" { print $1 }')
    case "$DEVICE" in
        "") echo "no device: connect one with USB debugging on (adb devices), or pass --no-install" >&2; exit 1 ;;
        *[![:alnum:].:_-]*) echo "more than one device; pick one with --device:" >&2; echo "$DEVICE" >&2; exit 1 ;;
    esac
fi
# Updated in place (-r) so its settings, Box pairing and library stay.
"$ADB" -s "$DEVICE" install -r "$APK"
"$ADB" -s "$DEVICE" shell am start -n com.tonestrand.app/com.tonestrand.app.MainActivity
