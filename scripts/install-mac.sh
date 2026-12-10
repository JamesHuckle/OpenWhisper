#!/usr/bin/env bash
# Builds the desktop app, installs it in /Applications, signs it with the
# "OpenWhisper Local Signing" certificate and starts it. macOS ties
# Accessibility and Input Monitoring (Ctrl+Space) to that signature, so an
# install that is not signed with it fails here instead of turning Ctrl+Space off.
set -euo pipefail
cd "$(dirname "$0")/.."

signing_dir="$HOME/.config/openwhisper-signing"
signing_keychain="$signing_dir/signing.keychain-db"
signing_identity="080B7BF82E910037C733999DC5BAAFE27846CA17"
installed_app="/Applications/OpenWhisper.app"

export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$(pwd)/target/desktop-release}"
# This build never offers the public release as an update (apps/desktop/src/main.ts).
export VITE_OPENWHISPER_LOCAL_BUILD=1
(cd apps/desktop && npm install && npm run tauri:build -- --bundles app)

pkill -x openwhisper_desktop || true
rm -rf "$installed_app"
cp -R "$CARGO_TARGET_DIR/release/bundle/macos/OpenWhisper.app" "$installed_app"

security unlock-keychain -p "$(cat "$signing_dir/keychain-password")" "$signing_keychain"
codesign --force --sign "$signing_identity" --identifier com.openwhisper.app \
  --keychain "$signing_keychain" "$installed_app"
codesign --verify --deep "$installed_app"
signature="$(codesign -dvvv "$installed_app" 2>&1)"
if ! grep -qx "Authority=OpenWhisper Local Signing" <<<"$signature"; then
  echo "install-mac: $installed_app is not signed by OpenWhisper Local Signing" >&2
  exit 1
fi
grep -E "^(Authority|CDHash)=" <<<"$signature"

open "$installed_app"
