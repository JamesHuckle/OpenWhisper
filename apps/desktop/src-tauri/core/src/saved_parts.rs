//! The finished parts of a long transcription, saved beside its recording.
//!
//! A long recording is sent in parts. Each part's text is saved as soon as it
//! arrives, so a retry after a failure uploads (and pays for) only the parts
//! that did not finish. The file is tagged with a key made from the audio's
//! size and modified time, the model, the spoken language (empty when it is
//! detected), the prompt and the chunking version: when any of them changes,
//! the saved parts are ignored and the transcription starts fresh.
//!
//! The desktop names the file (`parts.json` in the recording's folder) and
//! deletes it when the transcription completes or the recording is pruned.

use crate::json_file::write_file_atomic;
use crate::log_line;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Raise this when the way a recording is split into parts, or the prompt
/// each part is sent with, changes: older saved parts then no longer match.
/// 2: silent parts are skipped, and a part's prompt quotes the last part that
/// had text.
/// 3: the desktop's FLAC upload parts set the boundaries, and a part that
/// only repeats its prompt is saved with no text.
/// 4: the key is a hash of the inputs as a JSON array.
/// 5: FLAC no longer sets the boundaries: every WAV is cut at the upload
/// size, whether a part is sent as FLAC or as WAV.
pub const CHUNKING_VERSION: u32 = 5;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedPart {
    /// The part's byte range in the recording's audio data.
    pub start: u64,
    pub end: u64,
    /// Empty for a silent part, which is never sent. The next part's prompt
    /// is rebuilt from it, so no prompt is saved (files from older versions
    /// that have one are still read).
    pub text: String,
}

#[derive(Serialize, Deserialize)]
struct PartsFile {
    key: String,
    parts: Vec<SavedPart>,
}

/// The key saved parts must carry to be used for this audio and these settings.
pub fn parts_key(
    audio_path: &Path,
    model: &str,
    language: &str,
    prompt: &str,
) -> io::Result<String> {
    let metadata = fs::metadata(audio_path)?;
    let modified_ns = metadata
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map(|age| age.as_nanos())
        .unwrap_or(0);
    Ok(parts_key_for(
        metadata.len(),
        modified_ns,
        model,
        language,
        prompt,
    ))
}

