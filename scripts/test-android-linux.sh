#!/usr/bin/env bash
# Runs the Android tests on Linux:
#   scripts/test-android-linux.sh [--robolectric] [--clean] [test filters]
#   scripts/test-android-linux.sh --emulator [--clean] [class or class#method ...]
# The first runs the unit tests, without an emulator. Each filter becomes a
# Gradle --tests argument. --robolectric also runs androidTest's
# MainActivityViewsTest under Robolectric, with
# scripts/android-robolectric.init.gradle, except its API-key cases. --clean
# deletes the cached toolchain once the run ends.
# --emulator builds the app and runs the tests that need a phone, by default the
# dictation tests in OpenWhisperAccessibilityE2ETest, on a windowless emulator,
# which needs /dev/kvm. The phone stays in the cache between runs. The result,
# phone log and screen recording go to a folder beside the cache, kept 30 days.
# JDK 21 (an installed one when there is one; releases build with 17, but
# Robolectric needs 21 for Android API 36), the Android SDK, Gradle's downloads
# and Robolectric's stay in $OPENWHISPER_ANDROID_CACHE, else
# ~/.cache/openwhisper-android-linux, so only the first run downloads them; never
# put it in /dev/shm or another tmpfs, which are memory. Runs that share it take
# turns. The build folders are removed after every run.
set -euo pipefail

robolectric="" clean="" emulator=""
while [ $# -gt 0 ]; do
  case "$1" in
    --robolectric) robolectric=1 ;;
    --clean) clean=1 ;;
    --emulator) emulator=1 ;;
    *) break ;;
  esac
  shift
done

if [ -n "$emulator" ]; then
  [ -z "$robolectric" ] || { echo "Use --emulator or --robolectric, not both" >&2; exit 1; }
  { [ -r /dev/kvm ] && [ -w /dev/kvm ]; } ||
    { echo "--emulator needs a Linux machine whose /dev/kvm this user can read and write" >&2; exit 1; }
fi

