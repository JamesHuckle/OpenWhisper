#!/usr/bin/env bash
# Checks the desktop app's Rust with the cargo on PATH, from Linux or a Mac:
#   scripts/check-desktop-rust.sh all|core|linux|windows|macos [cargo arguments]
# core runs the openwhisper_core tests; the others type-check the app crate,
# tests included, for that system; all runs the four in turn. CI compiles Windows
# and macOS only when it builds a release, after the code reaches main, so run
# these before merging. On Linux with no cargo on PATH, it installs Rust once into
# $OPENWHISPER_RUST_CACHE (default ~/.cache/openwhisper-rust), which every
# worktree then shares with its downloaded crates.
# Builds in $CARGO_TARGET_DIR, else this checkout's target/desktop-check. Never
# share one folder across worktrees: Cargo can then check another worktree's code.
set -euo pipefail

platform="${1:-}"
case "$platform" in
  all | core | linux) target="" ;;
  windows) target=x86_64-pc-windows-msvc ;;
  macos) target=aarch64-apple-darwin ;;
  *) echo "usage: $0 all|core|linux|windows|macos [cargo arguments]" >&2; exit 2 ;;
esac
shift
# rustup's cargo is on PATH even with no toolchain installed, so ask it to run.
if ! cargo --version >/dev/null 2>&1 && [ "$(uname)" = Linux ]; then
  rust_cache="${OPENWHISPER_RUST_CACHE:-$HOME/.cache/openwhisper-rust}"
  export RUSTUP_HOME="$rust_cache/rustup" CARGO_HOME="$rust_cache/cargo"
  export PATH="$CARGO_HOME/bin:$PATH"
  if ! cargo --version >/dev/null 2>&1; then
    echo "Installing Rust in $rust_cache"
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --no-modify-path
  fi
fi
if [ "$platform" = all ]; then
  status=0
  for each in core linux windows macos; do
    log="$(mktemp)"
    if bash "$0" "$each" "$@" >"$log" 2>&1; then grep '^No Apple SDK' "$log" || true; tail -n 1 "$log"; else status=1; tail -n 20 "$log"; fi
    rm -f "$log"
  done
  exit "$status"
fi
if [ -n "$target" ] && [ ! -d "$(rustc --print sysroot)/lib/rustlib/$target" ]; then
  rustup target add "$target"
fi
# cpal's coreaudio-sys makes its bindings from Apple's SDK headers (found with
# xcrun, or in COREAUDIO_SDK_PATH), which only a Mac has: without them, check
# everything else, with the microphone stub in place of cpal.
features=""
if [ "$platform" = macos ] && [ "$(uname)" != Darwin ] && [ ! -d "${COREAUDIO_SDK_PATH:-}" ]; then
  features=--no-default-features
  echo "No Apple SDK headers: skipping the macOS microphone in native_microphone.rs; check it on a Mac."
fi

repository_root="$(cd "$(dirname "$0")/.." && pwd)"
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$repository_root/target/desktop-check}"
# Made absolute here: the stand-in paths below must still work after the cd.
mkdir -p "$CARGO_TARGET_DIR"
export CARGO_TARGET_DIR="$(cd "$CARGO_TARGET_DIR" && pwd)"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}"
# Stand-ins for the tools a Linux machine lacks, named so they never replace a
# real one on PATH (only llvm-rc must be found there). The build scripts only need
# their output files to exist, since nothing is linked. They live at a fixed path
# beside the build: the GTK build scripts rerun whenever PKG_CONFIG changes.
stubs="$CARGO_TARGET_DIR/desktop-check-tools"
mkdir -p "$stubs/empty-frontend"
# Archivers: lib.exe style (-out:file) for Windows, ar style (cq file.a) for macOS.
cat > "$stubs/archiver-stub" <<'EOF'
#!/bin/sh
for argument in "$@"; do
  case "$argument" in
    -out:*) : > "${argument#-out:}" ;;
    *.a) : > "$argument" ;;
  esac
done
EOF
# The C compiler for macOS; cc-rs takes it for MSVC's cl and passes -Fo too.
cat > "$stubs/c-compiler-stub" <<'EOF'
#!/bin/sh
while [ $# -gt 0 ]; do
  case "$1" in
    -o) shift; : > "$1" ;;
    -o*) : > "${1#-o}" ;;
    -Fo*) : > "${1#-Fo}" ;;
  esac
  shift
done
EOF
# The Windows resource compiler tauri-winres looks for on PATH.
cat > "$stubs/llvm-rc" <<'EOF'
#!/bin/sh
while [ $# -gt 0 ]; do if [ "$1" = /fo ]; then shift; : > "$1"; fi; shift; done
EOF
# GTK and WebKit for Linux: every package is "installed", at a new enough version.
cat > "$stubs/pkg-config-stub" <<'EOF'
#!/bin/sh
for argument in "$@"; do [ "$argument" = --modversion ] && { echo 99.0; exit 0; }; done
exit 0
EOF
chmod +x "$stubs"/*-stub "$stubs/llvm-rc"
export PATH="$stubs:$PATH"
export PKG_CONFIG="$stubs/pkg-config-stub"
# Not for core: its tests link, and on an Apple-silicon Mac its own build uses these.
if [ "$platform" != core ]; then
  export AR_x86_64_pc_windows_msvc="$stubs/archiver-stub"
  export AR_aarch64_apple_darwin="$stubs/archiver-stub" CC_aarch64_apple_darwin="$stubs/c-compiler-stub" CXX_aarch64_apple_darwin="$stubs/c-compiler-stub"
fi
# No built web page and no sidecar binaries: both are made only by a release build.
export TAURI_CONFIG="{\"build\":{\"frontendDist\":\"$stubs/empty-frontend\"},\"bundle\":{\"externalBin\":[],\"resources\":[]}}"

cd "$repository_root/apps/desktop/src-tauri"
echo "Building in $CARGO_TARGET_DIR"
started=$SECONDS
status=0
if [ "$platform" = core ]; then
  cargo test --locked -p openwhisper_core "$@" || status=$?
else
  cargo check --locked ${target:+--target "$target"} -p openwhisper_desktop --tests $features "$@" || status=$?
fi
if [ "$status" -eq 0 ]; then result=passed; else result=failed; fi
echo "check-desktop-rust.sh $platform $result in $((SECONDS - started)) s"
exit "$status"
