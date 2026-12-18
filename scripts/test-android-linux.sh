#!/usr/bin/env bash
# Runs the Android unit tests on Linux, without an emulator:
#   scripts/test-android-linux.sh [--robolectric] [--clean] [test filters]
# Each filter becomes a Gradle --tests argument. --robolectric also runs
# androidTest's MainActivityViewsTest under Robolectric, with
# scripts/android-robolectric.init.gradle (its API-key cases need the Android
# Keystore, which Robolectric lacks, so filter to the others). --clean deletes
# the cached toolchain once the run ends.
# JDK 21 (an installed one when there is one), the Android SDK and Gradle's
# downloads stay in $OPENWHISPER_ANDROID_CACHE, else
# ~/.cache/openwhisper-android-linux, so only the first run downloads them; never
# put it in /dev/shm or another tmpfs, which are memory. The build folders are
# removed after every run.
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
cleanup() {
  rm -rf "$android/app/build" "$android/build" "$android/.gradle" "$android/.kotlin" "$cache/download" "$cache"/*.part
  if [ -n "$clean" ]; then rm -rf "$cache"; fi
}
trap cleanup EXIT
mkdir -p "$cache"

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
  mv "$cache/jdk.part" "$cache/jdk"
  java_home="$cache/jdk"
fi

sdk="$cache/android-sdk"
sdkmanager="$sdk/cmdline-tools/latest/bin/sdkmanager"
if [ ! -x "$sdkmanager" ]; then
  download "the Android command-line tools" https://dl.google.com/android/repository/commandlinetools-linux-13114758_latest.zip
  unzip -q "$cache/download" -d "$cache/cmdline-tools.part"
  mkdir -p "$sdk/cmdline-tools"
  mv "$cache/cmdline-tools.part/cmdline-tools" "$sdk/cmdline-tools/latest"
fi
export JAVA_HOME="$java_home" ANDROID_HOME="$sdk" GRADLE_USER_HOME="$cache/gradle"
api="$(sed -n 's/^ *compileSdk = \([0-9]*\)$/\1/p' "$android/app/build.gradle.kts")"
if [ ! -d "$sdk/platforms/android-$api" ] || [ ! -d "$sdk/platform-tools" ]; then
  (yes | "$sdkmanager" --sdk_root="$sdk" --licenses >/dev/null) || true
  "$sdkmanager" --sdk_root="$sdk" "platforms;android-$api" platform-tools >/dev/null ||
    { echo "Could not install Android API $api with $sdkmanager" >&2; exit 1; }
fi

init=()
if [ -n "$robolectric" ]; then
  export OPENWHISPER_ROBOLECTRIC_TESTS="$android/build/robolectric/tests" OPENWHISPER_ROBOLECTRIC_HOME="$android/build/robolectric/home"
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
