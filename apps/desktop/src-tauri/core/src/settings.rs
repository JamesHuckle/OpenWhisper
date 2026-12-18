//! The app's saved settings: the settings file (which never holds the API
//! key), loading and saving it together with the key in the credential store,
//! and the copy the settings menu sees. Each dictation starts with the
//! settings saved at that moment (src/transcription_sessions.rs).

use crate::json_file;
use crate::log_line;
use crate::models::{
    default_transcription_model, is_supported_transcription_model, migrate_transcription_model,
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// A place that holds one secret: the user's OpenAI API key.
pub trait SecretStore {
    /// Returns the stored key, or `None` when nothing is stored.
    fn read(&self) -> Result<Option<String>, String>;
    /// Returns what is stored as the store keeps it, even when it is not text.
    fn read_bytes(&self) -> Result<Option<Vec<u8>>, String>;
    /// Stores `key`, replacing any earlier key.
    fn write(&self, key: &str) -> Result<(), String>;
    /// Puts back what `read_bytes` returned.
    fn write_bytes(&self, bytes: &[u8]) -> Result<(), String>;
    /// Removes the stored key. Succeeds when nothing is stored.
    fn delete(&self) -> Result<(), String>;
}

/// The key in a file only its owner can read (mode 0600), used on macOS. The
/// login keychain asks for the keychain password again after every rebuild
/// of an app without an Apple Team ID: it lets in only the exact code hash
/// that was allowed (the item's `cdhash:` partition list).
pub struct PrivateFileSecretStore {
    pub path: PathBuf,
}

impl SecretStore for PrivateFileSecretStore {
    fn read(&self) -> Result<Option<String>, String> {
        self.read_bytes()?
            .map(|bytes| String::from_utf8(bytes).map_err(|e| e.to_string()))
            .transpose()
    }

    fn read_bytes(&self) -> Result<Option<Vec<u8>>, String> {
        match fs::read(&self.path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn write(&self, key: &str) -> Result<(), String> {
        self.write_bytes(key.as_bytes())
    }

    fn write_bytes(&self, bytes: &[u8]) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        json_file::write_private_file_atomic(&self.path, bytes).map_err(|e| e.to_string())
    }

    fn delete(&self) -> Result<(), String> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

fn default_transcription_prompt() -> String {
    "I was editing @README.md and checking @package.json in my IDE. Let me also look at @tsconfig.json and the @src directory.".to_string()
}

/// A field missing from the settings file, as in files from older versions,
/// takes its value from `AppSettings::default()`.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase", default)]
pub struct AppSettings {
    /// The key in use. It is kept in the OS credential store (a private file
    /// on macOS, see `PrivateFileSecretStore`), never in the settings file.
    #[serde(skip)]
    pub openai_api_key: String,
    /// A plain-text key in the settings file, from versions before the
    /// credential store. It is moved out on start and stays only while that
    /// move keeps failing.
    #[serde(rename = "openaiApiKey", skip_serializing_if = "String::is_empty")]
    pub plain_openai_api_key: String,
    pub transcription_model: String,
    pub transcription_prompt: String,
    /// The spoken language sent with each recording ("en"), or empty to let
    /// the model detect it. On 10 Dec 2026, 4 fan-noise dictations and one
    /// glossary sentence, 3 tries each with the glossary: 8 of 15 came back
    /// right without it, 12 of 15 with "en".
    pub transcription_language: String,
    pub refine_enabled: bool,
    pub refine_prompt: String,
    pub show_idle_pill: bool,
    pub hold_to_talk: bool,
    pub microphone_ready: MicrophoneReady,
}

/// How long the macOS app keeps the microphone open after a dictation. A
/// closed built-in microphone gives only zeros for its first 210-370 ms
/// (measured 10 Dec 2026); an open one starts the next dictation in about
/// 20 ms. macOS shows its orange microphone dot while it is open.
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum MicrophoneReady {
    /// Closed as each dictation ends.
    Off,
    /// Open from the first dictation until OpenWhisper quits.
    Always,
    /// Open for two minutes after each dictation. An unknown saved value
    /// reads as this (serde's `other` must be the last variant).
    #[default]
    #[serde(other)]
    TwoMinutes,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            openai_api_key: String::new(),
            plain_openai_api_key: String::new(),
            transcription_model: default_transcription_model(),
            transcription_prompt: default_transcription_prompt(),
            transcription_language: String::new(),
            refine_enabled: true,
            refine_prompt: String::new(),
            show_idle_pill: true,
            hold_to_talk: true,
            microphone_ready: MicrophoneReady::default(),
        }
    }
}

/// Saves the settings file at `path`. An error means the file was not
/// replaced, so the previous settings are still the saved ones.
pub fn save_settings_file(path: &Path, settings: &AppSettings) -> Result<()> {
    json_file::write_json_atomic(path, settings)?;
    // The backup is the previous file. Once the plain-text API key has left
    // the settings it must not stay behind in the backup either. The new
    // settings are saved by now, so a failed cleanup does not fail the save:
    // the backup is checked again, and replaced, on the next save.
    if settings.plain_openai_api_key.is_empty() && backup_may_hold_plain_api_key(path) {
        if let Err(e) = json_file::refresh_backup(path) {
            log_line!(
                "settings",
                "saved, but could not remove the old API key from the backup: {e}"
            );
        }
    }
    Ok(())
}

/// The settings one save from the menu changes. A field left out keeps its
/// saved value; an empty API key removes the stored key. No `Debug`, so the
/// key is never printed.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsChange {
    pub openai_api_key: Option<String>,
    pub transcription_model: Option<String>,
    pub transcription_prompt: Option<String>,
    pub transcription_language: Option<String>,
    pub refine_enabled: Option<bool>,
    pub refine_prompt: Option<String>,
    pub show_idle_pill: Option<bool>,
    pub hold_to_talk: Option<bool>,
    pub microphone_ready: Option<MicrophoneReady>,
}

