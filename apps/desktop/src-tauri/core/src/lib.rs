//! The desktop app's Rust files that need no Tauri. The app
//! (src-tauri/src/lib.rs) uses them from here, and their tests run on any
//! system without the webview libraries. A new file that needs neither Tauri
//! nor the windows crate goes here, not in the app.

pub mod audio_rules;
// Keeps the UI Automation client the Windows writer reuses.
pub mod automation_client;
// The Ctrl+Space hold and toggle gesture both platforms' key hooks report to.
pub mod ctrl_space_shortcut;
pub mod debug_log;
pub mod flac_upload;
pub mod json_file;
pub mod models;
pub mod openai_api;
pub mod overlay_geometry;
// Converts the macOS app's native microphone audio to the 24 kHz PCM chunks it records.
pub mod pcm_resampler;
// Raises the macOS native microphone's raw sound to a steady speech level.
pub mod microphone_gain;
// The macOS native microphone's thread: sends each recording's sound and closes the microphone.
pub mod microphone_thread;
pub mod paste_target;
pub mod realtime;
pub mod recording_store;
pub mod recordings;
pub mod saved_parts;
pub mod settings;
pub mod sync;
pub mod transcriber;
// Dictation sessions: OpenAI is called from here, with no helper process.
pub mod transcription_sessions;
pub mod wav_file;