scripts="$(cd "$(dirname "$0")" && pwd)"
android="$(dirname "$scripts")/apps/android"
cache="${OPENWHISPER_ANDROID_CACHE:-$HOME/.cache/openwhisper-android-linux}"
mkdir -p "$cache"
cache="$(cd "$cache" && pwd)"
# Held until this run ends. Beside the cache, so --clean leaves it.
exec 9>"$cache.lock"
flock -n 9 || { echo "Waiting for another run that uses $cache"; flock 9; }
mkdir -p "$cache" # A --clean run may have deleted it meanwhile.
phone_process=""
cleanup() {
  if [ -n "$phone_process" ]; then stop_phone; fi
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
packages=("platforms;android-$api" platform-tools)
phone_image="system-images;android-$api;google_apis;x86_64"
if [ -n "$emulator" ]; then packages+=(emulator "$phone_image"); fi
missing=() # package.xml is the last file an install writes.
for package in "${packages[@]}"; do [ -f "$sdk/${package//;//}/package.xml" ] || missing+=("$package"); done
if [ ${#missing[@]} -gt 0 ]; then
  echo "Installing ${missing[*]} into $sdk"
  (yes | "$sdkmanager" --sdk_root="$sdk" --licenses >/dev/null) || true
  "$sdkmanager" --sdk_root="$sdk" "${missing[@]}" >/dev/null ||
    { echo "Could not install ${missing[*]} with $sdkmanager" >&2; exit 1; }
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

# Memory capped (gradle.properties asks for 3 GB) to fit beside other work on a
# machine without swap.
gradle() {
  (cd "$android" && sh ./gradlew --no-daemon --max-workers=2 "${init[@]}" -Dorg.gradle.jvmargs="-Xmx1536m -Dfile.encoding=UTF-8" \
    -Pkotlin.compiler.execution.strategy=in-process "$@")
}

port_in_use() { (: >"/dev/tcp/127.0.0.1/$1") 2>/dev/null; }

# Starts this run's own phone, with its own adb server, so that no other emulator
# or adb on the machine is touched. Neither keeps the cache's lock (9).
start_phone() {
  adb="$sdk/platform-tools/adb"
  export ANDROID_USER_HOME="$cache/android-user" ANDROID_AVD_HOME="$cache/avd"
  mkdir -p "$ANDROID_USER_HOME" "$ANDROID_AVD_HOME"
  local name="openwhisper_api$api"
  if [ ! -f "$ANDROID_AVD_HOME/$name.avd/config.ini" ]; then
    echo no | "$sdk/cmdline-tools/latest/bin/avdmanager" create avd --force --name "$name" \
      --package "$phone_image" --device pixel_7 >/dev/null
  fi
  # An emulator takes an even port up to 5682 and the one after it. Below 5586,
  # other adb servers would find this phone by themselves.
  local phone_port=5586
  while port_in_use "$phone_port" || port_in_use $((phone_port + 1)); do phone_port=$((phone_port + 2)); done
  export ANDROID_SERIAL="emulator-$phone_port" ANDROID_ADB_SERVER_PORT=$((phone_port + 10000))
  # Android and the tests use over 3 GB of memory; with the usual 2 GB they are too slow.
  "$sdk/emulator/emulator" -avd "$name" -port "$phone_port" -no-window -no-audio -no-boot-anim \
    -memory 4096 -no-snapshot -gpu swiftshader_indirect >"$results/emulator.log" 2>&1 9>&- &
  phone_process=$!
  "$adb" start-server 9>&-
}

stop_phone() {
  kill "$phone_process" 2>/dev/null || true
  timeout 30 tail --pid="$phone_process" -f /dev/null || kill -9 "$phone_process" || true
  "$adb" kill-server || true
}

# Waits for both the end of the boot and the home screen: either can come first, and
# the tests fail while the phone still shows "Phone is starting".
wait_for_boot() {
  for _ in $(seq 240); do
    if [[ "$(timeout 10 "$adb" shell 'getprop sys.boot_completed; dumpsys window | grep mCurrentFocus' 2>/dev/null)" == 1*Launcher* ]]; then return; fi
    kill -0 "$phone_process" 2>/dev/null || break
    sleep 1
  done
  tail -n 20 "$results/emulator.log" >&2
  echo "The emulator stopped or did not boot within four minutes" >&2
  exit 1
}

# Runs the classes or class#methods given, then fails unless Android reports that
# at least one test ran and all passed: am instrument exits 0 even when they fail.
run_phone_tests() {
  "$adb" logcat -c
  "$adb" shell screenrecord --time-limit 0 --size 540x1200 --bit-rate 2000000 /sdcard/run.mp4 &
  local recording=$!
  timeout 900 "$adb" shell am instrument -w -e class "$(IFS=,; echo "$*")" \
    com.openwhisper.android.debug.test/androidx.test.runner.AndroidJUnitRunner 2>&1 | tee "$results/result.txt" || true
  "$adb" shell pkill -INT screenrecord || true
  wait "$recording" || true
  "$adb" pull /sdcard/run.mp4 "$results/run.mp4" >/dev/null || true
  "$adb" logcat -d >"$results/logcat.txt" || true
  grep -qE '^OK \([1-9][0-9]* tests?\)' "$results/result.txt" || { echo "The emulator tests did not pass" >&2; exit 1; }
}

if [ -z "$emulator" ]; then
  gradle testDebugUnitTest "${tests[@]}"
  exit
fi

exec </dev/null # adb shell would read a calling script's standard input.
[ $# -gt 0 ] || set -- com.openwhisper.android.OpenWhisperAccessibilityE2ETest
mkdir -p "$cache-results" # Beside the cache, so --clean leaves it.
find "$cache-results" -mindepth 1 -maxdepth 1 -mtime +30 -exec rm -rf {} +
results="$(mktemp -d "$cache-results/$(date +%Y-%m-%d-%H%M%S)-XXXX")"
echo "Results: $results"
started=$SECONDS
gradle assembleDebug assembleDebugAndroidTest
echo "Built in $((SECONDS - started)) s"
started=$SECONDS
start_phone
wait_for_boot
timeout 120 "$adb" shell 'settings put global window_animation_scale 0; settings put global transition_animation_scale 0; settings put secure show_ime_with_hard_keyboard 1
  pm uninstall com.openwhisper.android.debug.test; pm uninstall com.openwhisper.android.debug; am wait-for-broadcast-idle' >/dev/null ||
  { echo "The phone booted but did not settle within two minutes" >&2; exit 1; }
echo "Phone ready in $((SECONDS - started)) s"
started=$SECONDS
for apk in debug/app-debug.apk androidTest/debug/app-debug-androidTest.apk; do
  "$adb" install -r -g "$android/app/build/outputs/apk/$apk"
done
run_phone_tests "$@"
echo "Tested in $((SECONDS - started)) s"