/// Applies `change` to `settings`, stores a new API key in `store` and saves
/// the settings file at `path`, returning the saved settings. On error the
/// settings file and the stored key are as they were (or the error says the
/// previous key could not be put back).
pub fn save_change(
    path: &Path,
    mut settings: AppSettings,
    change: SettingsChange,
    store: &dyn SecretStore,
) -> Result<AppSettings, String> {
    if let Some(model) = change.transcription_model {
        if !is_supported_transcription_model(&model) {
            return Err(format!("Unsupported transcription model: {model}"));
        }
        settings.transcription_model = model;
    }
    if let Some(prompt) = change.transcription_prompt {
        settings.transcription_prompt = prompt;
    }
    if let Some(language) = change.transcription_language {
        if !(language.is_empty()
            || (language.len() == 2 && language.chars().all(|c| c.is_ascii_lowercase())))
        {
            return Err(format!("Unsupported transcription language: {language}"));
        }
        settings.transcription_language = language;
    }
    if let Some(enabled) = change.refine_enabled {
        settings.refine_enabled = enabled;
    }
    if let Some(prompt) = change.refine_prompt {
        settings.refine_prompt = prompt;
    }
    if let Some(show) = change.show_idle_pill {
        settings.show_idle_pill = show;
    }
    if let Some(enabled) = change.hold_to_talk {
        settings.hold_to_talk = enabled;
    }
    if let Some(ready) = change.microphone_ready {
        settings.microphone_ready = ready;
    }
    // Last, after every check above, so a rejected save leaves the stored
    // key untouched.
    let mut previous_key = None;
    if let Some(key) = change.openai_api_key {
        // What the store holds may differ from the key in use (a key that
        // could not be read at start is still stored), so a failed save puts
        // back what the store held, and a store that cannot say is left alone.
        // It is kept as bytes, so a stored key that is not text can be replaced.
        let stored = store
            .read_bytes()
            .map_err(|e| format!("Could not save the API key securely: {e}"))?;
        settings.openai_api_key = replace_stored_key(store, &key)
            .map_err(|e| format!("Could not save the API key securely: {e}"))?;
        previous_key = Some(stored);
        settings.plain_openai_api_key.clear();
    }
    if let Err(err) = save_settings_file(path, &settings) {
        // The settings stay as they were, so the stored key must too.
        if let Some(previous) = previous_key {
            let restored = match previous {
                Some(bytes) => store.write_bytes(&bytes),
                None => store.delete(),
            };
            if let Err(restore) = restored {
                return Err(format!(
                    "{err}; the previous API key could not be put back: {restore}"
                ));
            }
        }
        return Err(err.to_string());
    }
    Ok(settings)
}

/// Stores the trimmed `new_key` and returns it; an empty key deletes the
/// stored one. On error nothing has changed.
fn replace_stored_key(store: &dyn SecretStore, new_key: &str) -> Result<String, String> {
    let new_key = new_key.trim();
    if new_key.is_empty() {
        store.delete()?;
    } else {
        store.write(new_key)?;
    }
    Ok(new_key.to_string())
}

