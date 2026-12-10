# WhisperFlow

WhisperFlow is a cross-platform desktop dictation app that captures live speech, transcribes with OpenAI speech models, and inserts text into the focused input target.

## Install on a Mac (Apple silicon)

1. Download **[OpenWhisper-macOS.dmg](https://github.com/JamesHuckle/OpenWhisper/releases/latest/download/OpenWhisper-macOS.dmg)**
   (Apple silicon only: M1 or newer), open it and drag OpenWhisper to
   Applications.
2. Open OpenWhisper from Applications. It is signed with the project's own
   open-source certificate but not notarised by Apple, so macOS blocks the
   first launch ("Apple could not verify OpenWhisper is free of malware").
   Click **Done**, open **System Settings > Privacy & Security**, scroll to
   Security, click **Open Anyway** next to "OpenWhisper was blocked", then
   confirm with your password or Touch ID. macOS asks only once.
3. Allow the permissions macOS asks for:
   - **Microphone**, the first time you dictate.
   - **Accessibility** (System Settings > Privacy & Security >
     Accessibility > OpenWhisper), so the shortcut works in every app and the
     text can be pasted where you were typing. Until it is on, the shortcut
     does nothing and dictated text is left on the clipboard.
   - **Input Monitoring**, if macOS lists OpenWhisper there, for the same
     shortcut.
4. Open OpenWhisper's Settings and paste your OpenAI API key.
5. Dictate: hold **Ctrl+Space** and talk, then let go; the text is pasted
   into the app you were typing in. With hold-to-talk off, Ctrl+Space starts
   and stops a dictation.

The Mac app updates itself like the Windows one: it announces a new version
at startup and installs it when you confirm. Updates are signed with the same
certificate, so macOS keeps its permissions.

## Push-to-release contract (read this first)

Every push to `main` runs the release workflow in GitHub Actions
(`.github/workflows/release.yml`). It does not matter which machine pushed: a
Windows PC, a Linux VM and an agent's worktree all release the same way.

1. It runs every test: the website, the desktop's Rust logic and UI, the
   Android unit tests and the release steps themselves.
2. When app code changed since the last release tag (anything under
   `apps/desktop`, `apps/android` or `packages/protocol`, or the
   three build scripts, except tests, the examples they read in
   `packages/protocol/audio-examples`, and Markdown), it builds and signs the
   Windows installer, the Apple silicon macOS app (disk image and update
   archive) and the Android APK. Website-only, docs-only and test-only pushes
   stop after the tests.
3. It uploads the three builds and both update feeds to a draft GitHub Release,
   checks the draft, publishes it as the latest release and then checks the
   public feeds. The release tag is created only at that point, on the pushed
   commit, so users only ever get code that is on `main`.

The workflow sets the version (the last release tag + 1) in its own copy of the
code, so commits never change it. To start a new minor or major version, raise
the version once in a normal commit: `node scripts/release.mjs set-version 0.3.0`
writes it into `apps/desktop/src-tauri/tauri.conf.json`, the only place it is
set. The Windows, macOS and Android builds all read it from there; the versions in
`Cargo.toml` and `package.json` are not used and stay as they are.

Vercel deploys `apps/web` from `main`. Users receive updates as follows:

- Windows and macOS check the signed feed at startup, announce the new
  version, and install it after the user confirms, once any dictation running then has
  delivered its text; no new dictation starts while it installs.
- Android 0.2.0 and newer checks when opened and daily while its accessibility
  service is enabled, posts an update notification, verifies the APK, and opens
  Android's required installation confirmation.
- The web app is replaced by the Vercel deployment; visitors receive the new
  version on their next page load.

If a release fails, fix the reported problem and push again, or rerun the
workflow from the Actions tab: a rerun replaces the unfinished draft. Nothing
reaches users until all three builds and both feeds are checked.

Re-running an old run is safe. Only a commit that comes after the newest
release tag is released, so an older commit is skipped ("already in vX") and a
commit whose history split from the last release fails. Just before it creates
the draft and again just before it publishes, the workflow fetches `main` and
the tags and checks that the commit is on `main`, comes after the newest
published release and gets a higher version. If a run published its release
and then stopped, rerunning it only checks that release's files and feeds; it
never marks it latest again.

Machines that used the old local release hooks should remove that setting once:

```bash
git config --unset core.hooksPath
```

## Run website locally

```bash
cd apps/web
npm install
npm run dev
```

Opens at [http://localhost:3000](http://localhost:3000). For production build: `npm run build && npm start`.

## Run OpenWhisper app locally

**Bash / WSL / Git Bash:**
```bash
./scripts/run-local.sh
```

**PowerShell (Windows):**
```powershell
.\scripts\run-local.ps1
```

**Prerequisites:** [Rust](https://rustup.rs), [Node.js](https://nodejs.org). On Linux/WSL, install native deps: `sudo apt-get install -y pkg-config libgtk-3-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev patchelf`

On WSL with GPU issues, use software rendering:
```bash
LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe WEBKIT_DISABLE_DMABUF_RENDERER=1 ./scripts/run-local.sh
```

## Rebuild the desktop app

From the repo root, run:

```powershell
cd apps/desktop
npm install
npm run tauri:build
```

That rebuilds the local Tauri desktop app bundle.

On a Mac, `./scripts/install-mac.sh` builds the app, installs it in
`/Applications`, signs it with the "OpenWhisper Local Signing" certificate
(Ctrl+Space needs Accessibility and Input Monitoring, which macOS ties to that
signature), checks the signature and starts it. This developer build never
offers the public release as an update: the release is signed with another
certificate, so installing it would drop those permissions once, and a local
build is often newer than the release.

Several agents work on OpenWhisper at once, each in its own worktree, and all
install into the same `/Applications/OpenWhisper.app`. So `install-mac.sh`
stamps each install with its commit (`Contents/Resources/installed-from.txt`)
and refuses to replace an installed build whose commit this checkout does not
contain, or to install uncommitted code
(`scripts/check-install-keeps-installed-work.sh`). When it refuses, merge the
installed commit (or `origin/main`) into your branch, commit, and install
again. `--abandon-installed-work` overrides it, only on James's own words.

`./scripts/build-macos-release.sh` builds the signed public release (app,
disk image and update archive) the way the release workflow does; it needs the
release signing secrets below.

## Android companion (Samsung Keyboard compatible)

`apps/android` is a native Kotlin companion app. Android does not provide a
supported way for a third-party app to modify Samsung Keyboard itself, so the
app keeps the selected keyboard and docks a small, user-authorized accessibility
mic beside the keyboard's A key. It records on device, sends the audio directly
to the OpenAI audio transcription endpoint as lossless FLAC (WAV when the phone
cannot encode FLAC), and safely inserts the result into
the field that was focused when recording began.

Download the signed Android beta from the public release page:

**[Download OpenWhisper for Android](https://github.com/JamesHuckle/OpenWhisper/releases/latest/download/OpenWhisper-Android.apk)**

Android 0.2.0 and newer checks for signed releases in the background, notifies
the user, verifies the downloaded APK, and opens Android's normal update
confirmation. In-place updates keep existing settings and the encrypted API
key. Users on the original 0.1.0 beta must install 0.2.0 manually once to gain
the updater.

On Windows, the repository can install its own JDK, Android SDK, and API 36
emulator under the ignored `.tools` directory:

```powershell
.\scripts\bootstrap-android.ps1 -WithEmulator
.\scripts\test-android.ps1
```

Build only:

```powershell
.\scripts\android.ps1 assembleDebug
```

APK output: `apps/android/app/build/outputs/apk/debug/app-debug.apk`.
Installation, Samsung device setup, architecture, privacy constraints, and the
test matrix are documented in [`docs/android.md`](docs/android.md).

Releases, including the signed Android APK, are published by the release
workflow (see [Releasing a new version](#releasing-a-new-version)). The Android
signing key is created once with `.\scripts\setup-android-signing.ps1`.

To build the full Windows installer on a Windows PC, run from the repo root:

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\build-windows-installer.ps1
```

Installer output: `artifacts\windows-installer\OpenWhisper_x64-setup.exe` (with the
versioned and signed build outputs also kept under
`%USERPROFILE%\openwhisper-cargo-target\release\bundle\nsis\`). The build reads
the updater signing key from `.env`. Pass `-CargoTargetDir <folder>` to compile
into another folder; the release workflow passes the one its Rust cache keeps
between releases.

This repository holds:

- `apps/desktop`: Tauri 2 desktop app (UI, tray, hotkeys, text insertion, and
  transcription: it calls OpenAI directly from Rust, with no helper process)
- `apps/android`: native Android companion and accessibility keyboard overlay
- `apps/web`: Next.js marketing site and download page (deployed on Vercel)
- `packages/protocol`: the model list and dictation rules both apps read
- `docs`: architecture and milestone plan

## Why this architecture

- Native desktop reliability for global hotkeys, focus tracking, and text insertion
- One program: the desktop app sends recordings to OpenAI itself, as the
  Android app does, so nothing else is installed or kept running beside it
- Shared model list and dictation rules, tested against the same examples on
  both apps

## Quick start

The OpenAI API key is not read from `.env`: paste it in the desktop app's Settings.

1. Install desktop dependencies:
   - `cd apps/desktop`
   - `npm install`
2. Install Rust toolchain (required by Tauri):
   - `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`
   - Restart shell, then verify with `cargo --version`.
3. Install Linux native dependencies (Linux/WSL only):
   - `sudo apt-get update`
   - `sudo apt-get install -y pkg-config libgtk-3-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev patchelf`
4. Run desktop app:
   - `npm run tauri:dev`
   - On WSL GPU-constrained setups, use software rendering:
     - `LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe WEBKIT_DISABLE_DMABUF_RENDERER=1 npm run tauri:dev`

## Releasing a new version

Releases happen **automatically** in GitHub Actions when a push to `main`
changes app code (see the push-to-release contract above). Releasing needs no
local tools: commit and push normally.

The workflow caches npm, Cargo and Gradle downloads and builds (the checked-in
Gradle wrapper fetches Gradle itself), and the JDK and Android SDK that
`scripts/bootstrap-android.ps1` installs in the folders
`scripts/android-toolchain.ps1` names (they download again only when either
script changes), so a release only rebuilds what changed.

**One-time setup:**

- Vercel project connected to this repository with production branch `main`
  and root directory `apps/web`.
- These repository secrets (Settings, Secrets and variables, Actions). The keys
  must be the ones earlier releases were signed with, or installed apps cannot
  update.

| Secret | Value |
| --- | --- |
| `TAURI_SIGNING_PRIVATE_KEY` | The existing updater private key, copied from the private secrets vault (`TAURI_SIGNING_PRIVATE_KEY` in OpenWhisper's `.env` there). Never make a new one: installed apps trust only the public key in `apps/desktop/src-tauri/tauri.conf.json` |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | Its password, only if it has one |
| `MACOS_RELEASE_SIGNING_P12_BASE64` | The self-signed "JamesHuckle Open Source Release Signing" certificate and key (SHA-1 `99595AB5DF299FA74709D4581BA960B6578EC456`), a base64 `.p12` from the vault's `macos-release-signing/.env`. Never replace it: macOS keeps a Mac user's permissions across updates only while the certificate stays the same |
| `MACOS_RELEASE_SIGNING_P12_PASSWORD` | Its password, from the same file |
| `OPENWHISPER_ANDROID_KEYSTORE_BASE64` | The Android keystore file (`OPENWHISPER_ANDROID_KEYSTORE` in `.env`), base64-encoded |
| `OPENWHISPER_ANDROID_KEY_ALIAS` | From `.env` |
| `OPENWHISPER_ANDROID_STORE_PASSWORD` | From `.env` |
| `OPENWHISPER_ANDROID_KEY_PASSWORD` | From `.env` |

Set them with the GitHub CLI so the values are never shown, for example:

```bash
gh secret set TAURI_SIGNING_PRIVATE_KEY # paste the vault's key at the hidden prompt
base64 -w0 openwhisper-release.jks | gh secret set OPENWHISPER_ANDROID_KEYSTORE_BASE64
```

**What a release run does:**

1. Test and production-build the website; test the desktop's Rust logic,
   including the transcriber against local stand-ins for OpenAI
   (`cargo test --locked -p openwhisper_core` in `apps/desktop/src-tauri`, the
   app's Rust files that need no Tauri, built with the app's own `Cargo.lock`), the desktop UI, the Android unit tests,
   `scripts/release.mjs` and, with stand-in build tools,
   `scripts/build-android-release.ps1`.
2. Decide whether app code changed since the last tag and choose the version
   (`node scripts/release.mjs plan`).
3. On Windows runners, set that version (`set-version`), then build and sign
   the Tauri NSIS installer and updater signature
   (`scripts/build-windows-installer.ps1`) and, in parallel, test, lint, build,
   sign and verify the Android APK (`scripts/bootstrap-android.ps1`, then
   `scripts/build-android-release.ps1`). Gradle works out the Android
   `versionCode` from the version (0.2.28 is 2028), so it grows with every release.
   Also in parallel, on an Apple silicon macOS runner, build the app signed
   with the release certificate (no hardened runtime, not notarised), its disk
   image and the updater archive with its signature
   (`scripts/build-macos-release.sh`).
4. Copy the fixed-name `OpenWhisper_x64-setup.exe`, `OpenWhisper-macOS.dmg` and
   `OpenWhisper-Android.apk` from the versioned builds, then upload the
   installers, disk images, Mac update archive, APKs, checksum and
   both update feeds (`latest.json` and `OpenWhisper-Android-update.json`) to a
   draft release, check that every
   file finished uploading and that both feeds are exactly the ones built for
   these files, with a valid publish date.
5. Publish the draft as latest, which tags the pushed commit, then re-download
   and check both public feeds, the public disk image and the public APK
   (`node scripts/release.mjs publish`).

**Auto-update:** Installed native apps announce an available update and guide
the user through installation. The desktop app relaunches afterward. Android
requires a system confirmation for sideloaded updates.

Detailed commands and production roadmap are in `docs/architecture.md`.

