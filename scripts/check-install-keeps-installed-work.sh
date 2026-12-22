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
# --before-replacing (install-mac.sh, just before it quits the app) also waits
# up to OPENWHISPER_IDLE_WAIT_SECONDS (120) for James to finish dictating: the
# newest "setState" line in the app's log must end in "-> idle" while the app
# runs. Still dictating after that: busy, exit 75; install again later.
#
# Exit 0 allowed, 2 refused (the reason on stderr), 75 James is dictating. It is
# the "install-keeps-installed-work" routine in must-run.json, whose proofs run
# it on the repository in scripts/tests/fixtures/install-check (--repo).
#
# Usage: check-install-keeps-installed-work.sh [<installed app>] [--abandon-installed-work] [--before-replacing] [--repo <checkout>]
#   <installed app> defaults to /Applications/OpenWhisper.app; --repo to this script's own checkout.
set -euo pipefail
installed_app=""
repo="$(dirname "$0")/.."
abandon=""
before_replacing=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --abandon-installed-work) abandon="$1" ;;
    --before-replacing) before_replacing=1 ;;
    --repo)
      [ "$#" -ge 2 ] || { echo "--repo needs a checkout" >&2; exit 2; }
      repo="$2"
      shift
      ;;
    "") ;;
    *)
      # A second path is a mistyped option from install-mac.sh, never the app.
      if [ -n "$installed_app" ] || [[ "$1" = -* ]]; then echo "unknown argument: $1" >&2; exit 2; fi
      installed_app="$1"
      ;;
  esac
  shift
done
installed_app="${installed_app:-/Applications/OpenWhisper.app}"
[[ "$installed_app" = /* ]] || installed_app="$PWD/$installed_app"
cd "$repo"

app_log="${OPENWHISPER_LOG:-$HOME/Library/Logs/com.openwhisper.app/openwhisper.log}"
app_process="${OPENWHISPER_PROCESS:-openwhisper_desktop}"
james_is_dictating() {
  # -a: macOS pgrep skips its own ancestors unless told (Linux reads -a as "full command line", harmless here), so the
  # proof that names this check's own bash passed or failed by whatever else ran on the Mac (20 Dec 2026).
  pgrep -a -x "$app_process" >/dev/null || return 1
  local newest
  newest="$(grep -h 'setState' "$app_log" 2>/dev/null | tail -1)"
  [ -n "$newest" ] && [[ "$newest" != *"-> idle"* ]]
}
if [ -n "$before_replacing" ]; then
  waited=0
  while james_is_dictating && [ "$waited" -lt "${OPENWHISPER_IDLE_WAIT_SECONDS:-120}" ]; do
    sleep 1
    waited=$((waited + 1))
  done
  if james_is_dictating; then
    echo "install refused: James is dictating ($(grep -h 'setState' "$app_log" | tail -1 | cut -c1-120)); install again once he is idle" >&2
    exit 75
  fi
fi

# Untracked app or protocol files would be built in but are not committed.
# npm install may rewrite package-lock.json while building; that is not work.
uncommitted="$(git status --porcelain --untracked-files=no -- . ':!**/package-lock.json')
$(git status --porcelain -- apps packages ':!**/package-lock.json' | grep '^??' || true)"
if [ -n "$(tr -d '[:space:]' <<<"$uncommitted")" ]; then
  echo "install refused: commit your changes first, so the installed build is a commit the next agent can merge:" >&2
  grep -v '^$' <<<"$uncommitted" >&2
  exit 2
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
  exit 2
fi
if ! git merge-base --is-ancestor "$installed_commit" HEAD; then
  echo "install refused: the installed build has work this checkout lacks." >&2
  describe_installed
  echo "Merge it first: git merge $installed_commit (or the branch named above), commit, then install again." >&2
  exit 2
fi
echo "install check: this checkout contains the installed build ($installed_commit)"
