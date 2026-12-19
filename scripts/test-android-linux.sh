#!/usr/bin/env bash
# Runs the Android unit tests on Linux, without an emulator:
#   scripts/test-android-linux.sh [--robolectric] [--clean] [test filters]
# Each filter becomes a Gradle --tests argument. --robolectric also runs
# androidTest's MainActivityViewsTest under Robolectric, with
# scripts/android-robolectric.init.gradle, except its API-key cases. --clean
# deletes the cached toolchain once the run ends.
# JDK 21 (an installed one when there is one; releases build with 17, but
# Robolectric needs 21 for Android API 36), the Android SDK, Gradle's downloads
# and Robolectric's stay in $OPENWHISPER_ANDROID_CACHE, else
# ~/.cache/openwhisper-android-linux, so only the first run downloads them; never
# put it in /dev/shm or another tmpfs, which are memory. Runs that share it take
# turns. The build folders are removed after every run.
set -euo pipefail

robolectric="" clean=""
while [ $# -gt 0 ]; do
  case "$1" in
    --robolectric) robolectric=1 ;;
    --clean) clean=1 ;;
    *) break ;;
  esac
  shift
done

scripts="$(cd "$(dirname "$0")" && pwd)"
android="$(dirname "$scripts")/apps/android"
cache="${OPENWHISPER_ANDROID_CACHE:-$HOME/.cache/openwhisper-android-linux}"
mkdir -p "$cache"
cache="$(cd "$cache" && pwd)"
# Held until this run ends. Beside the cache, so --clean leaves it.
exec 9>"$cache.lock"
flock -n 9 || { echo "Waiting for another run that uses $cache"; flock 9; }
mkdir -p "$cache" # A --clean run may have deleted it meanwhile.
cleanup() {
  rm -rf "$android/app/build" "$android/build" "$android/.gradle" "$android/.kotlin" "$cache/download" "$cache"/*.part
  if [ -n "$clean" ]; then rm -rf "$cache"; fi
}
trap cleanup EXIT
# Left by a run that was killed.
rm -rf "$cache"/*.part

# Downloads $2 to $cache/download, or names what could not be downloaded.
download() {
  echo "Downloading $1 into $cache"
  curl -fsSL --retry 3 -o "$cache/download" "$2" || { echo "Could not download $1 from $2" >&2; exit 1; }
}

java_home=""
for candidate in "${JAVA_HOME:-}" /usr/lib/jvm/java-21-openjdk-* "$cache/jdk"; do
  if grep -qs '^JAVA_VERSION="21[."]' "$candidate/release"; then java_home="$candidate"; break; fi
done
if [ -z "$java_home" ]; then
  download "JDK 21" https://api.adoptium.net/v3/binary/latest/21/ga/linux/x64/jdk/hotspot/normal/eclipse
  mkdir "$cache/jdk.part"
  tar xzf "$cache/download" -C "$cache/jdk.part" --strip-components=1
  rm -rf "$cache/jdk"
  mv "$cache/jdk.part" "$cache/jdk"
  java_home="$cache/jdk"
fi

sdk="$cache/android-sdk"
sdkmanager="$sdk/cmdline-tools/latest/bin/sdkmanager"
if [ ! -x "$sdkmanager" ]; then
  download "the Android command-line tools" https://dl.google.com/android/repository/commandlinetools-linux-14742923_latest.zip
  unzip -q "$cache/download" -d "$cache/cmdline-tools.part"
  mkdir -p "$sdk/cmdline-tools"
  rm -rf "$sdk/cmdline-tools/latest"
  mv "$cache/cmdline-tools.part/cmdline-tools" "$sdk/cmdline-tools/latest"
fi
# GitHub's runners set ANDROID_SDK_ROOT to their own SDK; Gradle refuses two that differ.
export JAVA_HOME="$java_home" ANDROID_HOME="$sdk" ANDROID_SDK_ROOT="$sdk" GRADLE_USER_HOME="$cache/gradle"
api="$(sed -n 's/^ *compileSdk = \([0-9]*\)$/\1/p' "$android/app/build.gradle.kts")"
if [ ! -d "$sdk/platforms/android-$api" ] || [ ! -d "$sdk/platform-tools" ]; then
  (yes | "$sdkmanager" --sdk_root="$sdk" --licenses >/dev/null) || true
  "$sdkmanager" --sdk_root="$sdk" "platforms;android-$api" platform-tools >/dev/null ||
    { echo "Could not install Android API $api with $sdkmanager" >&2; exit 1; }
fi

init=()
if [ -n "$robolectric" ]; then
  export OPENWHISPER_ROBOLECTRIC_TESTS="$android/build/robolectric/tests" OPENWHISPER_ROBOLECTRIC_HOME="$cache/robolectric-home"
  mkdir -p "$OPENWHISPER_ROBOLECTRIC_TESTS" "$OPENWHISPER_ROBOLECTRIC_HOME"
  cp "$android/app/src/androidTest/java/com/openwhisper/android/MainActivityViewsTest.kt" "$OPENWHISPER_ROBOLECTRIC_TESTS/"
  init=(-I "$scripts/android-robolectric.init.gradle")
fi
tests=()
for filter in "$@"; do tests+=(--tests "$filter"); done

cd "$android"
# Memory capped (gradle.properties asks for 3 GB) to fit beside other work on a
# machine without swap.
sh ./gradlew --no-daemon --max-workers=2 "${init[@]}" -Dorg.gradle.jvmargs="-Xmx1536m -Dfile.encoding=UTF-8" \
  -Pkotlin.compiler.execution.strategy=in-process testDebugUnitTest "${tests[@]}"
