//! Saves and reads the app's small JSON files (settings, recording details)
//! so a crash or power cut while saving never loses them.
//!
//! A save writes the new text to `<name>.tmp` next to the file, flushes it to
//! the disk, then renames it over the file, so the file is always either the
//! old version or the new one, never half written. (`std::fs::rename`
//! replaces an existing file on Windows too.) The old version is kept as
//! `<name>.bak`. A read that finds the file damaged or missing uses the
//! backup instead. A `.tmp` left by a crash is never read and is overwritten
//! by the next save. Files that need no backup (a transcription's saved
//! parts) are saved the same way with [`write_file_atomic`].

use crate::sync::lock;
use anyhow::{anyhow, Result};
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Every save of a file uses the same `.tmp` path, so saves run one at a time.
static SAVING: Mutex<()> = Mutex::new(());

pub fn backup_path(path: &Path) -> PathBuf {
    with_suffix(path, ".bak")
}

fn temp_path(path: &Path) -> PathBuf {
    with_suffix(path, ".tmp")
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Saves `value` as pretty JSON at `path`, creating its folder, and keeps
/// the previous file as the backup. A previous file that does not read back
/// as `T` never replaces a good backup.
pub fn write_json_atomic<T: Serialize + DeserializeOwned>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let payload = serde_json::to_string_pretty(value)?;
    write_then_replace(path, payload.as_bytes(), false, || {
        if let Ok(previous) = fs::read(path) {
            if serde_json::from_slice::<T>(&previous).is_ok() {
                fs::copy(path, backup_path(path))?;
            }
        }
        Ok(())
    })?;
    Ok(())
}

/// Saves `bytes` at `path` the same crash-safe way, with no backup. The
/// folder must exist already.
pub fn write_file_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_then_replace(path, bytes, false, || Ok(()))
}

/// Saves `bytes` at `path` like [`write_file_atomic`], readable and writable
/// only by its owner (mode 0600 on macOS and Linux) from the moment it is
/// created, for a secret.
pub fn write_private_file_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_then_replace(path, bytes, true, || Ok(()))
}