/// Loads the settings file at `path` (the defaults when there is no file or
/// `path` is None) and the API key, moving a plain-text key from the settings
/// file into `store`.
pub fn load_settings_and_key(path: Option<&Path>, store: &dyn SecretStore) -> AppSettings {
    let mut settings = match path.map(json_file::read_json_file::<AppSettings>) {
        Some(Ok(Some(mut settings))) => {
            settings.transcription_model =
                migrate_transcription_model(&settings.transcription_model);
            settings
        }
        Some(Ok(None)) | None => AppSettings::default(),
        Some(Err(e)) => {
            log_line!("settings", "load failed, using defaults: {e}");
            AppSettings::default()
        }
    };
    // A plain key wins over a stored one: it is only there when an earlier
    // move did not finish, or when an older version saved a newer key.
    settings.openai_api_key = settings.plain_openai_api_key.trim().to_string();
    if settings.openai_api_key.is_empty() {
        settings.plain_openai_api_key.clear();
        match store.read() {
            Ok(stored) => {
                settings.openai_api_key = stored.unwrap_or_default().trim().to_string();
            }
            Err(e) => log_line!("settings", "could not read API key: {e}"),
        }
    } else if let Err(e) = store.write(&settings.openai_api_key) {
        log_line!(
            "settings",
            "could not move API key to credential store, keeping it: {e}"
        );
    } else {
        // The key is safe in the credential store, so the plain copy can go.
        // If this write fails, the move is repeated on the next start. A plain
        // key came from the file, so `path` is set.
        settings.plain_openai_api_key.clear();
        match path.map_or(Ok(()), |path| save_settings_file(path, &settings)) {
            Ok(()) => log_line!("settings", "moved API key to credential store"),
            Err(e) => log_line!(
                "settings",
                "API key stored securely, plain copy not yet removed: {e}"
            ),
        }
    }
    settings
}