/// The key for audio of `audio_bytes` last changed at `modified_ns`
/// (nanoseconds since 1970): a SHA-256 hash of every input, in hex.
fn parts_key_for(
    audio_bytes: u64,
    modified_ns: u128,
    model: &str,
    language: &str,
    prompt: &str,
) -> String {
    let material = serde_json::to_vec(&(
        audio_bytes,
        modified_ns.to_string(),
        model,
        language,
        prompt,
        CHUNKING_VERSION,
    ))
    .expect("numbers and strings always serialize");
    Sha256::digest(material)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The parts saved for one key. Without a path nothing is read or saved.
pub struct SavedParts {
    path: Option<PathBuf>,
    file: PartsFile,
}

impl SavedParts {
    pub fn new(path: Option<PathBuf>, key: String) -> Self {
        let file = path
            .as_deref()
            .and_then(|path| load(path, &key))
            .unwrap_or(PartsFile {
                key,
                parts: Vec::new(),
            });
        Self { path, file }
    }

    /// The saved part `index`, when it covers exactly these bytes.
    pub fn get(&self, index: usize, start: u64, end: u64) -> Option<&SavedPart> {
        self.file
            .parts
            .get(index)
            .filter(|part| part.start == start && part.end == end)
    }

    /// Keeps a finished part and saves every part so far, atomically.
    ///
    /// A part that cannot be saved is only logged: the transcription goes
    /// on, and a retry sends that part again.
    pub fn add(&mut self, index: usize, part: SavedPart) {
        self.file.parts.truncate(index);
        self.file.parts.push(part);
        let Some(path) = &self.path else {
            return;
        };
        let bytes = serde_json::to_vec(&self.file).expect("numbers and strings always serialize");
        if let Err(error) = write_file_atomic(path, &bytes) {
            log_line!("parts", "save_failed error={:?}", error.kind());
        }
    }
}

/// The file saved at `path`, when it can be read and carries `key`.
fn load(path: &Path, key: &str) -> Option<PartsFile> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(error) => {
            log_line!("parts", "unreadable error={:?}", error.kind());
            return None;
        }
    };
    match serde_json::from_str::<PartsFile>(&text) {
        Ok(saved) if saved.key == key => {
            if !saved.parts.is_empty() {
                log_line!("parts", "resuming saved_parts={}", saved.parts.len());
            }
            Some(saved)
        }
        Ok(_) => None,
        // A damaged file is the same as none: start fresh.
        Err(_) => {
            log_line!("parts", "unreadable error=json");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_audio_and_settings_always_get_the_same_key() {
        let prompt = "Glossary: Zoon \u{2014} caf\u{e9} \u{1f600}\n\"q\"\t\\";
        let key = parts_key_for(
            1234,
            1_700_000_000_123_456_789,
            "gpt-transcribe",
            "en",
            prompt,
        );
        assert_eq!(
            key,
            parts_key_for(
                1234,
                1_700_000_000_123_456_789,
                "gpt-transcribe",
                "en",
                prompt
            )
        );
        assert_eq!(key.len(), 64);
        assert!(key.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }

    #[test]
    fn another_size_time_model_language_or_prompt_gets_its_own_key() {
        let key = parts_key_for(10, 20, "gpt-transcribe", "", "Zoon");
        assert_ne!(
            key,
            parts_key_for(10, 20, "gpt-transcribe-next", "", "Zoon")
        );
        assert_ne!(key, parts_key_for(10, 20, "gpt-transcribe", "en", "Zoon"));
        assert_ne!(
            key,
            parts_key_for(10, 20, "gpt-transcribe", "", "Zoon Robotics")
        );
        assert_ne!(key, parts_key_for(10, 21, "gpt-transcribe", "", "Zoon"));
        assert_ne!(key, parts_key_for(11, 20, "gpt-transcribe", "", "Zoon"));
    }

    #[test]
    fn parts_saved_for_one_key_are_read_back_only_with_that_key() {
        let path =
            std::env::temp_dir().join(format!("openwhisper-parts-{}.json", uuid::Uuid::new_v4()));
        let part = SavedPart {
            start: 0,
            end: 10,
            text: "One.".into(),
        };
        let mut saved = SavedParts::new(Some(path.clone()), "key-1".into());
        saved.add(0, part.clone());
        let written = fs::read_to_string(&path).unwrap();

        let again = SavedParts::new(Some(path.clone()), "key-1".into());
        let other = SavedParts::new(Some(path.clone()), "key-2".into());
        fs::write(&path, "{not json").unwrap();
        let damaged = SavedParts::new(Some(path.clone()), "key-1".into());
        let _ = fs::remove_file(&path);

        assert_eq!(
            written,
            r#"{"key":"key-1","parts":[{"start":0,"end":10,"text":"One."}]}"#
        );
        assert_eq!(again.get(0, 0, 10), Some(&part));
        assert_eq!(again.get(0, 0, 11), None);
        assert_eq!(other.get(0, 0, 10), None);
        assert_eq!(damaged.get(0, 0, 10), None);
    }

    #[test]
    fn saving_after_a_retry_keeps_earlier_parts_only_when_the_key_matches() {
        let path =
            std::env::temp_dir().join(format!("openwhisper-parts-{}.json", uuid::Uuid::new_v4()));
        let part = |start: u64, text: &str| SavedPart {
            start,
            end: start + 10,
            text: text.into(),
        };
        let mut first = SavedParts::new(Some(path.clone()), "key-1".into());
        first.add(0, part(0, "One."));
        first.add(1, part(10, "Two."));
        SavedParts::new(Some(path.clone()), "key-1".into()).add(1, part(10, "Again."));
        let resumed = fs::read_to_string(&path).unwrap();
        SavedParts::new(Some(path.clone()), "key-2".into()).add(0, part(0, "New."));
        let replaced = fs::read_to_string(&path).unwrap();
        let _ = fs::remove_file(&path);

        assert_eq!(
            resumed,
            r#"{"key":"key-1","parts":[{"start":0,"end":10,"text":"One."},{"start":10,"end":20,"text":"Again."}]}"#
        );
        assert_eq!(
            replaced,
            r#"{"key":"key-2","parts":[{"start":0,"end":10,"text":"New."}]}"#
        );
    }

    #[test]
    fn saving_parts_leaves_no_backup_or_temp_file() {
        let folder =
            std::env::temp_dir().join(format!("openwhisper-parts-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&folder).unwrap();
        let mut saved = SavedParts::new(Some(folder.join("parts.json")), "k".into());
        for (index, text) in ["One.", "Two."].into_iter().enumerate() {
            let start = index as u64 * 10;
            let end = start + 10;
            let text = text.into();
            saved.add(index, SavedPart { start, end, text });
        }
        let files: Vec<_> = fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        let again = SavedParts::new(Some(folder.join("parts.json")), "k".into());
        let _ = fs::remove_dir_all(&folder);

        assert_eq!(files, ["parts.json"]);
        assert_eq!(
            again.get(1, 10, 20).map(|part| part.text.as_str()),
            Some("Two.")
        );
    }

    #[test]
    fn a_part_saved_after_its_recording_folder_is_pruned_never_brings_it_back() {
        let folder =
            std::env::temp_dir().join(format!("openwhisper-parts-{}", uuid::Uuid::new_v4()));
        let mut saved = SavedParts::new(Some(folder.join("parts.json")), "k".into());
        let part = SavedPart {
            start: 0,
            end: 10,
            text: "One.".into(),
        };
        saved.add(0, part);

        assert!(!folder.exists());
    }

    #[test]
    fn a_file_with_spaced_json_a_silent_part_and_an_older_saved_prompt_is_read() {
        let path =
            std::env::temp_dir().join(format!("openwhisper-parts-{}.json", uuid::Uuid::new_v4()));
        fs::write(
            &path,
            r#"{"key": "k", "parts": [{"start": 0, "end": 4, "text": ""},
                {"start": 4, "end": 8, "prompt": "Zoon", "text": "Two."}]}"#,
        )
        .unwrap();
        let saved = SavedParts::new(Some(path.clone()), "k".into());
        let _ = fs::remove_file(&path);

        assert_eq!(saved.get(0, 0, 4).map(|part| part.text.as_str()), Some(""));
        assert_eq!(
            saved.get(1, 4, 8).map(|part| part.text.as_str()),
            Some("Two.")
        );
    }
}