/// Writes `bytes` to the `.tmp` file (owner-only when `owner_only`) and
/// flushes it to the disk, runs `before_replace` (which must not save through
/// this file), then renames the `.tmp` over `path`.
fn write_then_replace(
    path: &Path,
    bytes: &[u8],
    owner_only: bool,
    before_replace: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let _saving = lock(&SAVING);
    let temp = temp_path(path);
    {
        // A `.tmp` left by a crash may have other permissions; start afresh.
        let _ = fs::remove_file(&temp);
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if owner_only {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = owner_only;
        let mut file = options.open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    before_replace()?;
    fs::rename(&temp, path)
}

/// Makes the backup a copy of the file as it is now, for when the previous
/// version holds something that must not stay on disk.
pub fn refresh_backup(path: &Path) -> Result<()> {
    let _saving = lock(&SAVING);
    fs::copy(path, backup_path(path))?;
    Ok(())
}

/// Reads a JSON file saved with [`write_json_atomic`], falling back to its
/// backup (and saying so in the log) when the file is damaged or missing.
/// Returns None when neither the file nor its backup exists.
pub fn read_json_file<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let problem = match fs::read(path) {
        Ok(raw) => match serde_json::from_slice(&raw) {
            Ok(value) => return Ok(Some(value)),
            Err(e) => format!("{} is damaged: {e}", path.display()),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            format!("{} is missing", path.display())
        }
        Err(e) => format!("could not read {}: {e}", path.display()),
    };
    let backup = backup_path(path);
    match fs::read(&backup) {
        Ok(raw) => match serde_json::from_slice(&raw) {
            Ok(value) => {
                crate::log_line!("storage", "{problem}; using its backup");
                Ok(Some(value))
            }
            Err(e) => Err(anyhow!("{problem}, and its backup is damaged too: {e}")),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !path.exists() => Ok(None),
        Err(_) => Err(anyhow!("{problem}, and it has no backup")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Details {
        name: String,
        bytes: u64,
    }

    fn details(name: &str, bytes: u64) -> Details {
        Details {
            name: name.to_string(),
            bytes,
        }
    }

    fn read(path: &Path) -> Option<Details> {
        read_json_file(path).unwrap()
    }

    #[test]
    fn a_save_replaces_the_file_and_keeps_the_old_one_as_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("metadata.json");
        assert_eq!(read(&path), None);

        write_json_atomic(&path, &details("first", 1)).unwrap();
        write_json_atomic(&path, &details("second", 2)).unwrap();

        assert_eq!(read(&path), Some(details("second", 2)));
        let backup: Details =
            serde_json::from_slice(&fs::read(backup_path(&path)).unwrap()).unwrap();
        assert_eq!(backup, details("first", 1));
        assert!(!temp_path(&path).exists(), "the temp file is renamed away");
        // The format stays the readable JSON the app always wrote.
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            serde_json::to_string_pretty(&details("second", 2)).unwrap()
        );
    }

    #[test]
    fn a_save_with_no_backup_keeps_only_the_new_bytes_and_needs_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("parts.json");
        write_file_atomic(&path, b"first").unwrap();
        write_file_atomic(&path, b"second").unwrap();

        assert_eq!(fs::read(&path).unwrap(), b"second");
        assert!(!backup_path(&path).exists());
        assert!(!temp_path(&path).exists(), "the temp file is renamed away");
        let in_missing_folder = dir.path().join("pruned").join("parts.json");
        assert!(write_file_atomic(&in_missing_folder, b"late").is_err());
        assert!(!in_missing_folder.parent().unwrap().exists());
    }

    #[test]
    fn a_temp_file_left_by_a_crash_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metadata.json");
        write_json_atomic(&path, &details("saved", 5)).unwrap();
        fs::write(temp_path(&path), b"{\"name\": \"half wri").unwrap();

        assert_eq!(read(&path), Some(details("saved", 5)));
        write_json_atomic(&path, &details("next", 6)).unwrap();
        assert_eq!(read(&path), Some(details("next", 6)));
    }

    #[test]
    fn a_damaged_file_is_recovered_from_its_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metadata.json");
        write_json_atomic(&path, &details("old", 1)).unwrap();
        write_json_atomic(&path, &details("new", 2)).unwrap();
        fs::write(&path, b"{\"name\": \"ne").unwrap();

        assert_eq!(read(&path), Some(details("old", 1)));

        fs::remove_file(&path).unwrap();
        assert_eq!(
            read(&path),
            Some(details("old", 1)),
            "a missing file uses its backup too"
        );
    }

    #[test]
    fn a_damaged_file_never_overwrites_a_good_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        write_json_atomic(&path, &details("old", 1)).unwrap();
        write_json_atomic(&path, &details("good", 2)).unwrap();
        fs::write(&path, b"").unwrap();

        write_json_atomic(&path, &details("newest", 3)).unwrap();

        let backup: Details =
            serde_json::from_slice(&fs::read(backup_path(&path)).unwrap()).unwrap();
        assert_eq!(backup, details("old", 1));
        assert_eq!(read(&path), Some(details("newest", 3)));
    }

    #[test]
    fn valid_json_of_the_wrong_shape_never_overwrites_a_good_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metadata.json");
        write_json_atomic(&path, &details("old", 1)).unwrap();
        write_json_atomic(&path, &details("good", 2)).unwrap();
        fs::write(&path, b"null").unwrap();

        write_json_atomic(&path, &details("newest", 3)).unwrap();

        let backup: Details =
            serde_json::from_slice(&fs::read(backup_path(&path)).unwrap()).unwrap();
        assert_eq!(backup, details("old", 1));
    }

    #[test]
    fn saves_of_one_file_at_the_same_time_all_succeed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::thread::scope(|scope| {
            for thread in 0..8 {
                let path = &path;
                scope.spawn(move || {
                    for round in 0..50 {
                        write_json_atomic(path, &details(&"x".repeat(round * 100), thread))
                            .unwrap();
                    }
                });
            }
        });
        assert_eq!(read(&path).unwrap().name.len(), 4900);
    }

    #[test]
    fn a_file_with_no_good_copy_is_an_error_not_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, b"not json").unwrap();
        assert!(read_json_file::<Details>(&path).is_err());

        fs::write(backup_path(&path), b"also not json").unwrap();
        assert!(read_json_file::<Details>(&path).is_err());
    }

    #[test]
    fn refreshing_the_backup_drops_the_previous_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        write_json_atomic(&path, &details("secret", 1)).unwrap();
        write_json_atomic(&path, &details("clean", 2)).unwrap();

        refresh_backup(&path).unwrap();

        let backup = fs::read_to_string(backup_path(&path)).unwrap();
        assert!(!backup.contains("secret"));
        assert!(backup.contains("clean"));
    }
}
