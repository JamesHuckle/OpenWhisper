#!/usr/bin/env bash
# Refuses an install that would replace the OpenWhisper installed on this Mac
# with a build missing work that is already installed there. Several agents
# work on OpenWhisper at once, each in its own worktree; on 10 Dec 2026 one
# installed from main over a feature build James was testing, and his pill
# stopped following the cursor.
#
# Every install writes Contents/Resources/installed-from.txt into the app
# (install-mac.sh). This check passes only when:
#   - this checkout has no uncommitted changes, so the commit installed is
#     exactly the code built and the next agent can merge it; and
#   - the installed app's commit is part of this checkout's history (merged in).
# An app with no stamp (installed before this check existed) passes, with a
# warning. --abandon-installed-work skips the history check: only on James's
# own words.
#
# Usage: check-install-keeps-installed-work.sh <installed app> [--abandon-installed-work]
set -euo pipefail
installed_app="$1"
abandon="${2:-}"
cd "$(dirname "$0")/.."

# Untracked app or protocol files would be built in but are not committed.
# npm install may rewrite package-lock.json while building; that is not work.
uncommitted="$(git status --porcelain --untracked-files=no -- . ':!**/package-lock.json')
$(git status --porcelain -- apps packages ':!**/package-lock.json' | grep '^??' || true)"
if [ -n "$(tr -d '[:space:]' <<<"$uncommitted")" ]; then
  echo "install refused: commit your changes first, so the installed build is a commit the next agent can merge:" >&2
  grep -v '^$' <<<"$uncommitted" >&2
  exit 1
fi

stamp="$installed_app/Contents/Resources/installed-from.txt"
if [ ! -f "$stamp" ]; then
  echo "install check: $installed_app has no install stamp (installed before this check existed); allowing this install"
  exit 0
fi
installed_commit="$(sed -n 's/^commit=//p' "$stamp")"
describe_installed() {
  echo "installed: $(tr '\n' ' ' <"$stamp")" >&2
}

if [ "$abandon" = "--abandon-installed-work" ]; then
  echo "install check: --abandon-installed-work given; the installed build's work may be dropped" >&2
  describe_installed
  exit 0
fi
if ! git cat-file -e "$installed_commit^{commit}" 2>/dev/null; then
  echo "install refused: the installed build is commit $installed_commit, which this repository does not have." >&2
  echo "Fetch it and merge it into your branch first (git fetch --all)." >&2
  describe_installed
  exit 1
fi
if ! git merge-base --is-ancestor "$installed_commit" HEAD; then
  echo "install refused: the installed build has work this checkout lacks." >&2
  describe_installed
  echo "Merge it first: git merge $installed_commit (or the branch named above), commit, then install again." >&2
  exit 1
fi
echo "install check: this checkout contains the installed build ($installed_commit)"
