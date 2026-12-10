#[cfg(target_os = "windows")]
mod overlay_positioner;
// The macOS microphone, opened natively rather than through WebKit.
mod native_microphone;
// macOS: the pill's place above the Dock or taskbar (mac_overlay_positioner.rs).
#[cfg(target_os = "macos")]
mod mac_overlay_positioner;
// Writes dictated text into the field focused when recording began.
#[cfg(target_os = "windows")]
mod text_inserter;
// macOS: the same calls, through the event tap and Cmd+V (mac_text_inserter.rs).
#[cfg(target_os = "macos")]
#[path = "mac_text_inserter.rs"]
mod text_inserter;

use openwhisper_core::{
    ctrl_space_shortcut, debug_log, log_line, overlay_geometry, paste_target, recording_store, recordings, settings,
    sync, transcriber, transcription_sessions,
};

use anyhow::{anyhow, Result};
use ctrl_space_shortcut::CTRL_SPACE;
use overlay_geometry::OverlayRevealIntent;
#[cfg(target_os = "macos")]
use overlay_geometry::OverlayLayoutSpec;
use paste_target::WriteOutcome;
use recordings::{
    append_audio, begin_recording, begin_transcription, close_left_open, finish_recording,
    import_recording, list_menu_recordings, read_recording_metadata, recording_parts_path,
    recover_interrupted, stop_live_audio, take_live_audio, wait_until_saved, ActiveRecording,
    RecordingMetadata,
};
use serde::{Deserialize, Serialize};
use settings::{frontend_settings_from, AppSettings, FrontendSettings, SettingsChange};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use sync::lock;
use tauri::{
    ipc::{InvokeBody, Request},
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::TrayIconBuilder,
    webview::PageLoadEvent,
    AppHandle, Emitter, LogicalSize, Manager, State, Window, WindowEvent,
};
#[cfg(target_os = "macos")]
use tauri::LogicalPosition;
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_log::{attach_logger, log::LevelFilter, RotationStrategy, Target, TargetKind};
use tauri_plugin_opener::OpenerExt;
use transcriber::SavedAudio;
use transcription_sessions::{SessionStart, Sessions, SESSION_EVENT};

#[derive(Default)]
struct AppState {
    // Set once the app starts. Each dictation is a session here; none waits
    // for another, so Cancel and settings saves never queue behind one.
    transcription: OnceLock<Sessions>,
    settings: std::sync::Mutex<AppSettings>,
    #[cfg(target_os = "windows")]
    pill: overlay_positioner::PillPlacement,
    #[cfg(target_os = "macos")]
    overlay_layout: std::sync::Mutex<Option<OverlayLayoutSpec>>,
    // The screen the pill was last placed on, so it can follow the cursor.
    #[cfg(target_os = "macos")]
    pill_anchor: std::sync::Mutex<Option<overlay_geometry::OverlayAnchor>>,
    // Microphone recordings in progress, by recording id. Each keeps its
    // file open until the recording is transcribed or finished, or the page
    // that started it is reloaded.
    recordings: std::sync::Mutex<HashMap<String, ActiveRecording>>,
    // How many pages the main window has started loading.
    page_loads: AtomicU64,
}

/// Sizes the pill window and puts it at the bottom centre of the screen under
/// the cursor, above the Dock or taskbar (macOS). Logs where it landed.
#[cfg(target_os = "macos")]
fn place_on_mac(window: &Window, layout: OverlayLayoutSpec) -> Result<(), String> {
    let Some((anchor, scale, detail)) = mac_overlay_positioner::cursor_anchor() else {
        return Ok(());
    };
    let (x, y) = mac_overlay_positioner::pill_position(anchor, scale, layout);
    window
        .set_size(LogicalSize::new(layout.width, layout.height))
        .map_err(|e| e.to_string())?;
    window
        .set_position(LogicalPosition::new(x, y))
        .map_err(|e| e.to_string())?;
    *lock(&window.state::<Arc<AppState>>().pill_anchor) = Some(anchor);
    let scale = window.scale_factor().unwrap_or(1.0);
    let read_back = window
        .outer_position()
        .ok()
        .zip(window.outer_size().ok())
        .map(|(at, size)| {
            let (at, size) = (at.to_logical::<f64>(scale), size.to_logical::<f64>(scale));
            format!("({}, {}) {}x{}", at.x, at.y, size.width, size.height)
        });
    log_line!(
        "layout",
        "mac commit {detail} position=({x}, {y}) size={}x{} read_back={read_back:?}",
        layout.width,
        layout.height
    );
    Ok(())
}

