# Android companion

## What was built

OpenWhisper now has a native Kotlin Android app in `apps/android`, targeting
Android API 36 with a minimum of API 28. It does not replace or patch Samsung
Keyboard. Android has no supported extension point for injecting controls into
another vendor's IME. Instead, a user-enabled `AccessibilityService` owns a
small `TYPE_ACCESSIBILITY_OVERLAY` microphone that follows the active keyboard.

This gives the intended S26 Ultra experience while leaving Samsung Keyboard as
the selected IME:

1. Focus a normal editable field and let Samsung Keyboard appear.
2. OpenWhisper docks its compact mic key in the left gutter beside the A key.
3. Tap once to record and again to finish.
4. The transcript goes into the box that has focus when it arrives, at its
   cursor or over its selection, and the cursor ends up after the new text.

The control is hidden when no keyboard is visible, focus is not editable, or
the platform marks a field as password/sensitive.

Some rich-text apps, including OneNote, place their editor in an embedded or
virtual view hierarchy. Android's direct input-focus lookup can return `null`
for those hierarchies even while the keyboard is visible. OpenWhisper falls
back to traversing the interactive application windows for the focused editor
and also accepts custom editors that expose the platform's set-text action
without setting the redundant editable flag. Each overlay refresh checks for
the keyboard first and looks for the focused editor only while a keyboard is
open, because the control is hidden (or floats during dictation) without one
whatever has focus. The traversal visits at most 2,000 nodes in each window and
looks up each window's root and each child only when it reaches it, since a
lookup Android has not cached is a slow call into the other app.

On Android 13 and newer, OpenWhisper also registers as an accessibility input
method editor and types the transcript through the keyboard's own
`InputConnection`, as a keyboard would: only the new text is sent, and every app
leaves the cursor after it. Replacing the whole text through the accessibility
tree is the fallback, for Android 12 and older and for boxes whose connection
cannot be read; web rich-text boxes then move the cursor to their start.

The transcript follows the user: it goes into whichever box has focus when it
arrives, even if that box moved, its text changed, or another box was tapped
while recording. If no box has focus any more, it goes into the box dictation
started in, while that is still on screen. Password and sensitive boxes are never
read or written. When there is no box to write to, a short notice says why, the
transcript is on the clipboard, and the microphone is ready for the next
dictation at once. Only a transcript that could not be copied either is an error.

## Spelling and grammar checks (OpenProof)

Off until the user turns on **Check spelling and grammar (OpenProof)** and saves a
Gemini API key; the key field shows only while the switch is on.

- **What is read:** while the switch is off, Android does not tell the service about
  typing at all: `TYPE_VIEW_TEXT_CHANGED` joins the service's event types only when it
  is on. Password and sensitive fields are never read, and password managers and
  terminals are never checked.
- **What is sent:** 0.9 seconds after typing stops, each finished sentence goes to
  Gemini, with the same prompt, guards and cache as OpenProof on the desktop. The
  estimated spend is kept in `files/openproof/usage.csv`.
- **What shows:** the number of mistakes in the top half of the microphone key. Tapping
  it lists the fixes above the field, with Accept, Ignore and Accept all. Mistakes in
  sentences already checked show at once, without waiting for Gemini on new ones.
- **How a fix is written:** `FixWriter` finds the mistake again in the input
  connection's own text (web pages count characters differently there), selects just
  it, waits 150 ms for the keyboard to finish the word it is composing (50 ms for each
  further fix), and replaces it, so everything else keeps its formatting. Touches are
  blocked from 200 ms before the first selection, the time Android needs to start it: a letter typed then would replace the selected word. If it cannot
  place a fix it stops there and says so. Before Android 13 the whole text is written instead.
- **Limit:** editors that expose no text through accessibility, only an input
  connection, are not checked.

The engine is OpenProof's own Rust crate `openproof-core`, at the commit pinned in
`apps/android/proofreader/Cargo.toml`. `scripts/build-android-proofreader.sh` builds it
into `app/src/main/jniLibs` (not in Git); a build without it runs, and says so when a
check is tried. To take a newer engine, change `rev` there and run `cargo update -p
openproof-core`.

## Architecture and safety boundaries

- `OpenWhisperAccessibilityService` observes focus and IME windows, owns the
  overlay, and coordinates dictation.
- `EditorSessionController` picks the box and the way to write into it when the
  transcript arrives, and refuses password and sensitive boxes.
  `EditorAvailability`
  holds that password/sensitive rule for the overlay and for dictation.
