# WhisperFlow Architecture and Build Plan

## System overview

WhisperFlow is split into two runtime layers, in one process:

1. Desktop shell (`apps/desktop`, Tauri 2):
   - settings UI
   - transcription session controls
   - floating status UI and tray integration
2. Native control plane (`apps/desktop/src-tauri`, Rust):
   - global hotkeys
   - app focus and target detection
   - insertion engine (Unicode keystrokes for live text, clipboard paste and
     restore for the final text, UI Automation password check)
   - settings: `settings.json` in the app config folder holds the ordinary
     settings; the OpenAI API key is kept in the OS credential store (Windows
     Credential Manager, Linux Secret Service), never in the file. On macOS it
     is in `openai-api-key` next to `settings.json`, readable only by the user
     (mode 0600): the login keychain asked for the keychain password after
     every rebuild, because a self-signed app has no Apple Team ID and the
     keychain lets in only the exact code hash that was allowed. On start, a plain key left by an older version is moved into the
     credential store and removed from the file only after the move succeeds
     (`src-tauri/core/src/settings.rs`).
   - saved files: `settings.json` and each recording's `metadata.json` are
     saved through `src-tauri/core/src/json_file.rs`. It writes a `.tmp` file,
     flushes it to disk and renames it over the old file, keeping the old
     one as `.bak`; a damaged file is read from that backup instead, so a
     crash while saving never hides a recording or resets the settings. The
     Android app saves recording details with `AtomicFile`, under the lock of
     its one `RecordingStore`, which `OpenWhisperApplication` creates and the
     app screen, the dictation overlay and transcriptions share. Both apps
     keep the newest 30 recordings, plus any older one still being captured
     or transcribed (Android: `RecordingStore.reserve`; desktop: its saved
     status), which goes at the next cleanup once done. Cleanup runs when an import or a status change is saved,
     never when a capture begins, so the microphone starts without reading
     every recording's details; at ten folders or fewer, on either platform,
     it reads none.
   - debug log: `src-tauri/core/src/debug_log.rs` hands each line to Tauri's log
     plugin (`start_log` in `lib.rs`), which writes it to stderr and to
     `openwhisper.log` in the app log folder (release builds on Windows have
     no console). Only the app's own lines are written, never a library's.
     Past 1 MiB the file is renamed `openwhisper_<date>_<time>.log`,
     replacing the older one. An `openwhisper.log.1` from older versions is
     left as it is. A log folder that cannot be opened leaves the log on
     stderr only. The menu's "Open log folder" button opens the folder.
     Lines never hold dictated text, keys or prompts.
   - code layout: `src-tauri/src/lib.rs` holds the Tauri commands, the tray
     and start-up. Logic that needs no Tauri sits in the `src-tauri/core`
     crate (`settings.rs`, `recordings.rs`, `overlay_geometry.rs` and the
     files named above, in `core/src`): the app
     uses them from there, and it runs their tests on any system
     (`cargo test --locked -p openwhisper_core` in `src-tauri`). The two
     crates are one Cargo workspace with one `Cargo.lock`, so the tests
     build the same dependency versions as the app.
     `scripts/check-desktop-rust.sh all|core|linux|windows|macos` runs those
     tests or type-checks the app crate for one system (`all`: each in turn) from Linux (there
     `macos` skips the cpal microphone in `native_microphone.rs`, which needs
     Apple's audio headers, so a Mac; its thread, which records and closes
     it, is `core/src/microphone_thread.rs`, tested on any system).
     The Windows-only `text_inserter.rs` and `overlay_positioner.rs` make the
     Win32 calls, all through the `windows` crate's types and functions.
   - transcription: the app calls OpenAI itself, as the Android app does;
     nothing runs beside it. `transcription_sessions.rs` holds each
     dictation's session, `transcriber.rs` sends a saved recording (in
     parts when it is long) and tidies the text, `openai_api.rs` makes the
     two HTTP calls (reqwest with rustls; each is tried again after 1 s and
     3 s when the connection drops or the service answers 429, 500, 502, 503
     or 504, and a transcription's time limit grows with its upload) and
     `realtime.rs` is the Live websocket. The shared rules are in `audio_rules.rs` and
     `saved_parts.rs`. All of them need no Tauri, so the `core` crate runs their
     tests against local stand-ins for OpenAI.

## Data flow

1. User starts dictation from UI or global hotkey.
   The microphone opens first, in an audio context built once and kept
   suspended between recordings. The paste target is locked and the WAV
   file opened meanwhile; audio captured before the file opens is held,
   then saved first. The recording file commands run off the main thread.
   A microphone unplugged while recording ends the recording, says so and
   transcribes what was heard. On macOS, reloading the window ends the old
   page's capture, even one still opening, and the "Keep microphone ready"
   setting then decides when the microphone closes.
2. The shell starts a session (`worker_start_session`) with the settings
   saved at that moment. A Live session opens its Realtime websocket at
   once. If it cannot, the shell opens a Standard session instead and
   answers `live: false`; the page keeps recording and transcribes the saved
   recording when the user stops. Only a dictation the page started as Live
   names its recording as its session starts, so for any other, and for every
   import and retry, Live saved meanwhile or selected opens no websocket.
3. The shell saves every audio chunk once, to the recording's WAV file
   (`src-tauri/core/src/recording_store.rs`). The page sends each chunk once, as raw
   bytes with its recording's id in a header, never as base64 text. The file
   stays open while recording; its header is brought up to date about once a
   second. Its `metadata.json` is written only when the
   recording starts and closes: meanwhile the recordings list reads its size
   from the WAV file. The shell saves "transcribing" as it closes the file to
   transcribe it, or when an import or retry is finalized
   (`begin_transcription`), only once the session accepts the finalize, so a
   stopped or duplicate one never changes the saved status. At start-up, before the window can act, a recording an
   earlier run left "recording" (its header repaired) or "transcribing" is
   marked failed with a message to press Transcribe, as Android does
   (`recover_interrupted` in `src-tauri/core/src/recordings.rs`).
   A recording the window left open when it reloaded is closed, complete, and
   marked failed with the same message, as the new page starts loading
   (`close_left_open`), after the old page's sessions that were not yet
   finishing are stopped and their Live websockets closed, even one still
   opening (`Sessions::stop_left_open`), so recordings never close each other, a new one never
   waits for an earlier one's file, and pruning can delete it later.
   Each chunk is queued for the file and, in a Live recording, for its session
   (`append_audio` in `src-tauri/core/src/recordings.rs`). A thread per recording
   writes the file and a task per session streams to the Realtime websocket,
   so a slow disk never holds up Live text. A failed write is reported when
   the recording is finalized, or by `recording_wait_until_saved`, which a
   cancel asks before it says whether the audio is saved. Audio captured before the
   websocket opens waits in the queue and is sent first. A recording cancelled
   before then streams none of it (`recording_stop_live`). The session only
   counts the bytes it sent and notes whether they are all silent, to tell
   silence or a quick tap from speech at the end. A Live session moves to a
   new connection every 25 minutes of audio and joins the text.
4. The session pushes transcript updates and the final text as events.
5. The shell finalizes the transcription (`worker_finalize_session_audio`,
   given the recording's id) as the session's own mode needs. A recording
   whose audio could not all be written to its file fails here. A Live session
   sends the audio still queued, commits it and waits for the text; a
   connection that closes without it is an error. When the Live text cannot be had (a chunk could not
   be sent, the connection is gone, or finalizing fails),
   the shell transcribes the saved recording once with the Standard model in
   the same session, and that final text is pasted over the Live draft. A
   Live session whose audio was not all sent checks the file for speech, not
   the bytes it was sent. Each fallback logs `using Standard`, so the Windows
   Live smoke test (`qa/windows-overlay/realtime-target-smoke.py`, a normal
   dictation of a WAV in place of the microphone) fails when one ran. A Live
   session whose saved recording cannot be prepared keeps its Live text,
   without the fallback. For standard transcription the shell
   closes the WAV file and the transcriber reads it from disk in parts, each
   part a fixed byte range that fits one upload as WAV, one request each; a long recording's later parts are
   prompted with the text before them. For a microphone recording each part
   is encoded in memory as lossless FLAC just before it is sent
   (`src-tauri/core/src/flac_upload.rs`, about half the bytes for speech). The log
   records how long it took (`encode_ms`, about 65 ms per minute of audio in
   an ignored timing test in that file) and the WAV and FLAC sizes. When the
   FLAC cannot be made, is larger than one upload or the service refuses it,
   that part's WAV is sent instead, and so are the parts after it. The parts
   are the same as FLAC or WAV, so a retry never sends audio whose text was
   already saved. A recording sent in parts has each finished part saved
   in `parts.json` beside it (`parts_path`, saved the same crash-safe way through
   `json_file.rs`, with no backup), so a retry after a failure reads and sends
   only the parts that did not finish. A silent part (the same silence level
   as the whole-recording check) is never uploaded and is saved as finished
   and empty, and a part whose text only repeats its prompt is kept with no
   text, as on Android. The shell deletes that file once the transcription completes
   or the recording is pruned. Android saves its parts the same way
   (`SavedParts.kt`). Retrying a saved
   recording sends only its id
   the same way, and an imported file is copied on disk after the native
   file picker returns its path, so audio never passes through the UI.
6. Native insertion engine writes the text into the field that was focused when
   the recording started, after checking that field again.

One-way data flow rule:
- UI and tree components never mutate parent-owned commit state during initialization.
- Pending state remains local until explicit save/commit action.

## Session commands and events

The window calls three commands; they kept the names they had when a Python
worker did the work:

- `worker_start_session { recordingId? }` returns `{ session_id, live }`,
  using the saved key and model. `recordingId` names a Live recording, whose
  audio the session streams; without it no Live connection opens. `live` is
  false when the session is a Standard one.
- `worker_finalize_session_audio { sessionId, recordingId }`
  finishes a session. A Standard one is transcribed from its saved recording
  and fails without it. A Live one (its audio is always 24 kHz 16-bit mono
  PCM) falls back to the saved recording with Standard, when it can be read.
- `worker_stop_session { sessionId }` cancels the session's token: a running
  upload or tidy request is dropped at once, and the session sends no more
  events. It fails once the session has sent its `final` or `error` event:
  only one of them wins.

Only the start returns a value. The others return nothing when they succeed,
and errors as `code: message` text, such as
`bad_request: Unknown session_id`.

Live text, warnings and the result reach the window as the
`worker-session-event` Tauri event. A `final` or `error` event is the
session's last, after which the session is forgotten. Its transcript
("complete") or error ("failed") is saved with its recording first, so a
reloaded window cannot lose it and a later cancel never replaces it. `saved`
says whether that worked; the window saves a failure itself only when not:

```json
{ "session_id": "...", "event": { "type": "partial", "text": " and then the meeting" } }
```

Errors and warnings never quote the request: a failed transcription's
message has the vocabulary prompt removed, and a failed tidy pass reports
only the error type, status and code.

## Windows insertion engine

What the code in `apps/desktop/src-tauri/src/text_inserter.rs` does,
with the write rules in `paste_target.rs`:

1. Windows focus-change events (`SetWinEventHook`) track the last focused
   window outside OpenWhisper, so that clicking the pill still knows where
   the user was. Nothing polls: the keyboard hook reports Ctrl and Space to
   the Ctrl+Space gesture shared with macOS (`core/src/ctrl_space_shortcut.rs`),
   which sends each action to a dispatcher thread in the order the keys were
   pressed, the settings menu is sent the program's name only when it changes, and the
   mouse hook wakes the pill's monitor check only when the
   cursor enters another monitor. That check then runs every 100 ms until
   the pill has moved, and otherwise once every 5 s for display changes.
   The pill moves while hidden and is shown once it has settled; if a move
   fails, a visible pill is shown again where it was and the move is retried
   after 1 s. A pill hidden on purpose stays hidden.
2. When a recording starts, `capture_paste_target` locks that window and its
   focused control for live typing. Focus tracking never changes it.
3. Before every write the target is checked again:
   - the locked window still exists and has focus; it gets focus back only
     when the user merely clicked OpenWhisper, never from another app;
   - the focused control is the one locked at the start;
   - the focused field is not a password field (UI Automation `IsPassword`,
     plus `ES_PASSWORD` on classic edit controls);
   - the user has not pressed a key or clicked outside OpenWhisper since the
     last write (low-level keyboard and mouse hooks);
   - Alt and Windows are not held.
4. Live pieces (`type_to_target`) are typed as `SendInput` Unicode keystrokes,
   never through the clipboard. A classic edit control (Notepad) loses letters
   sent that fast, so it gets each piece in one `EM_REPLACESEL`. Line breaks and tabs are typed as spaces. A
   held Ctrl is released first. Once a check fails, or Windows refuses a key,
   live typing stops for the rest of the recording.
5. The final text (`insert_final_text`) replaces the live draft with Backspace
   (in a classic edit control, by selecting it and pasting over it) only when
   every check passed, live typing never stopped and the text before the cursor
   is still the draft, wherever UI Automation can read it. Otherwise it
   is pasted after the draft and nothing is deleted. If the user moved to
   another window (on macOS, another app), the text is pasted there instead
   (`final_target`) and stays on the clipboard, in case no text field has
   focus; a live draft stays where it was typed. If the window cannot be
   written to or the field is a password field, the transcript is only put on
   the clipboard and the user is told why.
6. The final paste saves the clipboard, sets the text marked to stay out of
   clipboard history, cloud sync and clipboard monitors, only then deletes
   the draft, presses Ctrl+V, waits for the target to handle it, then
   restores the saved clipboard unless something else was copied meanwhile:
   our item carries a format of its own, which any other copy removes.
   If Windows refuses the keys, the transcript stays on the clipboard. Bitmaps are restored in their
   DIB form; GDI-handle and private formats are not restored.
7. The app saves the transcript with its recording before any of this. If copying
   or pasting then fails, the user is told it was saved and can copy it from
   the recording in the menu; the recording is never marked failed, so it is
   not transcribed (and paid for) again.

Not built yet: writing through UI Automation `ValuePattern` / `TextPattern`
and app-specific adapters.

## The pill on macOS

As on Windows, the pill is above every other window and follows the cursor
to the screen it is on (`PillPlacement` in `mac_overlay_positioner.rs`,
loaded as `overlay_positioner`, as on Windows):

- Its window is at the screen-saver level (1000), above the Dock, the menu
  bar and other apps' floating windows, on every Space and over full-screen
  apps (collection behaviour CanJoinAllSpaces, Stationary, IgnoresCycle and
  FullScreenAuxiliary). It is brought to the front of that level each time
  it is shown or its layout is committed while visible.
- A second, listen-only event tap in `mac_text_inserter.rs` sees cursor
  moves and wakes the follower only when the cursor enters another screen.
  The follower then needs the cursor on that screen for two checks 100 ms
  apart and moves the pill there, at the bottom centre above the Dock;
  otherwise it checks once every 5 s for display changes. A pill hidden on
  purpose moves but stays hidden.
- Each layout the page commits is placed, then shown or hidden, in one job
  on the main thread, the thread every reveal runs on, so the hide of an
  older layout never follows a Settings reveal from the menu bar. The pill's
  size and position are set through AppKit at once (Tao would queue them
  until after the show), so it is never shown where it was.

## Build milestones

### Milestone 1: Core MVP
- Tauri shell with session controls
- session commands from the window to the native transcriber
- OpenAI model listing and test transcription endpoint

### Milestone 2: Streaming
- session event push stream (Tauri events)
- partial/final transcript events in desktop UI
- realtime session transport to OpenAI speech endpoint

### Milestone 3: Native reliability
- hotkey registration
- focus target resolver
- insertion into more editors (UI Automation text patterns, app adapters)

### Milestone 4: Product polish
- profiles per app
- rewrite/command mode
- updater, crash reporting, signed builds

## Local development

### Desktop

The API key and transcription model come only from the app's settings.
Optional environment variables:
- `OPENWHISPER_POLISH_MODEL`, `OPENWHISPER_POLISH_REASONING`: optional
  tidy model and reasoning effort (default `gpt-5-nano`, `minimal`)

Use your package manager (`npm`, `pnpm`, or `bun`) and run Tauri dev mode.
On Linux (including WSL), saving the API key in the app needs a running
Secret Service such as GNOME Keyring (`gnome-keyring-daemon`). Without one,
the app reports that it could not save the key securely.

## Definition of done for production

- Dictation works in Chrome text fields, Electron apps, and common native editors.
- p95 final transcript latency under 1.2s.
- Insertion success over 95% on support matrix.
- Global hotkey and focus switching remain stable for long sessions.