/// True when the backup holds a plain-text API key, or cannot be read or
/// parsed to tell. A missing backup holds nothing.
fn backup_may_hold_plain_api_key(settings_path: &Path) -> bool {
    match fs::read(json_file::backup_path(settings_path)) {
        Ok(raw) => serde_json::from_slice::<serde_json::Value>(&raw)
            .map_or(true, |backup| backup.get("openaiApiKey").is_some()),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// What the settings menu sees: the saved preferences and a masked preview of
/// the key, never the key itself. Built only by `frontend_settings_from`.
#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct FrontendSettings {
    has_openai_api_key: bool,
    openai_api_key_preview: Option<String>,
    /// A copy with both key fields cleared.
    #[serde(flatten)]
    settings: AppSettings,
}

pub fn frontend_settings_from(settings: &AppSettings) -> FrontendSettings {
    let openai_api_key_preview = masked_api_key_preview(&settings.openai_api_key);
    let mut settings = settings.clone();
    settings.openai_api_key.clear();
    settings.plain_openai_api_key.clear();
    FrontendSettings {
        has_openai_api_key: openai_api_key_preview.is_some(),
        openai_api_key_preview,
        settings,
    }
}

pub fn masked_api_key_preview(api_key: &str) -> Option<String> {
    let trimmed = api_key.trim();
    if trimmed.is_empty() {
        return None;
    }

    let prefix: String = trimmed.chars().take(4).collect();
    let total_chars = trimmed.chars().count();
    if total_chars <= 4 {
        Some(prefix)
    } else {
        Some(format!("{prefix}{}", "*".repeat(8)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_file_store_round_trips_owner_only_and_deletes_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let store = PrivateFileSecretStore {
            path: dir.path().join("keys").join("openai-api-key"),
        };
        assert_eq!(store.read().unwrap(), None);
        store.delete().unwrap();
        store.write("sk-first").unwrap();
        store.write("sk-second").unwrap();
        assert_eq!(store.read().unwrap().as_deref(), Some("sk-second"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&store.path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        store.delete().unwrap();
        assert_eq!(store.read().unwrap(), None);
    }
    use serde_json::json;
    use std::cell::{Cell, RefCell};

    /// A credential store in memory.
    #[derive(Default)]
    struct FakeStore {
        key: RefCell<Option<Vec<u8>>>,
        /// Every key written, in order.
        written: RefCell<Vec<Vec<u8>>>,
        fail_reads: Cell<bool>,
        fail_writes: Cell<bool>,
        fail_deletes: Cell<bool>,
    }

    impl FakeStore {
        fn holding(key: &str) -> Self {
            let store = Self::default();
            *store.key.borrow_mut() = Some(key.into());
            store
        }

        fn stored(&self) -> Option<String> {
            let key = self.key.borrow().clone();
            key.map(|bytes| String::from_utf8(bytes).unwrap())
        }
    }

    impl SecretStore for FakeStore {
        fn read(&self) -> Result<Option<String>, String> {
            self.read_bytes()?
                .map(|bytes| String::from_utf8(bytes).map_err(|e| e.to_string()))
                .transpose()
        }

        fn read_bytes(&self) -> Result<Option<Vec<u8>>, String> {
            if self.fail_reads.get() {
                return Err("store locked".into());
            }
            Ok(self.key.borrow().clone())
        }

        fn write(&self, key: &str) -> Result<(), String> {
            self.write_bytes(key.as_bytes())
        }

        fn write_bytes(&self, bytes: &[u8]) -> Result<(), String> {
            if self.fail_writes.get() {
                return Err("store unavailable".into());
            }
            *self.key.borrow_mut() = Some(bytes.to_vec());
            self.written.borrow_mut().push(bytes.to_vec());
            Ok(())
        }

        fn delete(&self) -> Result<(), String> {
            if self.fail_deletes.get() {
                return Err("store unavailable".into());
            }
            *self.key.borrow_mut() = None;
            Ok(())
        }
    }

    fn with_plain_key(key: &str) -> AppSettings {
        AppSettings {
            plain_openai_api_key: key.into(),
            ..AppSettings::default()
        }
    }

    /// Starts the app with `plain_key` in the settings file.
    fn load_with_plain_key(store: &FakeStore, plain_key: &str) -> AppSettings {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        save_settings_file(&path, &with_plain_key(plain_key)).unwrap();
        load_settings_and_key(Some(&path), store)
    }

    /// Saves `key` from the settings menu and returns the key then in use.
    fn save_api_key(store: &FakeStore, key: &str) -> Result<String, String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let change = SettingsChange {
            openai_api_key: Some(key.into()),
            ..SettingsChange::default()
        };
        save_change(&path, AppSettings::default(), change, store).map(|saved| saved.openai_api_key)
    }

    #[test]
    fn a_save_without_the_plain_key_clears_it_from_the_backup_too() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        save_settings_file(&path, &with_plain_key("sk-legacy")).unwrap();
        save_settings_file(&path, &with_plain_key("sk-legacy")).unwrap();

        save_settings_file(&path, &AppSettings::default()).unwrap();

        assert!(!fs::read_to_string(&path).unwrap().contains("sk-legacy"));
        let backup = fs::read_to_string(json_file::backup_path(&path)).unwrap();
        assert!(!backup.contains("sk-legacy"), "{backup}");
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_backup_cleanup_still_saves_the_settings() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        // A backup holding the plain key that cannot be replaced.
        let backup = json_file::backup_path(&path);
        fs::write(&backup, br#"{"openaiApiKey":"sk-legacy"}"#).unwrap();
        fs::set_permissions(&backup, fs::Permissions::from_mode(0o444)).unwrap();
        if fs::OpenOptions::new().write(true).open(&backup).is_ok() {
            println!("skipped: this user can write read-only files");
            return;
        }
        let changed = AppSettings {
            refine_prompt: "Use British spelling.".into(),
            ..AppSettings::default()
        };

        save_settings_file(&path, &changed).unwrap();

        let saved: AppSettings = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved.refine_prompt, "Use British spelling.");
        // Still marked for cleanup, so the next save tries again.
        assert!(backup_may_hold_plain_api_key(&path));
    }

    #[test]
    fn a_backup_that_cannot_be_read_or_parsed_needs_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let backup = json_file::backup_path(&path);
        assert!(!backup_may_hold_plain_api_key(&path), "no backup is clean");

        fs::write(&backup, br#"{"refinePrompt":""}"#).unwrap();
        assert!(!backup_may_hold_plain_api_key(&path));
        fs::write(&backup, br#"{"openaiApiKey":"sk-legacy"}"#).unwrap();
        assert!(backup_may_hold_plain_api_key(&path));
        fs::write(&backup, b"{\"openaiApiKey\": \"sk-leg").unwrap();
        assert!(backup_may_hold_plain_api_key(&path), "unparsable");
        fs::remove_file(&backup).unwrap();
        fs::create_dir(&backup).unwrap();
        assert!(backup_may_hold_plain_api_key(&path), "unreadable");
    }

    #[test]
    fn an_unparsable_backup_is_replaced_with_the_clean_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(
            json_file::backup_path(&path),
            b"{\"openaiApiKey\": \"sk-legacy",
        )
        .unwrap();

        save_settings_file(&path, &AppSettings::default()).unwrap();

        let backup = fs::read_to_string(json_file::backup_path(&path)).unwrap();
        assert!(!backup.contains("sk-legacy"), "{backup}");
        assert_eq!(backup, fs::read_to_string(&path).unwrap());
    }

    #[test]
    fn a_save_with_no_backup_creates_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");

        save_settings_file(&path, &AppSettings::default()).unwrap();

        assert!(!json_file::backup_path(&path).exists());
    }

    #[test]
    fn a_save_that_keeps_the_plain_key_keeps_the_previous_file_as_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        save_settings_file(&path, &with_plain_key("sk-legacy")).unwrap();
        let changed = AppSettings {
            refine_prompt: "Use British spelling.".into(),
            ..with_plain_key("sk-legacy")
        };

        save_settings_file(&path, &changed).unwrap();

        let backup = fs::read_to_string(json_file::backup_path(&path)).unwrap();
        assert!(backup.contains("sk-legacy"));
        assert!(
            !backup.contains("British"),
            "the backup is the previous file"
        );
    }

    #[test]
    fn a_failed_settings_write_puts_the_previous_key_back() {
        let dir = tempfile::tempdir().unwrap();
        // A file where the settings folder should be, so the save fails.
        fs::write(dir.path().join("blocked"), b"").unwrap();
        let path = dir.path().join("blocked").join("settings.json");
        let store = FakeStore::holding("sk-old");
        let current = AppSettings {
            openai_api_key: "sk-old".into(),
            ..AppSettings::default()
        };
        let change = SettingsChange {
            openai_api_key: Some(" sk-new ".into()),
            refine_prompt: Some("Use British spelling.".into()),
            ..SettingsChange::default()
        };

        assert!(save_change(&path, current, change, &store).is_err());

        assert_eq!(store.stored().as_deref(), Some("sk-old"));
    }

    #[test]
    fn a_failed_settings_write_puts_back_a_key_that_could_not_be_read_at_start() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("blocked"), b"").unwrap();
        let path = dir.path().join("blocked").join("settings.json");
        let store = FakeStore::holding("sk-old");
        store.fail_reads.set(true);
        let current = load_settings_and_key(None, &store);
        assert_eq!(current.openai_api_key, "");
        store.fail_reads.set(false);
        let change = SettingsChange {
            openai_api_key: Some("sk-new".into()),
            ..SettingsChange::default()
        };

        assert!(save_change(&path, current, change, &store).is_err());

        assert_eq!(store.stored().as_deref(), Some("sk-old"));
    }

    #[test]
    fn a_stored_key_that_is_not_text_can_be_replaced_or_deleted() {
        for (new_key, stored) in [("sk-new", Some("sk-new")), ("", None)] {
            let store = FakeStore::default();
            *store.key.borrow_mut() = Some(vec![0xff]);
            assert!(store.read().is_err());

            assert_eq!(save_api_key(&store, new_key).as_deref(), Ok(new_key));

            assert_eq!(store.stored().as_deref(), stored);
        }
    }

    #[test]
    fn a_failed_settings_write_puts_back_a_stored_key_that_is_not_text() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("blocked"), b"").unwrap();
        let path = dir.path().join("blocked").join("settings.json");
        let store = FakeStore::default();
        *store.key.borrow_mut() = Some(vec![0xff]);
        let change = SettingsChange {
            openai_api_key: Some("sk-new".into()),
            ..SettingsChange::default()
        };

        assert!(save_change(&path, AppSettings::default(), change, &store).is_err());

        assert_eq!(*store.written.borrow(), [b"sk-new".to_vec(), vec![0xff]]);
        assert_eq!(*store.key.borrow(), Some(vec![0xff]));
    }

    #[test]
    fn a_store_that_cannot_be_read_keeps_its_key_and_the_file_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let store = FakeStore::holding("sk-old");
        store.fail_reads.set(true);
        let change = SettingsChange {
            openai_api_key: Some("sk-new".into()),
            ..SettingsChange::default()
        };

        assert!(save_change(&path, AppSettings::default(), change, &store).is_err());

        assert_eq!(store.stored().as_deref(), Some("sk-old"));
        assert!(!path.exists());
    }

    #[test]
    fn an_unsupported_model_leaves_the_stored_key_and_the_file_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let store = FakeStore::holding("sk-old");
        let change = SettingsChange {
            openai_api_key: Some("sk-new".into()),
            transcription_model: Some("gpt-5.4".into()),
            ..SettingsChange::default()
        };

        let result = save_change(&path, AppSettings::default(), change, &store);

        assert_eq!(
            result.err().as_deref(),
            Some("Unsupported transcription model: gpt-5.4")
        );
        assert_eq!(store.stored().as_deref(), Some("sk-old"));
        assert!(!path.exists());
    }

    #[test]
    fn a_language_is_a_two_letter_code_or_empty_for_auto() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let store = FakeStore::default();
        let change = |language: &str| SettingsChange {
            transcription_language: Some(language.into()),
            ..SettingsChange::default()
        };
        let saved = save_change(&path, AppSettings::default(), change("en"), &store).unwrap();
        assert_eq!(saved.transcription_language, "en");
        let saved = save_change(&path, saved, change(""), &store).unwrap();
        assert_eq!(saved.transcription_language, "");
        assert!(save_change(&path, saved, change("English"), &store).is_err());
    }

    #[test]
    fn a_saved_change_stores_the_key_and_writes_the_rest_without_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let store = FakeStore::holding("sk-old");
        let change: SettingsChange = serde_json::from_value(json!({
            "openaiApiKey": " sk-new ",
            "holdToTalk": false
        }))
        .unwrap();

        let saved = save_change(&path, with_plain_key("sk-legacy"), change, &store).unwrap();

        assert_eq!(store.stored().as_deref(), Some("sk-new"));
        assert_eq!(saved.openai_api_key, "sk-new");
        assert!(!saved.hold_to_talk);
        assert!(saved.refine_enabled, "fields left out keep their value");
        let file = fs::read_to_string(&path).unwrap();
        assert!(!file.contains("sk-"), "{file}");
    }

    #[test]
    fn a_failed_key_write_leaves_the_plain_key_in_the_settings_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let current = with_plain_key("sk-legacy");
        save_settings_file(&path, &current).unwrap();
        let store = FakeStore::default();
        store.fail_writes.set(true);
        let change = SettingsChange {
            openai_api_key: Some("sk-new".into()),
            ..SettingsChange::default()
        };

        assert!(save_change(&path, current, change, &store).is_err());

        assert!(fs::read_to_string(&path).unwrap().contains("sk-legacy"));
    }

    #[test]
    fn loading_moves_a_plain_key_into_the_store_and_out_of_the_settings_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(
            &path,
            br#"{"openaiApiKey":"sk-legacy","transcriptionModel":"gpt-4o-transcribe","holdToTalk":false}"#,
        )
        .unwrap();
        let store = FakeStore::default();

        let loaded = load_settings_and_key(Some(&path), &store);

        assert_eq!(store.stored().as_deref(), Some("sk-legacy"));
        assert_eq!(loaded.openai_api_key, "sk-legacy");
        assert_eq!(loaded.plain_openai_api_key, "");
        assert_eq!(loaded.transcription_model, "gpt-transcribe");
        assert!(!loaded.hold_to_talk);
        let file = fs::read_to_string(&path).unwrap();
        assert!(!file.contains("sk-legacy"), "{file}");
        let backup = fs::read_to_string(json_file::backup_path(&path)).unwrap();
        assert!(!backup.contains("sk-legacy"), "{backup}");
    }

    #[test]
    fn loading_keeps_the_plain_key_while_the_store_refuses_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, br#"{"openaiApiKey":"sk-legacy"}"#).unwrap();
        let store = FakeStore::default();
        store.fail_writes.set(true);

        let loaded = load_settings_and_key(Some(&path), &store);

        assert_eq!(loaded.openai_api_key, "sk-legacy");
        assert_eq!(loaded.plain_openai_api_key, "sk-legacy");
        assert!(fs::read_to_string(&path).unwrap().contains("sk-legacy"));
    }

    #[test]
    fn loading_with_no_settings_file_uses_the_defaults_and_the_stored_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let store = FakeStore::holding("sk-secure");

        for path in [Some(path.as_path()), None] {
            let loaded = load_settings_and_key(path, &store);
            assert_eq!(loaded.openai_api_key, "sk-secure");
            assert_eq!(loaded.hold_to_talk, AppSettings::default().hold_to_talk);
        }
        assert!(!path.exists(), "loading writes no file");
    }

    #[test]
    fn plain_key_moves_into_the_store_and_drops_the_plain_copy() {
        let store = FakeStore::default();
        let loaded = load_with_plain_key(&store, "  sk-legacy  ");
        assert_eq!(store.stored().as_deref(), Some("sk-legacy"));
        assert_eq!(loaded.openai_api_key, "sk-legacy");
        assert_eq!(loaded.plain_openai_api_key, "");
    }

    #[test]
    fn failed_move_keeps_the_plain_copy_and_still_uses_the_key() {
        let store = FakeStore::default();
        store.fail_writes.set(true);
        let loaded = load_with_plain_key(&store, " sk-legacy ");
        assert_eq!(store.stored(), None);
        assert_eq!(loaded.openai_api_key, "sk-legacy");
        assert_eq!(loaded.plain_openai_api_key, " sk-legacy ");
    }

    #[test]
    fn failed_move_is_retried_on_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        save_settings_file(&path, &with_plain_key("sk-legacy")).unwrap();
        let store = FakeStore::default();
        store.fail_writes.set(true);
        load_settings_and_key(Some(&path), &store);
        assert!(fs::read_to_string(&path).unwrap().contains("sk-legacy"));
        store.fail_writes.set(false);
        let loaded = load_settings_and_key(Some(&path), &store);
        assert_eq!(loaded.openai_api_key, "sk-legacy");
        assert_eq!(loaded.plain_openai_api_key, "");
        assert_eq!(store.stored().as_deref(), Some("sk-legacy"));
        assert!(!fs::read_to_string(&path).unwrap().contains("sk-legacy"));
    }

    #[test]
    fn plain_key_replaces_an_older_stored_key() {
        let store = FakeStore::holding("sk-old");
        let loaded = load_with_plain_key(&store, "sk-new");
        assert_eq!(loaded.openai_api_key, "sk-new");
        assert_eq!(store.stored().as_deref(), Some("sk-new"));
    }

    #[test]
    fn stored_key_is_used_when_the_settings_file_has_none() {
        let store = FakeStore::holding(" sk-secure ");
        let loaded = load_with_plain_key(&store, "");
        assert_eq!(loaded.openai_api_key, "sk-secure");
        assert_eq!(loaded.plain_openai_api_key, "");
    }

    #[test]
    fn no_key_anywhere_loads_empty() {
        let store = FakeStore::default();
        let loaded = load_with_plain_key(&store, "   ");
        assert_eq!(loaded.openai_api_key, "");
        assert_eq!(loaded.plain_openai_api_key, "");
        assert_eq!(store.stored(), None);
    }

    #[test]
    fn unreadable_store_loads_no_key() {
        let store = FakeStore::holding("sk-secure");
        store.fail_reads.set(true);
        let loaded = load_with_plain_key(&store, "   ");
        assert_eq!(loaded.openai_api_key, "");
        assert_eq!(loaded.plain_openai_api_key, "");
        assert_eq!(store.stored().as_deref(), Some("sk-secure"));
    }

    #[test]
    fn replacing_the_key_writes_the_trimmed_key() {
        let store = FakeStore::holding("sk-old");
        assert_eq!(save_api_key(&store, "  sk-new ").as_deref(), Ok("sk-new"));
        assert_eq!(store.stored().as_deref(), Some("sk-new"));
    }

    #[test]
    fn failed_replace_leaves_the_old_key() {
        let store = FakeStore::holding("sk-old");
        store.fail_writes.set(true);
        assert_eq!(
            save_api_key(&store, "sk-new"),
            Err("Could not save the API key securely: store unavailable".to_string())
        );
        assert_eq!(store.stored().as_deref(), Some("sk-old"));
    }

    #[test]
    fn empty_key_deletes_the_stored_key() {
        let store = FakeStore::holding("sk-old");
        assert_eq!(save_api_key(&store, "   ").as_deref(), Ok(""));
        assert_eq!(store.stored(), None);
    }

    #[test]
    fn deleting_when_nothing_is_stored_succeeds() {
        let store = FakeStore::default();
        assert_eq!(save_api_key(&store, "").as_deref(), Ok(""));
        assert_eq!(store.stored(), None);
    }

    #[test]
    fn failed_delete_leaves_the_old_key() {
        let store = FakeStore::holding("sk-old");
        store.fail_deletes.set(true);
        assert!(save_api_key(&store, "").is_err());
        assert_eq!(store.stored().as_deref(), Some("sk-old"));
    }

    #[test]
    fn settings_file_never_contains_the_api_key() {
        let settings = AppSettings {
            openai_api_key: "sk-secret".into(),
            ..AppSettings::default()
        };
        let json = serde_json::to_string(&settings).unwrap();
        assert!(!json.contains("sk-secret"));
        assert!(!json.contains("openaiApiKey"));
    }

    #[test]
    fn plain_key_from_older_versions_is_read_and_kept_until_moved() {
        let settings: AppSettings =
            serde_json::from_str(r#"{"openaiApiKey":"sk-legacy","holdToTalk":false}"#).unwrap();
        assert_eq!(settings.plain_openai_api_key, "sk-legacy");
        assert_eq!(settings.openai_api_key, "");
        assert!(!settings.hold_to_talk);
        let json = serde_json::to_string(&settings).unwrap();
        assert!(json.contains(r#""openaiApiKey":"sk-legacy""#));
    }

    #[test]
    fn an_empty_settings_file_gives_the_new_install_defaults() {
        let settings: AppSettings = serde_json::from_value(json!({})).unwrap();
        let defaults = AppSettings::default();

        assert_eq!(settings.openai_api_key, defaults.openai_api_key);
        assert_eq!(settings.plain_openai_api_key, defaults.plain_openai_api_key);
        assert_eq!(settings.transcription_model, defaults.transcription_model);
        assert_eq!(settings.transcription_prompt, defaults.transcription_prompt);
        assert_eq!(settings.refine_enabled, defaults.refine_enabled);
        assert_eq!(settings.refine_prompt, defaults.refine_prompt);
        assert_eq!(settings.show_idle_pill, defaults.show_idle_pill);
        assert_eq!(settings.hold_to_talk, defaults.hold_to_talk);
    }

    #[test]
    fn older_partial_settings_keep_saved_choices_and_fill_the_rest() {
        let settings: AppSettings = serde_json::from_value(json!({
            "refineEnabled": false,
            "showIdlePill": false,
            "holdToTalk": false,
            "refinePrompt": "Use British spelling."
        }))
        .unwrap();
        let defaults = AppSettings::default();

        assert!(!settings.refine_enabled);
        assert!(!settings.show_idle_pill);
        assert!(!settings.hold_to_talk);
        assert_eq!(settings.refine_prompt, "Use British spelling.");
        assert_eq!(settings.transcription_model, defaults.transcription_model);
        assert_eq!(settings.transcription_prompt, defaults.transcription_prompt);
        assert_eq!(settings.plain_openai_api_key, "");

        let one_flag: AppSettings =
            serde_json::from_value(json!({ "showIdlePill": false })).unwrap();
        assert!(!one_flag.show_idle_pill);
        assert!(one_flag.refine_enabled);
        assert!(one_flag.hold_to_talk);
    }

    #[test]
    fn the_microphone_stays_ready_two_minutes_unless_saved_otherwise() {
        assert_eq!(
            AppSettings::default().microphone_ready,
            MicrophoneReady::TwoMinutes
        );
        let off: AppSettings = serde_json::from_value(json!({ "microphoneReady": "off" })).unwrap();
        assert_eq!(off.microphone_ready, MicrophoneReady::Off);
        // A value from a later version does not lose the other settings.
        let unknown: AppSettings =
            serde_json::from_value(json!({ "microphoneReady": "tenMinutes", "holdToTalk": false }))
                .unwrap();
        assert_eq!(unknown.microphone_ready, MicrophoneReady::TwoMinutes);
        assert!(!unknown.hold_to_talk);
    }

    #[test]
    fn the_settings_menu_gets_the_preferences_and_a_key_preview_but_no_key() {
        let settings = AppSettings {
            openai_api_key: "sk-active-secret".into(),
            plain_openai_api_key: "sk-legacy-secret".into(),
            transcription_model: "gpt-4o-transcribe".into(),
            transcription_prompt: "Names: Zoon.".into(),
            transcription_language: "en".into(),
            refine_enabled: false,
            refine_prompt: "Use British spelling.".into(),
            show_idle_pill: false,
            hold_to_talk: false,
            microphone_ready: MicrophoneReady::Always,
        };

        let menu = serde_json::to_value(frontend_settings_from(&settings)).unwrap();

        assert_eq!(
            menu,
            json!({
                "hasOpenaiApiKey": true,
                "openaiApiKeyPreview": "sk-a********",
                "transcriptionModel": "gpt-4o-transcribe",
                "transcriptionPrompt": "Names: Zoon.",
                "transcriptionLanguage": "en",
                "refineEnabled": false,
                "refinePrompt": "Use British spelling.",
                "showIdlePill": false,
                "holdToTalk": false,
                "microphoneReady": "always"
            })
        );
        assert!(!menu.to_string().contains("secret"), "{menu}");
        let debug = format!("{:?}", frontend_settings_from(&settings));
        assert!(!debug.contains("secret"), "{debug}");
    }

    #[test]
    fn the_settings_menu_without_a_key_has_no_preview() {
        let menu = serde_json::to_value(frontend_settings_from(&AppSettings::default())).unwrap();

        assert_eq!(menu["hasOpenaiApiKey"], json!(false));
        assert_eq!(menu["openaiApiKeyPreview"], json!(null));
    }

    #[test]
    fn the_key_preview_shows_at_most_the_first_four_characters() {
        assert_eq!(masked_api_key_preview(""), None);
        assert_eq!(masked_api_key_preview("   "), None);
        assert_eq!(masked_api_key_preview(" abc "), Some("abc".into()));
        assert_eq!(masked_api_key_preview("abcd"), Some("abcd".into()));
        assert_eq!(
            masked_api_key_preview(" abcde "),
            Some("abcd********".into())
        );
    }

    #[test]
    fn settings_without_idle_pill_preference_keep_showing_it() {
        let settings: AppSettings = serde_json::from_value(json!({})).unwrap();

        assert!(settings.show_idle_pill);
        assert_eq!(
            serde_json::to_value(frontend_settings_from(&settings)).unwrap()["showIdlePill"],
            json!(true)
        );
    }

    #[test]
    fn settings_without_shortcut_preference_keep_hold_to_talk() {
        let settings: AppSettings = serde_json::from_value(json!({})).unwrap();

        assert!(settings.hold_to_talk);
        assert_eq!(
            serde_json::to_value(frontend_settings_from(&settings)).unwrap()["holdToTalk"],
            json!(true)
        );
    }
}
