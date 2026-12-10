#!/usr/bin/env bash
# Builds the signed Apple silicon release of the desktop app: OpenWhisper.app,
# its disk image and the updater archive (.app.tar.gz with its .sig). The
# release workflow's build-macos job runs it; it also runs on a Mac by hand.
#
# It needs:
#   MACOS_RELEASE_SIGNING_P12_BASE64    the release signing .p12, base64
#   MACOS_RELEASE_SIGNING_P12_PASSWORD  its password
#   TAURI_SIGNING_PRIVATE_KEY           the updater key (as for Windows)
#
# The release certificate is self-signed ("JamesHuckle Open Source Release
# Signing"; no Apple Developer ID), so the app is not notarised and runs
# without the hardened runtime (tauri.conf.json). macOS does not count a
# self-signed certificate as a valid signing identity, so Tauri's own
# APPLE_CERTIFICATE import fails ("failed to resolve signing identity"). This
# script imports it into a temporary keychain instead and gives Tauri only
# APPLE_SIGNING_IDENTITY, so Tauri still signs the app during the build and
# the updater archive holds the signed app. The keychain search list is put
# back and the keychain deleted on exit.
#
# Developer installs on James's Mac use scripts/install-mac.sh instead.
#
# Usage: scripts/build-macos-release.sh [cargo target dir]
# The versioned files land in artifacts/macos-release.
set -euo pipefail
repository_root="$(cd "$(dirname "$0")/.." && pwd)"
desktop_dir="$repository_root/apps/desktop"
export CARGO_TARGET_DIR="${1:-${CARGO_TARGET_DIR:-$repository_root/target/macos-release}}"
release_signing_sha1="99595AB5DF299FA74709D4581BA960B6578EC456"
release_signing_name="JamesHuckle Open Source Release Signing"

for name in MACOS_RELEASE_SIGNING_P12_BASE64 MACOS_RELEASE_SIGNING_P12_PASSWORD TAURI_SIGNING_PRIVATE_KEY; do
  if [ -z "${!name:-}" ]; then
    echo "build-macos-release: $name is not set. See README, Releasing a new version." >&2
    exit 1
  fi
done
if [ "$(uname -m)" != "arm64" ]; then
  echo "build-macos-release: build on an Apple silicon Mac (this one is $(uname -m))." >&2
  exit 1
fi

echo "==> Importing the release signing certificate into a temporary keychain"
signing_dir="$(mktemp -d)"
signing_keychain="$signing_dir/openwhisper-release.keychain-db"
signing_keychain_password="$(openssl rand -hex 24)"
original_keychains=()
while IFS= read -r keychain; do
  keychain="${keychain#"${keychain%%[![:space:]]*}"}"
  original_keychains+=("${keychain//\"/}")
done < <(security list-keychains -d user)
restore_keychains() {
  security list-keychains -d user -s "${original_keychains[@]}" || true
  security delete-keychain "$signing_keychain" 2>/dev/null || true
  rm -rf "$signing_dir"
}
trap restore_keychains EXIT INT TERM
base64 --decode <<<"$MACOS_RELEASE_SIGNING_P12_BASE64" >"$signing_dir/release.p12"
security create-keychain -p "$signing_keychain_password" "$signing_keychain"
security set-keychain-settings "$signing_keychain"
security unlock-keychain -p "$signing_keychain_password" "$signing_keychain"
security import "$signing_dir/release.p12" -k "$signing_keychain" \
  -P "$MACOS_RELEASE_SIGNING_P12_PASSWORD" -T /usr/bin/codesign >/dev/null
rm -f "$signing_dir/release.p12"
security set-key-partition-list -S apple-tool:,apple:,codesign: -s \
  -k "$signing_keychain_password" "$signing_keychain" >/dev/null
security list-keychains -d user -s "${original_keychains[@]}" "$signing_keychain"
unset APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD
export APPLE_SIGNING_IDENTITY="$release_signing_sha1"

version="$(node -p "require('$desktop_dir/src-tauri/tauri.conf.json').version")"
echo "==> Building OpenWhisper $version for Apple silicon into $CARGO_TARGET_DIR"
(cd "$desktop_dir" && npm ci && npm run tauri:build:signed -- --bundles app,dmg)

bundle_dir="$CARGO_TARGET_DIR/release/bundle"
app="$bundle_dir/macos/OpenWhisper.app"
out_dir="$repository_root/artifacts/macos-release"
rm -rf "$out_dir"
mkdir -p "$out_dir"
cp "$bundle_dir/dmg/OpenWhisper_${version}_aarch64.dmg" "$out_dir/"
cp "$bundle_dir/macos/OpenWhisper.app.tar.gz" "$out_dir/OpenWhisper_${version}_aarch64.app.tar.gz"
cp "$bundle_dir/macos/OpenWhisper.app.tar.gz.sig" "$out_dir/OpenWhisper_${version}_aarch64.app.tar.gz.sig"

echo "==> Checking the signature and architecture"
codesign --verify --deep --strict "$app"
signature="$(codesign -dvvv "$app" 2>&1)"
grep -E "^(Identifier|Authority|TeamIdentifier|CDHash)=" <<<"$signature"
if ! grep -qx "Identifier=com.openwhisper.app" <<<"$signature" ||
  ! grep -qx "Authority=$release_signing_name" <<<"$signature"; then
  echo "build-macos-release: the app is not signed as com.openwhisper.app by $release_signing_name" >&2
  exit 1
fi
if grep -q "flags=.*runtime" <<<"$signature"; then
  echo "build-macos-release: the app has the hardened runtime, which blocks its microphone without notarisation entitlements" >&2
  exit 1
fi
architectures="$(lipo -archs "$app/Contents/MacOS/openwhisper_desktop")"
if [ "$architectures" != "arm64" ]; then
  echo "build-macos-release: the app is built for '$architectures', not arm64" >&2
  exit 1
fi
ls -l "$out_dir"