/// A dictation started with Ctrl+Space: the pill gives up the keyboard if its
/// menu held it, so the transcript is pasted into the user's app (macOS).
fn give_keyboard_back(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    if let Some(window) = app.get_webview_window("main") {
        let window = window.as_ref().window();
        let _ = app.run_on_main_thread(move || mac_overlay_positioner::give_keyboard_back(&window));
    }
    #[cfg(not(target_os = "macos"))]
    let _ = app;
}

/// Runs `job` on the main thread and waits for its result (macOS: AppKit's
/// screens and windows are read there).
#[cfg(target_os = "macos")]
fn on_main_thread<T: Send + 'static>(
    app: &AppHandle,
    job: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (done, result) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        let _ = done.send(job());
    })
    .ok()?;
    result.recv().ok()
}

/// Moves the pill to the screen the cursor is on, forever, as Windows'
/// `follow_cursor_monitor` does (macOS). It sleeps until the event tap sees
/// the cursor enter another screen, or for at most 5 s to catch display
/// changes, then needs the cursor on the new screen for two checks 100 ms
/// apart. A hidden pill moves but stays hidden.
#[cfg(target_os = "macos")]
fn follow_cursor_screen(app: &AppHandle, woken: std::sync::mpsc::Receiver<()>) {
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::Duration;
    const FOLLOW_INTERVAL: Duration = Duration::from_millis(100);
    const FALLBACK_INTERVAL: Duration = Duration::from_secs(5);
    let state = Arc::clone(app.state::<Arc<AppState>>().inner());
    let mut screen_transition = overlay_geometry::MonitorTransitionDebouncer::default();
    loop {
        if let Err(RecvTimeoutError::Disconnected) = woken.recv_timeout(FALLBACK_INTERVAL) {
            // The event tap has gone: check on a timer instead.
            std::thread::sleep(FOLLOW_INTERVAL);
        }
        while woken.try_recv().is_ok() {}
        screen_transition.reset();
        loop {
            let sample_state = Arc::clone(&state);
            let Some((Some(cursor), committed)) = on_main_thread(app, move || {
                let cursor = mac_overlay_positioner::cursor_anchor().map(|(anchor, ..)| anchor);
                (cursor, *lock(&sample_state.pill_anchor))
            }) else {
                break;
            };
            if committed == Some(cursor) {
                break;
            }
            if screen_transition.observe(committed, cursor).is_some() {
                let handle = app.clone();
                on_main_thread(app, move || move_pill_to_cursor_screen(&handle));
                break;
            }
            std::thread::sleep(FOLLOW_INTERVAL);
        }
    }
}

/// Places the pill on the cursor's screen with its last layout. Main thread.
#[cfg(target_os = "macos")]
fn move_pill_to_cursor_screen(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let Some(layout) = *lock(&app.state::<Arc<AppState>>().overlay_layout) else {
        return;
    };
    let window = window.as_ref().window();
    match place_on_mac(&window, layout) {
        Ok(()) => log_line!("window", "monitor commit {:?}", *lock(&app.state::<Arc<AppState>>().pill_anchor)),
        Err(err) => log_line!("window", "monitor switch failed: {err}"),
    }
    mac_overlay_positioner::keep_pill_above_everything(&window);
}

fn recordings_root(app_handle: &AppHandle) -> Result<PathBuf, String> {
    let mut root = app_handle
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to resolve app data directory: {e}"))?;
    root.push("recordings");
    Ok(root)
}

/// Opens a file or folder in the program the OS picks for it.
fn open_path(app_handle: &AppHandle, path: &Path) -> Result<(), String> {
    app_handle
        .opener()
        .open_path(path.to_string_lossy().to_string(), None::<&str>)
        .map_err(|e| e.to_string())
}

// The recording commands create, write and list files, which antivirus
// scans can slow on Windows. `async` runs them off the main thread, so the
// pill never freezes; the page sends a recording's chunks one at a time, so
// they still arrive in order.
#[tauri::command(async)]
fn recording_begin(
    app_handle: AppHandle,
    state: State<'_, Arc<AppState>>,
    name: String,
    live: bool,
) -> Result<String, String> {
    let root = recordings_root(&app_handle)?;
    begin_recording(&state.recordings, &root, name, live, &state.page_loads)
}

