#!/usr/bin/env bash
# Builds the desktop app, installs it in /Applications, signs it with the
# "OpenWhisper Local Signing" certificate and starts it. macOS ties
# Accessibility and Input Monitoring (Ctrl+Space) to that signature, so an
# install that is not signed with it fails here instead of turning Ctrl+Space off.
#
# It refuses to replace an installed build whose work this checkout lacks
# (scripts/check-install-keeps-installed-work.sh), and stamps each install with
# its commit so the next install can check. Pass --abandon-installed-work to
# override, only on James's own words.
set -euo pipefail
cd "$(dirname "$0")/.."

signing_dir="$HOME/.config/openwhisper-signing"
signing_keychain="$signing_dir/signing.keychain-db"
signing_identity="080B7BF82E910037C733999DC5BAAFE27846CA17"
installed_app="/Applications/OpenWhisper.app"
keep_installed_work=(scripts/check-install-keeps-installed-work.sh "$installed_app" "${1:-}")
"${keep_installed_work[@]}"

export PATH="$HOME/.cargo/bin:$PATH"
# Per worktree. Never share CARGO_BUILD_BUILD_DIR across worktrees: Cargo can
# then build another worktree's code into this app (rust-lang/cargo#17312).
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$(pwd)/target/desktop-release}"
# This build never offers the public release as an update (apps/desktop/src/main.ts).
export VITE_OPENWHISPER_LOCAL_BUILD=1
# The commit this build is made from; the stamp names it, not a later HEAD.
built_commit="$(git rev-parse HEAD)"
(cd apps/desktop && npm install && npm run tauri:build -- --bundles app)

# Again, in case another agent installed while this one was building, and
# never while James is dictating.
"${keep_installed_work[@]}" --before-replacing
if [ "$(git rev-parse HEAD)" != "$built_commit" ]; then
  echo "install-mac: this checkout moved from $built_commit while building; install again" >&2
  exit 1
fi
pkill -x openwhisper_desktop || true
rm -rf "$installed_app"
cp -R "$CARGO_TARGET_DIR/release/bundle/macos/OpenWhisper.app" "$installed_app"
# Before signing, which seals the app's files.
cat >"$installed_app/Contents/Resources/installed-from.txt" <<STAMP
commit=$built_commit
branch=$(git rev-parse --abbrev-ref HEAD)
worktree=$(pwd)
installed_at=$(date -u +%Y-%m-%dT%H:%M:%SZ)
STAMP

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