- `AndroidAudioRecorder` captures mono 16 kHz PCM and `WavEncoder` writes every
  WAV header: the saved recording's and each WAV upload's. While recording,
  the WAV header is brought up to date about once a second, without waiting
  for storage on the microphone thread, so a killed app still leaves a
  playable file; the file is forced to disk once, when the recording
  finishes. Transcribing a microphone recording no capture still holds first
  rewrites a header left behind its audio, as the desktop does, so all the
  audio a killed app saved is sent. The recording's `metadata.json` is
  written only when it starts and closes, and meanwhile `RecordingStore`
  reads its size from the WAV file, as the desktop does. Each recording gets
  its own handle: a stop queued for one recording never ends the next, stop
  or cancel cleans it up once, and the microphone stays taken until that
  clean-up finishes.
- If the mic sends only zeros for the first 1.5 seconds, OpenWhisper checks
  for a mute, a phone call and, on Android 10 and newer, whether Android has
  silenced this recording. It waits on the same input while blocked. Otherwise
  it tries the speech recognition input, then the unprocessed input, asking
  Android for the phone mic. Android chooses the actual device. OpenWhisper
  remembers the working source for ten minutes after the last successful
  start or recovery, or until the service restarts. Each new
  dictation leaves device selection to Android so you can still use a headset.
  A quiet pause after sound never triggers a switch.
- A disconnected recorder or 1.5 seconds of empty reads can trigger one
  reconnect. Each dictation permits at most two reopens in total. Saved audio
  stays in one file. Repeat missed words when the bars move again. If the
  recording stays silent, the failure dialog shows the attempted inputs and
  Android audio mode. These details stay with the local recording. No silent
  recording goes to transcription. If Samsung Voice Recorder is also silent,
  check Android's microphone access and close any app holding a voice session.
- `FlacFileEncoder` turns each upload part into lossless FLAC with the phone's
  own `MediaCodec` encoder, about half the bytes of WAV for speech, reading
  the part from the saved file in blocks and keeping the encoder's output
  blocks, which each upload try sends without joining them. If the phone
  cannot encode FLAC the part goes as WAV, and if the service refuses the
  FLAC (HTTP 400) the part is sent once more as WAV and later parts skip
  FLAC.