/// Takes an open recording's next audio, for its WAV file and, when it is
/// Live, its session (core/src/recordings.rs). The page sends raw bytes, with the
/// recording's id in a header: they skip the base64 text a JSON argument
/// needs, so a chunk is never encoded on the page's main thread. If the
/// webview blocks Tauri's IPC protocol, Tauri sends the same bytes as a JSON
/// list of numbers instead, which is read here too.
///
/// The recording's `metadata.json` is not rewritten while it records: the
/// recordings list reads the size of an open recording from its file, and
/// closing the recording saves the final size.
#[tauri::command(async)]
fn recording_append_chunk(
    request: Request<'_>,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    let recording_id = request
        .headers()
        .get("recording-id")
        .and_then(|value| value.to_str().ok())
        .ok_or("The audio chunk has no recording-id header")?;
    let chunk = match request.body() {
        InvokeBody::Raw(bytes) => bytes.clone(),
        InvokeBody::Json(value) => {
            Vec::<u8>::deserialize(value).map_err(|e| format!("Invalid audio chunk: {e}"))?
        }
    };
    append_audio(&state.recordings, recording_id, chunk)
}

/// Waits until an open recording's audio so far is in its file. Fails if any
/// of it could not be written.
#[tauri::command(async)]
fn recording_wait_until_saved(
    state: State<'_, Arc<AppState>>,
    recording_id: String,
) -> Result<(), String> {
    wait_until_saved(&state.recordings, &recording_id)
}

/// Streams no more of a recording that was cancelled or failed while its Live
/// session was still opening.
#[tauri::command(async)]
fn recording_stop_live(state: State<'_, Arc<AppState>>, recording_id: String) {
    stop_live_audio(&state.recordings, &recording_id);
}

/// Lets the user choose an audio file and copies it into the saved
/// recordings, straight from disk. Returns the new recording's id, or None
/// when the user cancels.
#[tauri::command]
async fn recording_import(app_handle: AppHandle) -> Result<Option<String>, String> {
    let dialog_app = app_handle.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        let mut dialog = dialog_app
            .dialog()
            .file()
            .set_title("Choose an audio file to transcribe")
            .add_filter("Audio", recording_store::IMPORT_EXTENSIONS);
        if let Some(window) = dialog_app.get_webview_window("main") {
            dialog = dialog.set_parent(&window);
        }
        dialog.blocking_pick_file()
    })
    .await
    .map_err(|e| e.to_string())?;
    let Some(picked) = picked else {
        return Ok(None);
    };
    let source = picked.into_path().map_err(|e| e.to_string())?;
    let root = recordings_root(&app_handle)?;
    // A large file copies on a blocking thread, not an async worker.
    tauri::async_runtime::spawn_blocking(move || import_recording(&root, &source))
        .await
        .map_err(|e| e.to_string())?
        .map(Some)
}

/// Marks a saved recording as being transcribed and describes it for a
/// session to read from disk, so its audio never passes through the UI.
fn saved_recording(
    state: &AppState,
    app_handle: &AppHandle,
    recording_id: &str,
) -> Result<SavedAudio, String> {
    let root = recordings_root(app_handle)?;
    let metadata =
        begin_transcription(&state.recordings, &root, recording_id).map_err(|e| e.to_string())?;
    let audio_path = root.join(recording_id).join(&metadata.file_name);
    let microphone = metadata.source == "microphone";
    if microphone {
        // A recording the app did not finish (it stopped while recording)
        // has a header up to a second behind its audio. It is repaired
        // before the session checks the recording for speech.
        recording_store::repair_wav_header(&audio_path, recording_store::MICROPHONE_SAMPLE_RATE)
            .map_err(|e| format!("Could not read saved recording: {e}"))?;
    }
    Ok(SavedAudio {
        audio_path,
        mime_type: metadata.mime_type,
        microphone,
        // A long recording's finished parts are kept here, so a retry after
        // a failure sends only the rest. Removed once it completes.
        parts_path: Some(recording_parts_path(&root, recording_id)),
    })
}

