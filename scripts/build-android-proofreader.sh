#!/usr/bin/env bash
# Builds OpenProof's checking engine (apps/android/proofreader) for the Android
# app, into app/src/main/jniLibs, where Gradle packs it into the APK:
#   scripts/build-android-proofreader.sh [abi ...]
# With no abi it builds all four, so the APK still installs on every phone it
# did before it had native code. Needs cargo with rustup, and the Android NDK in
# $ANDROID_NDK_HOME (GitHub's Linux runners have one).
set -euo pipefail

android="$(cd "$(dirname "$0")/.." && pwd)/apps/android"
bin="$(echo "${ANDROID_NDK_HOME:?Set ANDROID_NDK_HOME to the Android NDK}"/toolchains/llvm/prebuilt/*/bin)"
api="$(sed -n 's/^ *minSdk = \([0-9]*\)$/\1/p' "$android/app/build.gradle.kts")"
[ $# -gt 0 ] || set -- arm64-v8a armeabi-v7a x86_64 x86

for abi in "$@"; do
  case "$abi" in
    arm64-v8a) target=aarch64-linux-android clang=aarch64-linux-android ;;
    armeabi-v7a) target=armv7-linux-androideabi clang=armv7a-linux-androideabi ;;
    x86_64) target=x86_64-linux-android clang=x86_64-linux-android ;;
    x86) target=i686-linux-android clang=i686-linux-android ;;
    *) echo "Unknown abi $abi" >&2; exit 1 ;;
  esac
  name="${target//-/_}"
  export "CC_$name=$bin/$clang$api-clang" "AR_$name=$bin/llvm-ar"
  export "CARGO_TARGET_${name^^}_LINKER=$bin/$clang$api-clang"
  # Android 15 and newer can use 16 KB memory pages.
  export "CARGO_TARGET_${name^^}_RUSTFLAGS=-C link-arg=-Wl,-z,max-page-size=16384"
  (cd "$android/proofreader" && rustup target add "$target" && cargo build --locked --release --target "$target")
  install -D "$android/proofreader/target/$target/release/libopenwhisper_proofreader.so" \
    "$android/app/src/main/jniLibs/$abi/libopenwhisper_proofreader.so"
done
ls -l "$android"/app/src/main/jniLibs/*/libopenwhisper_proofreader.so