- `OpenAiHttpTranscriptionClient` sends multipart form data directly to
  `POST /v1/audio/transcriptions` using the shared default model
  (`default_transcription_model` in `packages/protocol/models.json`, read
  into `BuildConfig` at build time). Each part is copied
  into the request in blocks of at most 64 KB, from the encoded FLAC or from
  the saved file (behind a generated WAV header), so a long recording's PCM
  is never held in memory; an imported compressed file goes as it is, under
  its own name and type. A part that never reaches the silence level is not uploaded; it is
  saved as finished and empty, so a retry skips it too. A request that
  fails because the connection dropped or the service answered 429, 500,
  502, 503 or 504 is sent again after 1 s and then 3 s (a rate limit's
  Retry-After, up to 10 s, sets the wait), and a cancel ends the wait. The
  wait for an answer once the upload is sent is two minutes plus a second
  per 50 kB uploaded. This request
  shape and model are supported by the current
  [OpenAI transcription API reference](https://developers.openai.com/api/reference/resources/audio/subresources/transcriptions/methods/create).
- `TranscriptionManager`, held by `OpenWhisperApplication`, runs every
  upload, for the app screen and the dictation overlay alike. Each job has an
  origin: a dictation from the overlay runs on its own thread, and imports and
  retries from the app screen run one at a time on another, so a keyboard
  dictation never waits behind a long import. Jobs are keyed by recording:
  asking for a recording that is already being transcribed returns its job
  (the app screen joins a running dictation), so it is never uploaded (and
  paid for) twice. Each job has its own HTTP client, so cancelling one stops only
  its upload, even before it starts. The manager saves each recording's
  status. When Android recreates the app screen the upload carries on and the
  new screen shows the result. Nothing resumes by itself: a job lost with the
  app's process is marked failed when the app next starts, its finished parts
  kept, and the user taps Transcribe to send only the rest. The app screen
  lists recordings (showing each saved transcript in a card below its row with
  a Copy transcript button and Show more/Show less toggle, keeping the
  transcript across retries), submits retries and reads the saved API key on
  its own storage thread, so a status being saved or a slow disk never holds
  up the main thread.
- `AudioRules` follows the same dictation rules as the desktop, from
  `packages/protocol/audio-rules.json` (see `packages/protocol/README.md`). An
  accidental tap or a muted microphone is never uploaded. If capture did
  not already report the microphone problem, the user sees "No audio found",
  as on the desktop. The same message covers an empty transcript and a part
  that only repeats its prompt. Long recordings are split at the same upload
  size as the desktop, and their parts are joined by the same rules: each
  later part is prompted with the end of the text before it, and dropped when
  its text only repeats that prompt. `AudioRulesTest`, `LongAudioChunkingTest`
  and the desktop's Rust tests run the same examples in
  `packages/protocol/audio-examples`.
- `SecureApiKeyStore` encrypts a user-supplied API key with AES-256-GCM using a
  non-exportable Android Keystore key. App backup and device transfer are
  disabled. A saved value that can never be decrypted (malformed, a failed
  integrity check, or an invalidated Keystore key) is cleared; any other
  Keystore error keeps it, the main screen shows it as "saved, but can't be
  read right now" and a transcription fails with a retry message. A failed
  Save securely shows an error and leaves any earlier key unchanged. Until
  the key has been read into its field, Save securely with the field empty
  keeps it; Clear removes it.
  This protects the key at rest, but a rooted/compromised phone is
  outside the threat model; a managed public release should use a server-side
  token broker instead of distributing an organization key to phones.
- The accessibility and app UI share one process so settings and encrypted
  credentials remain consistent. No transcript text is written to logs.

The debug build defaults to deterministic demo transcription, which requires
no microphone, key, network, or billable request. Turn that switch off in the
app to exercise live capture.

## Reproducible test environment

From a Windows PowerShell prompt at the repository root:

```powershell
.\scripts\bootstrap-android.ps1 -WithEmulator
.\scripts\test-android.ps1
```

The bootstrap is repository-local: Temurin JDK 17, the Android command-line
tools, API 36, build tools, and a Pixel 9 Pro XL API 36 emulator are stored
below ignored `.tools` paths. Gradle is not part of it: the checked-in wrapper
(`apps/android/gradlew.bat`) downloads the version pinned in
`gradle/wrapper/gradle-wrapper.properties` on the first build and reuses it.

The test command performs a clean build and runs:

- JVM tests for cursor/selection preservation, password/sensitive rejection,
  stale focus/content rejection, overlay placement, state transitions,
  cancellation, one upload per recording, error recovery, WAV encoding, FLAC
  upload with WAV fallback, multipart requests, response parsing, and microphone shutdown races;
- Android Keystore instrumentation tests proving encrypted round-trip, clear,
  absence of plaintext in preferences, and that a value that can never be
  decrypted is cleared;
- main-screen instrumentation tests checking each label's size, colour and
  spacing, that buttons keep their written capitalisation, a saved
  recording's open, transcribe, transcript card (Copy transcript and Show
  more/Show less) buttons, and that resuming or retrying never waits for
  storage on the main thread;
- an offline end-to-end device test that enables the accessibility service,
  launches a real editable activity and software keyboard, finds and taps the
  actual overlay window, inserts the deterministic transcript, then proves the
  overlay disappears for a password field;
- Android lint and debug APK assembly.

Useful individual commands:

```powershell
.\scripts\android-emulator.ps1 start -Visible
.\scripts\android.ps1 testDebugUnitTest
.\scripts\android.ps1 connectedDebugAndroidTest
.\scripts\android.ps1 lintDebug assembleDebug
.\scripts\android-emulator.ps1 stop
```

On Linux, `scripts/test-android-linux.sh` runs the JVM tests without an
emulator, with any `--tests` filters given, keeping JDK 21 (an installed one
when there is one), the Android SDK and Gradle's downloads in
`~/.cache/openwhisper-android-linux` (`--clean` deletes them after the run).
`--robolectric` adds `MainActivityViewsTest` under Robolectric through
`scripts/android-robolectric.init.gradle`, except its API-key cases, which need
an Android Keystore Robolectric lacks.

On a Linux machine with `/dev/kvm`, one command builds the app and runs the
end-to-end dictation tests on a windowless emulator:

```bash
scripts/test-android-linux.sh --emulator
scripts/test-android-linux.sh --emulator com.openwhisper.android.OpenWhisperAccessibilityE2ETest#insertsBesideTextTypedWhileRecording
```

It takes any instrumentation classes or `class#method`s. The first run also
downloads the emulator and a 2 GB API 36 phone image into the same cache and
creates the phone there; later runs boot it again, in about 25 seconds. It fails
on a failed test, a crash, no tests or a phone that does not boot, and stops its
own emulator, never another one. The result, phone log and screen recording stay
for 30 days in the folder it prints, under
`~/.cache/openwhisper-android-linux-results`, which `--clean` leaves.

## Install on a Galaxy S26 Ultra

The public beta is a signed, non-debuggable APK:

