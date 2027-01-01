# OpenWhisper: rules for agents

- **Never install over James's running OpenWhisper a build that lacks work already installed there** (rule [keep-installed-work], 10 Dec 2026). Install only with `./scripts/install-mac.sh` from committed code that contains the installed build's commit: it checks this and refuses otherwise; when it refuses, merge that commit (or `origin/main`) into your branch first. Never copy, delete or re-sign `/Applications/OpenWhisper.app` by hand; a hook refuses it. `--abandon-installed-work` only on James's own words.
- Merge finished, tested work into `main` promptly: an unmerged build James is testing is lost the moment another agent installs from `main`.
- Before merging a change to the desktop's Rust, run `scripts/check-desktop-rust.sh all` (the `core`, `linux`, `windows` and `macos` checks in turn; on Linux with no cargo it installs Rust once into `~/.cache/openwhisper-rust`, shared by every worktree; from Linux, `macos` skips the CoreAudio microphone in `native_microphone.rs`; check that on a Mac): CI compiles Windows and macOS only in release builds, after the code is on `main`.
- On Linux, run the Android unit tests with `scripts/test-android-linux.sh [--robolectric] [--clean] [test filters]`: it keeps JDK 21, the Android SDK and Gradle's downloads in `~/.cache/openwhisper-android-linux` between runs (`--clean` deletes them when done) and removes the build folders after each run. `--robolectric` also runs `MainActivityViewsTest` without an emulator, except its API-key cases.
- After changing Android dictation, run `scripts/test-android-linux.sh --emulator [class or class#method ...]` on a Linux machine with `/dev/kvm` (the Boss Games PCs have it; the cloud desktops do not): it runs the end-to-end dictation tests in `OpenWhisperAccessibilityE2ETest` on its own emulator and saves a screen recording. Never write another emulator script.
- Never quit James's installed OpenWhisper to run a dev build (`tauri dev`) while he is using it without telling him; restart the installed app when done.

## Several agents work here at once

- Each chat works in its own worktree and branch (`git worktree list` shows who is where); the primary checkout `~/code/OpenWhisper` stays on `main` and is never edited.
- Before starting and before installing: `git fetch`, `git worktree list`, and read what James runs: `cat /Applications/OpenWhisper.app/Contents/Resources/installed-from.txt`.
- To install: commit, `git merge origin/main`, then `./scripts/install-mac.sh` from your own worktree while no other build runs (`pgrep -fl '[c]argo build'`). It waits up to 2 minutes for James to finish dictating before replacing the app, then refuses; run it again later.
- After merging to `main` or installing, send each other active OpenWhisper chat one message: the commit, what changed, the files touched.
- Say so to the other chats before editing a shared file (`scripts/install-mac.sh`, the install check, `AGENTS.md`).
- When the install guard refuses, merge what it names; never override it.
- **Must-run routines (20 Dec 2026):** `must-run.json` registers the install check as `install-keeps-installed-work` (`publish`: install-mac.sh runs it). `node ~/.agents/skills/deterministic-routines/scripts/must-run.mjs prove .` must exit 0: its proofs show a check made to always pass, or always refuse, fails. Its fixture `scripts/tests/fixtures/install-check` is a small git repository kept in `dotgit/` (the proofs set `GIT_DIR=dotgit`); change the check only with its proofs and fixture.