#[tauri::command(async)]
fn recording_finish(
    app_handle: AppHandle,
    state: State<'_, Arc<AppState>>,
    recording_id: String,
    status: String,
    transcript: String,
    error: String,
) -> Result<(), String> {
    let root = recordings_root(&app_handle)?;
    finish_recording(&state.recordings, &root, &recording_id, status, transcript, error)
        .map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn recording_list(app_handle: AppHandle) -> Result<Vec<RecordingMetadata>, String> {
    let root = recordings_root(&app_handle)?;
    list_menu_recordings(&root).map_err(|e| e.to_string())
}

#[tauri::command]
fn recording_open(app_handle: AppHandle, recording_id: String) -> Result<(), String> {
    let root = recordings_root(&app_handle)?;
    let metadata = read_recording_metadata(&root, &recording_id).map_err(|e| e.to_string())?;
    let audio_path = root.join(recording_id).join(metadata.file_name);
    open_path(&app_handle, &audio_path)
}

#[tauri::command]
fn recordings_open_folder(app_handle: AppHandle) -> Result<(), String> {
    let root = recordings_root(&app_handle)?;
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    open_path(&app_handle, &root)
}

/// Opens the folder holding `openwhisper.log` (start_log), so a user
/// can send it when something went wrong.
#[tauri::command]
fn logs_open_folder(app_handle: AppHandle) -> Result<(), String> {
    let dir = app_handle.path().app_log_dir().map_err(|e| e.to_string())?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    open_path(&app_handle, &dir)
}

fn transcription(state: &AppState) -> Result<&Sessions, String> {
    state
        .transcription
        .get()
        .ok_or_else(|| "The transcriber did not start".to_string())
}

#[tauri::command]
async fn app_get_settings(state: State<'_, Arc<AppState>>) -> Result<FrontendSettings, String> {
    let settings = lock(&state.settings).clone();
    Ok(frontend_settings_from(&settings))
}

#[tauri::command]
async fn app_get_openai_api_key(state: State<'_, Arc<AppState>>) -> Result<String, String> {
    let settings = lock(&state.settings).clone();
    Ok(settings.openai_api_key)
}

#[tauri::command]
async fn app_save_settings(
    app_handle: AppHandle,
    state: State<'_, Arc<AppState>>,
    change: SettingsChange,
) -> Result<FrontendSettings, String> {
    // One save at a time, from reading the settings to storing them, so two
    // saves never undo each other's change or API key.
    static SAVING_SETTINGS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _saving = lock(&SAVING_SETTINGS);
    let path = settings_path(&app_handle).map_err(|e| e.to_string())?;
    let current = lock(&state.settings).clone();
    let updated = settings::save_change(&path, current, change, &api_key_store(&path))?;
    *lock(&state.settings) = updated.clone();

    CTRL_SPACE.set_hold_to_talk_enabled(updated.hold_to_talk);
    native_microphone::set_microphone_ready(updated.microphone_ready);

    // The next dictation reads the new settings when it starts.
    Ok(frontend_settings_from(&updated))
}

// The session commands keep their worker_ names so the window's calls stay
// the same; the work is done here, in the app.

/// Starts a session. Only a Live dictation names its recording, whose audio
/// the session then streams; every other one opens no Live connection.
#[tauri::command]
async fn worker_start_session(
    state: State<'_, Arc<AppState>>,
    recording_id: Option<String>,
) -> Result<SessionStart, String> {
    // The session keeps the settings saved at this moment, so a saved change
    // applies to the next dictation. The lock is released here, before the
    // Live connection is awaited.
    let settings = lock(&state.settings).clone();
    let live_audio = recording_id.and_then(|id| take_live_audio(&state.recordings, &id));
    transcription(&state)?.start(settings, live_audio).await
}

/// Stops a session at once, even while it is being transcribed.
#[tauri::command]
async fn worker_stop_session(
    state: State<'_, Arc<AppState>>,
    session_id: String,
) -> Result<(), String> {
    transcription(&state)?.stop(&session_id)
}

/// Finishes a session; the result arrives as its final or error event. A
/// Standard session transcribes its saved recording. A Live one does so only
/// when the Live text cannot be had.
#[tauri::command]
async fn worker_finalize_session_audio(
    app_handle: AppHandle,
    state: State<'_, Arc<AppState>>,
    session_id: String,
    recording_id: String,
) -> Result<(), String> {
    // A recording whose audio could not all be saved fails here, and its
    // session is never asked for text. A slow disk waits on a blocking thread.
    let app_state = state.inner().clone();
    let id = recording_id.clone();
    tauri::async_runtime::spawn_blocking(move || wait_until_saved(&app_state.recordings, &id))
        .await
        .map_err(|e| e.to_string())??;
    let sessions = transcription(&state)?;
    sessions
        .finalize(&session_id, || saved_recording(&state, &app_handle, &recording_id))
        .await
}

#[tauri::command]
fn debug_log(message: String) -> Result<(), String> {
    log_line!("frontend", "{message}");
    Ok(())
}

#[tauri::command]
fn get_foreground_app() -> Option<String> {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        text_inserter::foreground_app_name()
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        None
    }
}

#[tauri::command]
fn open_api_keys_page(app_handle: AppHandle) -> Result<(), String> {
    app_handle
        .opener()
        .open_url("https://platform.openai.com/api-keys", None::<&str>)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn copy_to_clipboard(text: String) -> Result<(), String> {
    arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.set_text(text))
        .map_err(|e| e.to_string())
}

/// Lock the field the user is in for the whole recording.
#[tauri::command]
fn capture_paste_target() {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    text_inserter::capture_target();
}