**[Download OpenWhisper-Android.apk](https://github.com/JamesHuckle/OpenWhisper/releases/latest/download/OpenWhisper-Android.apk)**

Download that file on the phone and open it from **My Files**. Samsung Auto
Blocker may need to be disabled temporarily under **Settings > Security and
privacy > Auto Blocker**. Allow the browser or My Files to install unknown apps
when prompted, then re-enable Auto Blocker after installation.

For a developer installation instead:

1. Build the debug APK with `.\scripts\android.ps1 assembleDebug`.
2. Enable Developer options and USB debugging on the phone.
3. Install with:

   ```powershell
   .\.tools\android-sdk\platform-tools\adb.exe install -r `
     .\apps\android\app\build\outputs\apk\debug\app-debug.apk
   ```

4. Open OpenWhisper and grant microphone and notification permissions.
5. Tap **Enable accessibility overlay**, select **OpenWhisper dictation**, read
   the Android warning, and enable it only if you accept the access described
   above.
6. Keep Samsung Keyboard selected. Leave deterministic demo enabled for the
   first acceptance pass; open the built-in end-to-end test screen and verify
   mic, insertion, and password suppression.
7. Save a personal OpenAI API key, disable demo mode, and repeat with live
   speech.

## Publish a signed GitHub release APK

The first release needs a persistent Android signing key:

```powershell
.\scripts\setup-android-signing.ps1
```

The keystore is created outside the repository at
`%USERPROFILE%\.openwhisper\android\openwhisper-release.jks`; its credentials
are stored in the ignored `.env`. Back up both securely. Losing the key makes
it impossible to publish an update that existing Android installations accept.
Copy the keystore (base64-encoded) and its credentials into the repository
secrets listed in the README under "Releasing a new version".

The daily GitHub Actions release workflow (`.github/workflows/release.yml`)
builds Android when the Android app, its release script or shared protocol
changed since the last release. It builds, lints, signs and verifies the APK with
`scripts/build-android-release.ps1`: Gradle aligns and signs the release APK
with the keystore named by `OPENWHISPER_ANDROID_KEYSTORE` (the release
`signingConfig` in `apps/android/app/build.gradle.kts`; without that variable
the release APK stays unsigned and debug builds need no key). The workflow
uploads it to a draft release together with the Windows build, checks both
update feeds, publishes the release and re-downloads the public APK to check
its SHA-256 digest.

Every release publishes both a versioned APK and the stable
`OpenWhisper-Android.apk` asset used by the latest-download URL. Desktop-only releases reuse the signed APK, checksum and
update feed at their existing Android version. This keeps the stable download
available without prompting Android users to update.

It also publishes `OpenWhisper-Android-update.json`. Android 0.2.0 and newer
checks that feed daily while the accessibility service is enabled and whenever
the app is opened. A daily check that fails (no network, an HTTP error, a bad
feed) only logs one line and tries again the next day; it never stops dictation.
A system update notification opens the app, which fetches the feed again and
shows the in-app prompt for the latest release (or the update-failed message,
with the Check for updates button to retry, if that fetch fails);
one tap downloads the APK, verifies its SHA-256 digest, and opens Android's installer.
Android still requires the user to approve the install (and, on first use, to
allow OpenWhisper as an install source). Silent sideloaded updates are not
permitted by the platform.

Updates use the same `com.openwhisper.android` package and persistent signing
key, so Android performs an in-place upgrade. Shared preferences, the Android
Keystore entry, and the encrypted OpenAI API key remain untouched. Never change
the application ID or release key. Gradle takes `versionName`
from `apps/desktop/src-tauri/tauri.conf.json` and works out `versionCode` from it
(0.2.28 is 2028), so it grows with every release.

The original 0.1.0 build predates this updater and cannot be made to display a
remote prompt retroactively. Those users need to install 0.2.0 manually once;
all later releases can notify them in-app.

The automated environment validates Android 16/API 36 framework behavior and a
real software IME. A physical S26 Ultra/One UI pass is still required before
claiming Samsung-specific release certification, particularly for keyboard
geometry, battery restrictions, microphone foreground-service behavior, and
rotation/multi-window layouts.

## APKs and reports

- Debug APK: `apps/android/app/build/outputs/apk/debug/app-debug.apk`
- Signed public APK: `apps/android/app/build/outputs/apk/public/OpenWhisper-Android-v<version>.apk`
- JVM report: `apps/android/app/build/reports/tests/testDebugUnitTest/index.html`
- Device report: `apps/android/app/build/reports/androidTests/connected/debug/index.html`
- Lint report: `apps/android/app/build/reports/lint-results-debug.html`

See `docs/android-acceptance.md` for the release acceptance checklist.