/// Type one live piece of the transcript into the locked field.
#[tauri::command]
async fn type_to_target(text: String) -> Result<WriteOutcome, String> {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        tauri::async_runtime::spawn_blocking(move || text_inserter::type_live(&text))
            .await
            .map_err(|e| e.to_string())
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = text;
        Ok(WriteOutcome::Stopped(paste_target::Blocked::Unsupported))
    }
}

/// Write the final transcript into the locked field, replacing the live
/// draft only when it is safe to delete.
#[tauri::command]
async fn insert_final_text(text: String) -> Result<WriteOutcome, String> {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        tauri::async_runtime::spawn_blocking(move || text_inserter::insert_final(&text))
            .await
            .map_err(|e| e.to_string())?
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        copy_to_clipboard(text)?;
        Ok(WriteOutcome::Copied(paste_target::Blocked::Unsupported))
    }
}

/// macOS: lets the pill take the keyboard, or not, from now on: only while its
/// menu is open or after "Show Pill". A visible pill that may takes it at once.
#[tauri::command]
fn overlay_set_can_take_keyboard(window: Window, allowed: bool) {
    #[cfg(target_os = "macos")]
    {
        mac_overlay_positioner::set_pill_can_take_keyboard(allowed);
        if allowed {
            mac_overlay_positioner::keep_pill_above_everything(&window);
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (window, allowed);
}

#[tauri::command]
async fn overlay_apply_layout(
    window: Window,
    state: State<'_, Arc<AppState>>,
    width: f64,
    height: f64,
    device_pixel_ratio: f64,
    visible: bool,
) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    if state.pill.apply_layout(&window, width, height, device_pixel_ratio, visible).await? {
        return Ok(());
    }
    // Windows' text size is the only reason the page's CSS pixels differ from
    // the window's logical pixels; elsewhere the page's size is used as it is.
    #[cfg(not(target_os = "windows"))]
    let _ = device_pixel_ratio;

    // Stored and placed on the main thread, in order with reveal_window's
    // placements, so a reveal never puts back an older size.
    #[cfg(target_os = "macos")]
    {
        let (done, placed) = tokio::sync::oneshot::channel();
        let (state, target) = (Arc::clone(state.inner()), window.clone());
        window
            .run_on_main_thread(move || {
                let layout = OverlayLayoutSpec { width, height };
                *lock(&state.overlay_layout) = Some(layout);
                let _ = done.send(place_on_mac(&target, layout));
            })
            .map_err(|e| e.to_string())?;
        placed.await.map_err(|e| e.to_string())??;
    }
    #[cfg(not(target_os = "macos"))]
    window
        .set_size(tauri::Size::Logical(LogicalSize::new(width, height)))
        .map_err(|e| e.to_string())?;
    if visible {
        window.show().map_err(|e| e.to_string())?;
        // The listening pill can appear while the window is already up;
        // bring it to the front every time, as Windows does.
        #[cfg(target_os = "macos")]
        mac_overlay_positioner::keep_pill_above_everything(&window);
    } else {
        window.hide().map_err(|e| e.to_string())?;
    }

    Ok(())
}

fn settings_path(app_handle: &AppHandle) -> Result<PathBuf> {
    let mut dir = app_handle
        .path()
        .app_config_dir()
        .map_err(|e| anyhow!("Failed to resolve app config directory: {e}"))?;
    dir.push("settings.json");
    Ok(dir)
}

/// Loads the settings and the API key, moving a plain-text key from the
/// settings file into the API key store.
fn load_settings_and_api_key(app_handle: &AppHandle) -> AppSettings {
    match settings_path(app_handle) {
        Ok(path) => {
            let started = std::time::Instant::now();
            let loaded = settings::load_settings_and_key(Some(&path), &api_key_store(&path));
            log_line!(
                "settings",
                "API key present={} read_ms={}",
                !loaded.openai_api_key.is_empty(),
                started.elapsed().as_millis()
            );
            loaded
        }
        Err(e) => {
            log_line!("settings", "load failed, using defaults: {e}");
            AppSettings::default()
        }
    }
}

/// Where the OpenAI API key is kept. macOS: a file only the user can read,
/// next to settings.json, because the login keychain asks for the keychain
/// password after every rebuild of a self-signed app (no Apple Team ID).
#[cfg(target_os = "macos")]
fn api_key_store(settings_path: &Path) -> settings::PrivateFileSecretStore {
    settings::PrivateFileSecretStore { path: settings_path.with_file_name("openai-api-key") }
}

#[cfg(not(target_os = "macos"))]
fn api_key_store(_settings_path: &Path) -> CredentialStore {
    CredentialStore
}

#[cfg(not(target_os = "macos"))]
const API_KEY_CREDENTIAL_SERVICE: &str = "com.openwhisper.app";
#[cfg(not(target_os = "macos"))]
const API_KEY_CREDENTIAL_USER: &str = "openai-api-key";

/// The OS credential store: Windows Credential Manager or the Linux Secret
/// Service.
#[cfg(not(target_os = "macos"))]
struct CredentialStore;

#[cfg(not(target_os = "macos"))]
impl CredentialStore {
    fn entry() -> Result<keyring::Entry, String> {
        keyring::Entry::new(API_KEY_CREDENTIAL_SERVICE, API_KEY_CREDENTIAL_USER)
            .map_err(|e| e.to_string())
    }
}

#[cfg(not(target_os = "macos"))]
impl settings::SecretStore for CredentialStore {
    fn read(&self) -> Result<Option<String>, String> {
        match Self::entry()?.get_password() {
            Ok(key) => Ok(Some(key)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn read_bytes(&self) -> Result<Option<Vec<u8>>, String> {
        match Self::entry()?.get_secret() {
            Ok(bytes) => Ok(Some(bytes)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn write(&self, key: &str) -> Result<(), String> {
        Self::entry()?.set_password(key).map_err(|e| e.to_string())
    }

    fn write_bytes(&self, bytes: &[u8]) -> Result<(), String> {
        Self::entry()?.set_secret(bytes).map_err(|e| e.to_string())
    }

    fn delete(&self) -> Result<(), String> {
        match Self::entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

fn make_tray_icon() -> tauri::image::Image<'static> {
    let bytes = include_bytes!("../icons/32x32.png");
    tauri::image::Image::from_bytes(bytes)
        .expect("tray icon 32x32.png")
        .to_owned()
}

/// What the page is told when the pill is shown.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct OverlayReveal {
    focused: bool,
    open_settings: bool,
}

fn reveal_window(app: &AppHandle, intent: OverlayRevealIntent) {
    if matches!(intent, OverlayRevealIntent::Passive) {
        if !lock(&app.state::<Arc<AppState>>().settings).show_idle_pill {
            log_line!("window", "passive reveal skipped while idle pill is hidden");
            return;
        }
    }
    // On macOS the reveal runs on the main thread, in order with
    // overlay_apply_layout, so it places the newest layout before the show.
    #[cfg(target_os = "macos")]
    {
        let handle = app.clone();
        if let Err(err) = app.run_on_main_thread(move || place_and_show(&handle, intent)) {
            log_line!("window", "reveal failed: {err}");
        }
    }
    #[cfg(not(target_os = "macos"))]
    place_and_show(app, intent);
}

fn place_and_show(app: &AppHandle, intent: OverlayRevealIntent) {
    if let Some(window) = app.get_webview_window("main") {
        #[cfg(target_os = "windows")]
        match app.state::<Arc<AppState>>().pill.place_before_reveal(&window) {
            Ok(true) => {}
            // Only before the page's first layout: the page shows itself
            // then, and is not loaded yet to open the settings menu.
            Ok(false) => {
                log_line!("window", "reveal deferred until layout is committed");
                return;
            }
            Err(err) => {
                log_line!("window", "place_before_reveal failed: {err}");
                return;
            }
        }

        // At the bottom of the screen the cursor is on now. "Show Pill" lets
        // the pill take the keyboard.
        #[cfg(target_os = "macos")]
        if intent.should_focus() {
            mac_overlay_positioner::set_pill_can_take_keyboard(true);
        }
        #[cfg(target_os = "macos")]
        let layout = *lock(&app.state::<Arc<AppState>>().overlay_layout);
        #[cfg(target_os = "macos")]
        if let Some(layout) = layout {
            if let Err(err) = place_on_mac(&window.as_ref().window(), layout) {
                log_line!("window", "placing the pill failed: {err}");
            }
        }

        log_line!("window", "reveal_window");
        let _ = window.show();
        let _ = window.unminimize();
        #[cfg(target_os = "macos")]
        mac_overlay_positioner::keep_pill_above_everything(&window.as_ref().window());
        #[cfg(target_os = "windows")]
        if let Ok(hwnd) = window.hwnd() {
            overlay_positioner::reassert_topmost(hwnd.0 as isize);
        }
        if intent.should_focus() {
            let _ = window.set_focus();
        }
        // One event, so the page opens the settings menu after it handles
        // the reveal, never before.
        let _ = window.emit(
            "overlay-revealed",
            OverlayReveal { focused: intent.should_focus(), open_settings: intent.opens_settings() },
        );
    }
}

fn setup_tray(app: &tauri::App) -> Result<()> {
    let settings_i = MenuItem::with_id(app, "settings", "Settings…", true, None::<&str>)?;
    let show_i = MenuItem::with_id(app, "show", "Show Pill", true, None::<&str>)?;
    let record_i = MenuItem::with_id(app, "record", "Toggle Recording", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let quit_i = MenuItem::with_id(app, "quit", "Quit OpenWhisper", true, None::<&str>)?;

    let menu = Menu::with_items(app, &[&settings_i, &show_i, &record_i, &sep, &quit_i])?;

    // Left or right click opens the menu (macOS menu bar and Windows tray).
    TrayIconBuilder::new()
        .icon(make_tray_icon())
        .tooltip("OpenWhisper – Ctrl+Space to talk")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "settings" => {
                // macOS gives focus back to the previous app as the menu
                // closes, so reveal just after that or the panel closes.
                #[cfg(target_os = "macos")]
                {
                    let handle = app.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_millis(200));
                        reveal_window(&handle, OverlayRevealIntent::Settings);
                    });
                }
                #[cfg(not(target_os = "macos"))]
                reveal_window(app, OverlayRevealIntent::Settings);
            }
            "show" => reveal_window(app, OverlayRevealIntent::Interactive),
            "record" => {
                #[cfg(any(target_os = "windows", target_os = "macos"))]
                text_inserter::track_foreground();
                reveal_window(app, OverlayRevealIntent::Interactive);
                let _ = app.emit("toggle-recording", ());
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .build(app)?;

    Ok(())
}

/// Sends the debug log (core/src/debug_log.rs) to stderr and to `openwhisper.log`
/// in the app log folder. Past 1 MiB the file is renamed with the date and a
/// new one started, keeping one old file. Only the app's own lines are
/// written: libraries such as reqwest and tungstenite log URLs and headers.
/// A log file that cannot be opened leaves the log on stderr only.
fn start_log(app: &AppHandle) {
    let to_stderr = || {
        tauri_plugin_log::Builder::new()
            .clear_targets()
            .target(Target::new(TargetKind::Stderr))
            .level(LevelFilter::Off)
            .level_for(debug_log::LOG_TARGET, LevelFilter::Info)
            .max_file_size(1024 * 1024)
            .rotation_strategy(RotationStrategy::KeepSome(1))
    };
    let to_file = to_stderr().target(Target::new(TargetKind::LogDir {
        file_name: Some("openwhisper".into()),
    }));
    let file_error = match to_file.split(app) {
        Ok((_, max_level, logger)) => {
            let _ = attach_logger(max_level, logger);
            return;
        }
        Err(error) => error,
    };
    if let Ok((_, max_level, logger)) = to_stderr().split(app) {
        let _ = attach_logger(max_level, logger);
    }
    log_line!("log", "could not open the log file: {file_error}");
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(Arc::new(AppState::default()))
        .plugin(
            tauri_plugin_autostart::Builder::new()
                .args(["--autostart"])
                .build(),
        )
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .on_window_event(|window, event| {
            if window.label() != "main" {
                return;
            }

            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    api.prevent_close();
                    reveal_window(&window.app_handle(), OverlayRevealIntent::Passive);
                }
                WindowEvent::Focused(true) => log_line!("window", "focus gained"),
                WindowEvent::Focused(false) => {
                    log_line!("window", "focus lost");
                    if std::env::var_os("OPENWHISPER_UI_TEST").is_none() {
                        let _ = window.emit("overlay-lost-focus", ());
                    }
                }
                _ => {}
            }
        })
        // A reloaded page can no longer finish the recordings it started, so
        // their files are closed, complete, and marked failed off the main thread.
        .on_page_load(|webview, payload| {
            if webview.label() != "main" || payload.event() != PageLoadEvent::Started {
                return;
            }
            let state = webview.state::<Arc<AppState>>().inner().clone();
            let page = state.page_loads.fetch_add(1, Ordering::SeqCst) + 1;
            let Ok(root) = recordings_root(webview.app_handle()) else {
                return;
            };
            tauri::async_runtime::spawn_blocking(move || {
                if let Err(error) = close_left_open(&state.recordings, &root, page) {
                    log_line!("recording", "closing a reloaded page's recordings failed: {error}");
                }
            });
        })
        .setup(|app| {
            // First, so every later line also reaches the log file.
            start_log(app.handle());
            // Before anything can start a recording or a transcription: setup
            // runs on the main thread, so no command is handled until it ends.
            if let Err(error) = recordings_root(app.handle())
                .and_then(|root| recover_interrupted(&root).map_err(|e| e.to_string())) {
                log_line!("recording", "recovery failed: {error}");
            }
            let emit_app = app.handle().clone();
            match Sessions::new(Arc::new(move |event| {
                let _ = emit_app.emit(SESSION_EVENT, event);
            })) {
                Ok(sessions) => {
                    let _ = app.state::<Arc<AppState>>().transcription.set(sessions);
                }
                Err(error) => log_line!("transcriber", "{error}"),
            }
            let loaded = load_settings_and_api_key(app.handle());
            CTRL_SPACE.set_hold_to_talk_enabled(loaded.hold_to_talk);
            native_microphone::set_microphone_ready(loaded.microphone_ready);
            *lock(&app.state::<Arc<AppState>>().settings) = loaded;

            // macOS: the pill is above every window, on every Space and over
            // full-screen apps, as Windows' topmost pill is.
            #[cfg(target_os = "macos")]
            if let Some(window) = app.get_webview_window("main") {
                mac_overlay_positioner::keep_pill_above_everything(&window.as_ref().window());
            }

            if let Err(e) = setup_tray(app) {
                log_line!("tray", "Failed to create tray icon: {e}");
            }

            // The frontend's first layout commit performs the initial reveal.
            // Until then the window has no authoritative logical size or DPI
            // placement and must remain hidden.

            #[cfg(any(target_os = "windows", target_os = "macos"))]
            {
                let (shortcut_sender, shortcuts) = std::sync::mpsc::channel();
                CTRL_SPACE.set_sender(shortcut_sender);
                let (monitor_wake, monitor_woken) = std::sync::mpsc::channel::<()>();
                // A test copy run beside the installed app leaves Ctrl+Space
                // to it, so a dictation is never caught twice.
                if std::env::var_os("OPENWHISPER_WITHOUT_GLOBAL_SHORTCUT").is_some() {
                    log_line!("shortcut", "global shortcut off (test copy)");
                } else {
                    std::thread::spawn(move || text_inserter::install_input_hooks(monitor_wake));
                }

                // Handles each shortcut in the order the keys were pressed,
                // sleeping until the hook thread sends one, so an idle app
                // does no work here.
                let shortcut_handle = app.handle().clone();
                std::thread::spawn(move || {
                    use ctrl_space_shortcut::Shortcut;
                    for shortcut in shortcuts {
                        // Sent with start events, so the page can log how long they took to reach it.
                        let pressed_at_ms = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |since| since.as_millis() as u64);
                        log_line!("shortcut", "{shortcut:?}");
                        match shortcut {
                            Shortcut::HoldStart => {
                                give_keyboard_back(&shortcut_handle);
                                text_inserter::track_foreground();
                                reveal_window(&shortcut_handle, OverlayRevealIntent::Passive);
                                let _ = shortcut_handle.emit("press-to-talk-start", pressed_at_ms);
                            }
                            Shortcut::HoldStop { .. } => {
                                let _ = shortcut_handle.emit("press-to-talk-stop", ());
                            }
                            Shortcut::Toggle => {
                                give_keyboard_back(&shortcut_handle);
                                text_inserter::track_foreground();
                                reveal_window(&shortcut_handle, OverlayRevealIntent::Passive);
                                let _ = shortcut_handle.emit("toggle-recording", pressed_at_ms);
                            }
                        }
                    }
                });

                // The pill follows the cursor to whichever screen it is on.
                #[cfg(target_os = "macos")]
                {
                    let app = app.handle().clone();
                    std::thread::spawn(move || follow_cursor_screen(&app, monitor_woken));
                }
                #[cfg(target_os = "windows")]
                {
                    let app = app.handle().clone();
                    std::thread::spawn(move || {
                        app.state::<Arc<AppState>>().pill.follow_cursor_monitor(&app, monitor_woken)
                    });
                }
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            app_get_settings,
            app_get_openai_api_key,
            app_save_settings,
            worker_start_session,
            worker_stop_session,
            worker_finalize_session_audio,
            recording_begin,
            recording_append_chunk,
            recording_wait_until_saved,
            recording_stop_live,
            recording_import,
            recording_finish,
            recording_list,
            recording_open,
            recordings_open_folder,
            logs_open_folder,
            debug_log,
            get_foreground_app,
            open_api_keys_page,
            capture_paste_target,
            copy_to_clipboard,
            type_to_target,
            insert_final_text,
            overlay_apply_layout,
            overlay_set_can_take_keyboard,
            native_microphone::native_microphone_start,
            native_microphone::native_microphone_stop,
            native_microphone::native_microphone_list
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
