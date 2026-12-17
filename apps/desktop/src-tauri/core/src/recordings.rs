//! The saved recordings: each is a folder holding its audio and a
//! `metadata.json` with its details. Only the newest
//! [`RECORDING_RETENTION_COUNT`] are kept.
//!
//! While a long recording is transcribed in parts, the transcriber saves each
//! finished part in the folder's [`PARTS_FILE_NAME`], so a retry sends only
//! the parts that did not finish. The file goes when the transcription
//! completes or the recording is pruned.

use crate::json_file;
use crate::recording_store::{self, PcmWavWriter};
use crate::sync::lock;
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub const RECORDING_RETENTION_COUNT: usize = 10;
/// How many of the newest recordings the desktop menu shows.
pub const MENU_RECORDING_COUNT: usize = 4;
pub const PARTS_FILE_NAME: &str = "parts.json";
/// The error of a recording the app stopped during, set by [`recover_interrupted`]
/// and [`close_left_open`].
pub const RECORDING_INTERRUPTED_MESSAGE: &str =
    "Recording stopped when OpenWhisper closed or its window reloaded. \
     Its audio is saved; press Transcribe.";
/// The error of such a recording whose audio file could not be read.
pub const RECORDING_AUDIO_LOST_MESSAGE: &str =
    "Recording stopped when OpenWhisper closed, and its audio could not be read.";
/// The error of a transcription the app stopped during (Android's wording).
pub const TRANSCRIPTION_INTERRUPTED_MESSAGE: &str =
    "Transcription stopped when OpenWhisper closed. \
     Press Transcribe to finish it; parts that finished are not sent again.";

/// A microphone recording in progress. Its WAV file and its Live session each
/// get every chunk through their own queue, so neither waits for the other.
pub struct ActiveRecording {
    metadata: RecordingMetadata,
    /// Dropping it ends `writing` once the queued audio is written.
    to_file: mpsc::Sender<FileWork>,
    writing: JoinHandle<PcmWavWriter>,
    /// None for Standard, and once the audio must no longer be streamed.
    to_live: Option<UnboundedSender<Vec<u8>>>,
    /// The other end of `to_live`, until the Live session takes it.
    live_audio: Option<LiveAudio>,
    /// The same token as the Live audio's.
    live_stopped: CancellationToken,
    /// The window's page load that started it (see [`close_left_open`]).
    page: u64,
}

/// The audio a Live session streams: what was captured before it opened waits
/// here, and it ends when the recording closes.
pub struct LiveAudio {
    pub chunks: UnboundedReceiver<Vec<u8>>,
    /// Cancelled once none of it may be streamed, not even what is queued.
    pub stopped: CancellationToken,
}

enum FileWork {
    Append(Vec<u8>),
    /// Answers with the first failed write, if any, once the audio queued
    /// before it is written.
    Report(mpsc::SyncSender<Result<(), String>>),
}

fn write_queued_audio(mut writer: PcmWavWriter, queue: mpsc::Receiver<FileWork>) -> PcmWavWriter {
    let mut saved = Ok(());
    for work in queue {
        match work {
            FileWork::Append(chunk) => {
                let written = writer.append(&chunk, Instant::now());
                saved = saved.and(written.map(drop).map_err(|e| e.to_string()));
            }
            FileWork::Report(reply) => drop(reply.send(saved.clone())),
        }
    }
    writer
}

/// Queues audio for an open recording's WAV file and its Live session.
pub fn append_audio(
    recordings: &std::sync::Mutex<HashMap<String, ActiveRecording>>,
    id: &str,
    chunk: Vec<u8>,
) -> Result<(), String> {
    let recordings = lock(recordings);
    let active = recordings
        .get(id)
        .ok_or("This recording is no longer being saved")?;
    if let Some(live) = &active.to_live {
        // Refused once the Live session has ended or could not open.
        let _ = live.send(chunk.clone());
    }
    active
        .to_file
        .send(FileWork::Append(chunk))
        .map_err(|e| e.to_string())
}

/// Waits until an open recording's audio so far is in its WAV file. Fails if
/// any of it could not be written.
pub fn wait_until_saved(
    recordings: &std::sync::Mutex<HashMap<String, ActiveRecording>>,
    id: &str,
) -> Result<(), String> {
    let (reply, saved) = mpsc::sync_channel(1);
    match lock(recordings).get(id) {
        Some(active) => active
            .to_file
            .send(FileWork::Report(reply))
            .map_err(|e| e.to_string())?,
        None => return Ok(()),
    }
    saved.recv().map_err(|e| e.to_string())?
}

/// Hands a recording's audio to its Live session; None for a Standard one.
pub fn take_live_audio(
    recordings: &std::sync::Mutex<HashMap<String, ActiveRecording>>,
    id: &str,
) -> Option<LiveAudio> {
    lock(recordings).get_mut(id)?.live_audio.take()
}

/// Streams no more of a recording's audio, not even what is queued. A Live
/// session still opening then streams none of it.
pub fn stop_live_audio(recordings: &std::sync::Mutex<HashMap<String, ActiveRecording>>, id: &str) {
    if let Some(active) = lock(recordings).get_mut(id) {
        active.to_live = None;
        active.live_stopped.cancel();
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct RecordingMetadata {
    pub id: String,
    pub created_at_ms: u128,
    pub name: String,
    pub source: String,
    pub mime_type: String,
    pub file_name: String,
    pub status: String,
    pub bytes: u64,
    pub transcript: String,
    pub error: String,
}

pub fn recording_metadata_path(root: &std::path::Path, id: &str) -> PathBuf {
    root.join(id).join("metadata.json")
}

/// Where the transcriber saves the finished parts of this recording's transcription.
pub fn recording_parts_path(root: &std::path::Path, id: &str) -> PathBuf {
    root.join(id).join(PARTS_FILE_NAME)
}

pub fn read_recording_metadata(root: &std::path::Path, id: &str) -> Result<RecordingMetadata> {
    let path = recording_metadata_path(root, id);
    #[cfg(test)]
    lock(&tests::DETAILS_READS).push(path.clone());
    json_file::read_json_file(&path)?.ok_or_else(|| anyhow!("{} is missing", path.display()))
}

pub fn write_recording_metadata(
    root: &std::path::Path,
    metadata: &RecordingMetadata,
) -> Result<()> {
    json_file::write_json_atomic(&recording_metadata_path(root, &metadata.id), metadata)
}

/// The ids of the recording folders, in no order, without reading their details.
fn recording_folder_ids(root: &std::path::Path) -> Result<Vec<String>> {
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut ids = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            ids.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    Ok(ids)
}

/// Lists the saved recordings, newest first. A recording still being written
/// shows the size of its audio file so far.
pub fn list_recording_metadata(root: &std::path::Path) -> Result<Vec<RecordingMetadata>> {
    let mut recordings = Vec::new();
    for id in recording_folder_ids(root)? {
        let Ok(mut metadata) = read_recording_metadata(root, &id) else {
            continue;
        };
        if metadata.status == "recording" {
            // Its details are saved only when it starts and closes, so the
            // size so far is the audio file's.
            let audio_path = root.join(&metadata.id).join(&metadata.file_name);
            if let Ok(audio) = fs::metadata(audio_path) {
                metadata.bytes = audio.len();
            }
        }
        recordings.push(metadata);
    }
    recordings.sort_by(|left, right| right.created_at_ms.cmp(&left.created_at_ms));
    Ok(recordings)
}

/// The newest [`MENU_RECORDING_COUNT`] recordings, newest first: all the menu
/// shows, so the older ones' transcripts are not sent to the page.
pub fn list_menu_recordings(root: &std::path::Path) -> Result<Vec<RecordingMetadata>> {
    let mut recordings = list_recording_metadata(root)?;
    recordings.truncate(MENU_RECORDING_COUNT);
    Ok(recordings)
}

/// Saves a recording's status, transcript and error, and returns its details.
/// A recording still being written is closed first, and its final size is
/// saved with them in one save. A cancel never replaces a saved transcript or
/// failure: its session can save one just as the user cancels it.
fn save_status(
    recordings: &std::sync::Mutex<HashMap<String, ActiveRecording>>,
    root: &std::path::Path,
    id: &str,
    status: String,
    transcript: String,
    error: String,
) -> Result<RecordingMetadata> {
    let mut metadata = match close_recording_file(recordings, id)? {
        Some(metadata) => metadata,
        None => read_recording_metadata(root, id)?,
    };
    if status == "cancelled" && matches!(metadata.status.as_str(), "complete" | "failed") {
        return Ok(metadata);
    }
    metadata.status = status;
    metadata.transcript = transcript;
    metadata.error = error;
    write_recording_metadata(root, &metadata)?;
    Ok(metadata)
}

/// Marks a recording "transcribing", with no transcript or error, before its
/// audio is read. A recording still being written is closed. Should the app
/// stop part way, [`recover_interrupted`] then knows it was the transcription
/// that stopped.
pub fn begin_transcription(
    recordings: &std::sync::Mutex<HashMap<String, ActiveRecording>>,
    root: &std::path::Path,
    id: &str,
) -> Result<RecordingMetadata> {
    save_status(
        recordings,
        root,
        id,
        "transcribing".into(),
        String::new(),
        String::new(),
    )
}

/// Saves a recording's outcome, closing one still being written, then prunes
/// old recordings. A completed transcription no longer needs its saved parts,
/// so transcribing it again starts fresh.
pub fn finish_recording(
    recordings: &std::sync::Mutex<HashMap<String, ActiveRecording>>,
    root: &std::path::Path,
    id: &str,
    status: String,
    transcript: String,
    error: String,
) -> Result<()> {
    let complete = status == "complete";
    save_status(recordings, root, id, status, transcript, error)?;
    if complete {
        match fs::remove_file(recording_parts_path(root, id)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
    }
    prune_recordings(root, RECORDING_RETENTION_COUNT)
}

/// Marks the recordings an earlier run left "recording" or "transcribing"
/// (it crashed, quit or updated part way) as failed, so the user can press
/// Transcribe to finish them. A recording's WAV header is brought up to date
/// first, and the finished parts of a transcription are kept. Run once at
/// start-up, before the window can start a recording or a transcription.
pub fn recover_interrupted(root: &std::path::Path) -> Result<()> {
    // A recording whose metadata cannot be written does not stop the others.
    let mut first_error = None;
    for mut metadata in list_recording_metadata(root)? {
        match metadata.status.as_str() {
            "recording" => {
                let audio_path = root.join(&metadata.id).join(&metadata.file_name);
                // An unreadable file is still marked failed, without the
                // advice to transcribe it.
                metadata.error = match recording_store::repair_wav_header(
                    &audio_path,
                    recording_store::MICROPHONE_SAMPLE_RATE,
                ) {
                    Ok(bytes) => {
                        metadata.bytes = bytes;
                        RECORDING_INTERRUPTED_MESSAGE.to_string()
                    }
                    Err(_) => RECORDING_AUDIO_LOST_MESSAGE.to_string(),
                };
            }
            "transcribing" => metadata.error = TRANSCRIPTION_INTERRUPTED_MESSAGE.to_string(),
            _ => continue,
        }
        metadata.status = "failed".to_string();
        if let Err(error) = write_recording_metadata(root, &metadata) {
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

/// Deletes every recording past the newest `keep`, except one still being
/// recorded or transcribed: it goes at a later prune, once it has finished.
/// Each has its own folder, so with at most `keep` folders there is nothing to
/// delete and no details are read.
pub fn prune_recordings(root: &std::path::Path, keep: usize) -> Result<()> {
    if recording_folder_ids(root)?.len() <= keep {
        return Ok(());
    }
    let in_use = |recording: &RecordingMetadata| {
        recording.status == "recording" || recording.status == "transcribing"
    };
    for recording in list_recording_metadata(root)?.into_iter().skip(keep) {
        if in_use(&recording) {
            continue;
        }
        let path = root.join(recording.id);
        if path.starts_with(root) {
            fs::remove_dir_all(path)?;
        }
    }
    Ok(())
}

pub fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0)
}

/// Writes the last audio and final header of a recording still being written
/// and closes its file, returning its details with the final size, not yet saved.
/// Returns None for a recording that is not open.
fn close_recording_file(
    recordings: &std::sync::Mutex<HashMap<String, ActiveRecording>>,
    recording_id: &str,
) -> Result<Option<RecordingMetadata>> {
    let Some(active) = lock(recordings).remove(recording_id) else {
        return Ok(None);
    };
    drop(active.to_file);
    let writer = active
        .writing
        .join()
        .map_err(|_| anyhow!("The recording's writer stopped"))?;
    let mut metadata = active.metadata;
    metadata.bytes = writer.finish()?;
    Ok(Some(metadata))
}

/// The details of a recording made now, with no transcript or error yet.
fn new_metadata(
    id: &str,
    name: String,
    source: String,
    mime_type: &str,
    file_name: &str,
    status: &str,
    bytes: u64,
) -> RecordingMetadata {
    RecordingMetadata {
        id: id.to_string(),
        created_at_ms: now_ms(),
        name,
        source,
        mime_type: mime_type.to_string(),
        file_name: file_name.to_string(),
        status: status.to_string(),
        bytes,
        transcript: String::new(),
        error: String::new(),
    }
}

/// Closes the recordings that pages before the window's page load `page`
/// started and saves their final size, marked failed as [`recover_interrupted`]
/// does, so a reload's left-open files are complete and can be transcribed or
/// pruned. The newer page's recordings stay open.
pub fn close_left_open(
    recordings: &std::sync::Mutex<HashMap<String, ActiveRecording>>,
    root: &std::path::Path,
    page: u64,
) -> Result<()> {
    let left_open: Vec<String> = lock(recordings)
        .iter()
        .filter(|(_, active)| active.page < page)
        .map(|(id, _)| id.clone())
        .collect();
    for recording_id in left_open {
        if let Some(mut metadata) = close_recording_file(recordings, &recording_id)? {
            metadata.status = "failed".to_string();
            metadata.error = RECORDING_INTERRUPTED_MESSAGE.to_string();
            write_recording_metadata(root, &metadata)?;
        }
    }
    Ok(())
}

/// Starts a microphone recording: an empty WAV file, kept open in
/// `recordings`, whose saved details say "recording". Each stays open until
/// it is finished, or until the page that started it is reloaded: `page_loads`
/// counts the window's page loads, and one that started meanwhile closes it at
/// once. Finishing or importing a recording prunes old ones, not starting it.
/// `live` keeps its audio for a Live session too. Returns the new recording's id.
pub fn begin_recording(
    recordings: &std::sync::Mutex<HashMap<String, ActiveRecording>>,
    root: &std::path::Path,
    name: String,
    live: bool,
    page_loads: &AtomicU64,
) -> Result<String, String> {
    let page = page_loads.load(Ordering::SeqCst);
    let id = Uuid::new_v4().to_string();
    let dir = root.join(&id);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let writer = PcmWavWriter::create(
        &dir.join("audio.wav"),
        recording_store::MICROPHONE_SAMPLE_RATE,
        Instant::now(),
    )
    .map_err(|e| e.to_string())?;
    let bytes = writer.file_bytes();
    let metadata = new_metadata(
        &id,
        name,
        "microphone".into(),
        "audio/wav",
        "audio.wav",
        "recording",
        bytes,
    );
    write_recording_metadata(root, &metadata).map_err(|e| e.to_string())?;
    let (to_file, queue) = mpsc::channel();
    let writing = std::thread::spawn(move || write_queued_audio(writer, queue));
    let (to_live, chunks) = live.then(unbounded_channel).unzip();
    let live_stopped = CancellationToken::new();
    let live_audio = chunks.map(|chunks| LiveAudio {
        chunks,
        stopped: live_stopped.clone(),
    });
    let active = ActiveRecording {
        metadata,
        to_file,
        writing,
        to_live,
        live_audio,
        live_stopped,
        page,
    };
    lock(recordings).insert(id.clone(), active);
    // The page reloaded while this opened, perhaps after its page load closed
    // the files left open.
    let now = page_loads.load(Ordering::SeqCst);
    if now != page {
        close_left_open(recordings, root, now).map_err(|e| e.to_string())?;
    }
    Ok(id)
}

/// Copies an audio file from disk into a new saved recording and returns
/// its id.
pub fn import_recording(
    root: &std::path::Path,
    source: &std::path::Path,
) -> Result<String, String> {
    let name = source
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "Imported audio".to_string());
    let size = fs::metadata(source)
        .map_err(|e| format!("Could not read the selected audio file: {e}"))?
        .len();
    if size == 0 {
        return Err("The selected audio file is empty".to_string());
    }
    let mime_type = recording_store::mime_type_for_file_name(&name);
    let file_name = format!(
        "audio.{}",
        recording_store::extension_for_mime_type(mime_type)
    );
    let id = Uuid::new_v4().to_string();
    let dir = root.join(&id);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let bytes = match fs::copy(source, dir.join(&file_name)) {
        Ok(bytes) => bytes,
        Err(error) => {
            let _ = fs::remove_dir_all(&dir);
            return Err(format!("Could not copy the selected audio file: {error}"));
        }
    };
    let metadata = new_metadata(
        &id,
        name,
        "import".into(),
        mime_type,
        &file_name,
        "saved",
        bytes,
    );
    write_recording_metadata(root, &metadata).map_err(|e| e.to_string())?;
    prune_recordings(root, RECORDING_RETENTION_COUNT).map_err(|e| e.to_string())?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The path of every `metadata.json` the tests had read.
    pub static DETAILS_READS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

    #[test]
    fn recording_store_keeps_ten_readable_wavs() {
        let root = std::env::temp_dir().join(format!("openwhisper-store-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        for index in 0..12_u128 {
            let id = format!("recording-{index}");
            let directory = root.join(&id);
            fs::create_dir_all(&directory).unwrap();
            fs::write(
                directory.join("audio.wav"),
                recording_store::wav_header(0, 1, 2, 24_000),
            )
            .unwrap();
            write_recording_metadata(
                &root,
                &RecordingMetadata {
                    id: id.clone(),
                    created_at_ms: index,
                    name: format!("Recording {index}"),
                    source: "microphone".to_string(),
                    mime_type: "audio/wav".to_string(),
                    file_name: "audio.wav".to_string(),
                    status: "saved".to_string(),
                    bytes: 44,
                    transcript: String::new(),
                    error: String::new(),
                },
            )
            .unwrap();
        }

        prune_recordings(&root, RECORDING_RETENTION_COUNT).unwrap();
        let retained = list_recording_metadata(&root).unwrap();
        assert_eq!(retained.len(), RECORDING_RETENTION_COUNT);
        assert_eq!(retained.first().unwrap().id, "recording-11");
        assert_eq!(retained.last().unwrap().id, "recording-2");
        for recording in retained {
            let path = root.join(recording.id).join(recording.file_name);
            assert_eq!(&fs::read(path).unwrap()[0..4], b"RIFF");
        }
        fs::remove_dir_all(root).unwrap();
    }

    /// Saves the details of a recording made at `created_at_ms`.
    fn save_details(root: &std::path::Path, id: &str, created_at_ms: u128) {
        let (name, source, status) = (id.to_string(), "microphone".into(), "saved");
        let metadata = new_metadata(id, name, source, "audio/wav", "audio.wav", status, 44);
        write_recording_metadata(
            root,
            &RecordingMetadata {
                created_at_ms,
                ..metadata
            },
        )
        .unwrap();
    }

    #[test]
    fn pruning_reads_no_details_until_there_are_more_folders_than_it_keeps() {
        let root = std::env::temp_dir().join(format!("openwhisper-prune-test-{}", Uuid::new_v4()));
        let details_reads = || {
            lock(&DETAILS_READS)
                .iter()
                .filter(|path| path.starts_with(&root))
                .count()
        };
        for index in 1..=RECORDING_RETENTION_COUNT {
            save_details(&root, &format!("recording-{index}"), index as u128);
        }

        prune_recordings(&root, RECORDING_RETENTION_COUNT).unwrap();

        assert_eq!(details_reads(), 0);
        assert_eq!(
            fs::read_dir(&root).unwrap().count(),
            RECORDING_RETENTION_COUNT
        );

        save_details(&root, "newest", 11);
        prune_recordings(&root, RECORDING_RETENTION_COUNT).unwrap();

        assert_eq!(details_reads(), RECORDING_RETENTION_COUNT + 1);
        assert!(!root.join("recording-1").exists());
        assert_eq!(
            fs::read_dir(&root).unwrap().count(),
            RECORDING_RETENTION_COUNT
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pruning_keeps_an_old_recording_still_being_recorded_or_transcribed() {
        let root = std::env::temp_dir().join(format!("openwhisper-prune-test-{}", Uuid::new_v4()));
        let statuses = [
            ("recording", "recording"),
            ("transcribing", "transcribing"),
            ("done", "complete"),
        ];
        for (id, status) in statuses {
            save_details(&root, id, 0);
            let metadata = read_recording_metadata(&root, id).unwrap();
            write_recording_metadata(
                &root,
                &RecordingMetadata {
                    status: status.into(),
                    ..metadata
                },
            )
            .unwrap();
        }
        for index in 1..=RECORDING_RETENTION_COUNT {
            save_details(&root, &format!("recording-{index}"), index as u128);
        }

        prune_recordings(&root, RECORDING_RETENTION_COUNT).unwrap();

        assert!(root.join("recording").exists());
        assert!(root.join("transcribing").exists());
        assert!(!root.join("done").exists());
        assert_eq!(
            fs::read_dir(&root).unwrap().count(),
            RECORDING_RETENTION_COUNT + 2
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pruning_counts_only_readable_recordings_and_reads_damaged_details_from_their_backup() {
        let root = std::env::temp_dir().join(format!("openwhisper-prune-test-{}", Uuid::new_v4()));
        for index in 1..=RECORDING_RETENTION_COUNT {
            save_details(&root, &format!("recording-{index}"), index as u128);
        }
        fs::create_dir_all(root.join("unreadable")).unwrap();

        prune_recordings(&root, RECORDING_RETENTION_COUNT).unwrap();

        assert_eq!(
            fs::read_dir(&root).unwrap().count(),
            RECORDING_RETENTION_COUNT + 1
        );

        save_details(&root, "oldest", 0);
        save_details(&root, "oldest", 0);
        fs::write(recording_metadata_path(&root, "oldest"), b"{\"id\": \"old").unwrap();

        prune_recordings(&root, RECORDING_RETENTION_COUNT).unwrap();

        assert!(!root.join("oldest").exists());
        assert!(root.join("unreadable").exists());
        assert_eq!(
            list_recording_metadata(&root).unwrap().len(),
            RECORDING_RETENTION_COUNT
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_menu_gets_only_the_newest_recordings_with_their_full_transcripts() {
        let root = std::env::temp_dir().join(format!("openwhisper-store-test-{}", Uuid::new_v4()));
        // Saved out of order, so the listing must sort them.
        for index in [3_u128, 0, 5, 1, 4, 2] {
            write_recording_metadata(
                &root,
                &RecordingMetadata {
                    id: format!("recording-{index}"),
                    created_at_ms: index,
                    name: format!("Recording {index}"),
                    source: "microphone".to_string(),
                    mime_type: "audio/wav".to_string(),
                    file_name: "audio.wav".to_string(),
                    status: "complete".to_string(),
                    bytes: 44,
                    transcript: format!("The whole transcript of recording {index}, every word."),
                    error: String::new(),
                },
            )
            .unwrap();
        }

        let menu = list_menu_recordings(&root).unwrap();
        let ids: Vec<&str> = menu.iter().map(|recording| recording.id.as_str()).collect();
        assert_eq!(
            ids,
            ["recording-5", "recording-4", "recording-3", "recording-2"]
        );
        for recording in &menu {
            assert_eq!(
                recording.transcript,
                format!(
                    "The whole transcript of {}, every word.",
                    recording.id.replace('-', " ")
                )
            );
        }
        // Retention and recovery still see every recording.
        assert_eq!(list_recording_metadata(&root).unwrap().len(), 6);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_recording_with_damaged_details_is_listed_from_its_backup() {
        let root = std::env::temp_dir().join(format!("openwhisper-store-test-{}", Uuid::new_v4()));
        let mut metadata = RecordingMetadata {
            id: "recording".to_string(),
            created_at_ms: 1,
            name: "Recording".to_string(),
            source: "microphone".to_string(),
            mime_type: "audio/wav".to_string(),
            file_name: "audio.wav".to_string(),
            status: "recording".to_string(),
            bytes: 44,
            transcript: String::new(),
            error: String::new(),
        };
        write_recording_metadata(&root, &metadata).unwrap();
        metadata.status = "saved".to_string();
        write_recording_metadata(&root, &metadata).unwrap();
        // The app stopped part way through writing the details.
        fs::write(
            recording_metadata_path(&root, "recording"),
            b"{\"id\": \"rec",
        )
        .unwrap();

        let listed = list_recording_metadata(&root).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "recording");
        assert_eq!(listed[0].status, "recording");
        fs::remove_dir_all(root).unwrap();
    }

    /// Writes four bytes of audio to a recording still open.
    fn append_four_bytes(
        recordings: &std::sync::Mutex<HashMap<String, ActiveRecording>>,
        id: &str,
    ) {
        append_audio(recordings, id, vec![1, 2, 3, 4]).unwrap();
    }

    /// Starts a recording as the app does and writes four bytes of audio,
    /// leaving its file open. Returns the open recordings and its id.
    fn start_open_recording(
        root: &std::path::Path,
    ) -> (std::sync::Mutex<HashMap<String, ActiveRecording>>, String) {
        let recordings = std::sync::Mutex::new(HashMap::new());
        let id = begin_recording(
            &recordings,
            root,
            "Active".into(),
            false,
            &AtomicU64::new(0),
        )
        .unwrap();
        append_four_bytes(&recordings, &id);
        (recordings, id)
    }

    #[test]
    fn beginning_a_recording_saves_an_empty_wav_and_a_reload_closes_the_ones_left_open() {
        let root = std::env::temp_dir().join(format!("openwhisper-begin-test-{}", Uuid::new_v4()));
        let recordings = std::sync::Mutex::new(HashMap::new());
        let page_loads = AtomicU64::new(0);
        let begin = |name: &str| {
            begin_recording(&recordings, &root, name.into(), false, &page_loads).unwrap()
        };

        let first = begin("First");

        let wav = fs::read(root.join(&first).join("audio.wav")).unwrap();
        assert_eq!(wav, recording_store::wav_header(0, 1, 2, 24_000));
        let details = read_recording_metadata(&root, &first).unwrap();
        assert_eq!(details.id, first);
        assert!(details.created_at_ms > 0);
        assert_eq!(
            (details.name.as_str(), details.source.as_str()),
            ("First", "microphone")
        );
        assert_eq!(details.mime_type, "audio/wav");
        assert_eq!(details.file_name, "audio.wav");
        assert_eq!((details.status.as_str(), details.bytes), ("recording", 44));
        assert_eq!(
            (details.transcript.as_str(), details.error.as_str()),
            ("", "")
        );
        append_four_bytes(&recordings, &first);
        // A second start on the same page leaves the first open.
        let second = begin("Second");
        append_four_bytes(&recordings, &first);
        assert_eq!(lock(&recordings).len(), 2);

        // The window reloaded without finishing them, and the new page started another.
        page_loads.store(1, Ordering::SeqCst);
        let third = begin("Third");
        close_left_open(&recordings, &root, 1).unwrap();

        let wav = fs::read(root.join(&first).join("audio.wav")).unwrap();
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 8);
        let closed = read_recording_metadata(&root, &first).unwrap();
        assert_eq!((closed.status.as_str(), closed.bytes), ("failed", 52));
        assert_eq!(closed.error, RECORDING_INTERRUPTED_MESSAGE);
        assert_eq!(read_recording_metadata(&root, &second).unwrap().bytes, 44);
        let open: Vec<String> = lock(&recordings).keys().cloned().collect();
        assert_eq!(open, [third.clone()]);
        // The closed ones can be pruned; the new page's open one cannot.
        prune_recordings(&root, 0).unwrap();
        assert_eq!(recording_folder_ids(&root).unwrap(), [third]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_recording_still_opening_when_its_page_reloads_is_closed_once_open() {
        let root = std::env::temp_dir().join(format!("openwhisper-begin-test-{}", Uuid::new_v4()));
        let recordings = std::sync::Mutex::new(HashMap::new());
        let page_loads = AtomicU64::new(0);
        std::thread::scope(|scope| {
            // Held so the start cannot add its file before the reload.
            let held = lock(&recordings);
            let start = scope.spawn(|| {
                begin_recording(&recordings, &root, "Old page".into(), false, &page_loads)
            });
            while recording_folder_ids(&root).map_or(true, |ids| ids.is_empty()) {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            page_loads.store(1, Ordering::SeqCst);
            drop(held);
            let id = start.join().unwrap().unwrap();
            assert!(lock(&recordings).is_empty());
            assert_eq!(read_recording_metadata(&root, &id).unwrap().bytes, 44);
        });
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_stalled_disk_never_holds_up_live_audio_and_every_chunk_is_still_written() {
        let root = std::env::temp_dir().join(format!("openwhisper-stall-test-{}", Uuid::new_v4()));
        let recordings = std::sync::Mutex::new(HashMap::new());
        let id =
            begin_recording(&recordings, &root, "Live".into(), true, &AtomicU64::new(0)).unwrap();
        let mut live_audio = take_live_audio(&recordings, &id).unwrap();
        // The writer waits until this report is read, as it does for a stalled disk.
        let (reply, report) = mpsc::sync_channel(0);
        lock(&recordings)[&id]
            .to_file
            .send(FileWork::Report(reply))
            .unwrap();

        append_audio(&recordings, &id, vec![1, 2]).unwrap();
        append_audio(&recordings, &id, vec![3, 4]).unwrap();

        assert_eq!(live_audio.chunks.try_recv().unwrap(), [1, 2]);
        assert_eq!(live_audio.chunks.try_recv().unwrap(), [3, 4]);
        assert_eq!(
            fs::read(root.join(&id).join("audio.wav")).unwrap().len(),
            44
        );
        report.recv().unwrap().unwrap();
        wait_until_saved(&recordings, &id).unwrap();
        assert_eq!(
            fs::read(root.join(&id).join("audio.wav")).unwrap()[44..],
            [1, 2, 3, 4]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn audio_that_could_not_be_written_is_reported_before_the_recording_is_transcribed() {
        let root = std::env::temp_dir().join(format!("openwhisper-full-test-{}", Uuid::new_v4()));
        let (recordings, id) = start_open_recording(&root);
        wait_until_saved(&recordings, &id).unwrap();
        let unwritable = PcmWavWriter::unwritable(&root.join(&id).join("audio.wav"));
        let (to_file, queue) = mpsc::channel();
        lock(&recordings).get_mut(&id).unwrap().to_file = to_file;
        let writing = std::thread::spawn(move || write_queued_audio(unwritable, queue));

        append_audio(&recordings, &id, vec![5, 6]).unwrap();

        assert!(wait_until_saved(&recordings, &id).is_err());
        assert!(
            wait_until_saved(&recordings, &id).is_err(),
            "the failure is kept"
        );
        assert!(wait_until_saved(&recordings, "closed").is_ok());
        drop(recordings);
        writing.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn beginning_a_transcription_writes_an_open_recordings_final_length() {
        let root = std::env::temp_dir().join(format!("openwhisper-wav-test-{}", Uuid::new_v4()));
        let (recordings, id) = start_open_recording(&root);
        let id = id.as_str();

        let begun = begin_transcription(&recordings, &root, id).unwrap();

        assert_eq!((begun.status.as_str(), begun.bytes), ("transcribing", 48));
        let wav = fs::read(root.join(id).join("audio.wav")).unwrap();
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 4);
        assert_eq!(&wav[44..], &[1, 2, 3, 4]);
        assert_eq!(read_recording_metadata(&root, id).unwrap().bytes, 48);
        assert!(recordings.lock().unwrap().is_empty());
        // A retry, once it is closed, is harmless.
        begin_transcription(&recordings, &root, id).unwrap();
        assert_eq!(read_recording_metadata(&root, id).unwrap().bytes, 48);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_transcription_the_app_stopped_during_is_recovered_as_one() {
        let root = std::env::temp_dir().join(format!("openwhisper-begin-test-{}", Uuid::new_v4()));
        let (recordings, dictated) = start_open_recording(&root);
        let (closed, retried) = start_open_recording(&root);
        let (status, error) = ("failed".into(), "Network".into());
        finish_recording(&closed, &root, &retried, status, "Old text.".into(), error).unwrap();

        for (id, recordings) in [(&dictated, &recordings), (&retried, &closed)] {
            begin_transcription(recordings, &root, id).unwrap();

            let begun = read_recording_metadata(&root, id).unwrap();
            assert_eq!(begun.status, "transcribing");
            assert_eq!((begun.transcript.as_str(), begun.error.as_str()), ("", ""));
        }
        recover_interrupted(&root).unwrap();

        for id in [&dictated, &retried] {
            let recovered = read_recording_metadata(&root, id).unwrap();
            assert_eq!(recovered.status, "failed");
            assert_eq!(recovered.error, TRANSCRIPTION_INTERRUPTED_MESSAGE);
            assert_eq!(recovered.bytes, 48);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn finishing_saves_the_final_length_and_outcome_of_an_open_or_closed_recording() {
        let root = std::env::temp_dir().join(format!("openwhisper-finish-test-{}", Uuid::new_v4()));
        let (open, open_id) = start_open_recording(&root);
        let (closed, closed_id) = start_open_recording(&root);
        // Transcribing a saved recording closes it before it finishes.
        begin_transcription(&closed, &root, &closed_id).unwrap();

        for (label, id, recordings) in [("open", &open_id, &open), ("closed", &closed_id, &closed)]
        {
            finish_recording(
                recordings,
                &root,
                id,
                "complete".into(),
                "Hello.".into(),
                "".into(),
            )
            .unwrap();

            let wav = fs::read(root.join(id).join("audio.wav")).unwrap();
            assert_eq!(
                u32::from_le_bytes(wav[40..44].try_into().unwrap()),
                4,
                "{label}"
            );
            // A cancel just after keeps the transcript.
            finish_recording(
                recordings,
                &root,
                id,
                "cancelled".into(),
                "".into(),
                "x".into(),
            )
            .unwrap();
            let finished = read_recording_metadata(&root, id).unwrap();
            assert_eq!(finished.bytes, 48, "{label}");
            assert_eq!(finished.status, "complete", "{label}");
            assert_eq!(finished.transcript, "Hello.", "{label}");
            assert!(recordings.lock().unwrap().is_empty(), "{label}");
        }
        // The open recording's details were saved once: the backup is still
        // the details saved when it started.
        let backup: RecordingMetadata = serde_json::from_slice(
            &fs::read(json_file::backup_path(&recording_metadata_path(
                &root, &open_id,
            )))
            .unwrap(),
        )
        .unwrap();
        assert_eq!((backup.status.as_str(), backup.bytes), ("recording", 44));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_open_recording_is_listed_with_the_size_of_its_file_so_far() {
        let root = std::env::temp_dir().join(format!("openwhisper-wav-test-{}", Uuid::new_v4()));
        let id = "active";
        fs::create_dir_all(root.join(id)).unwrap();
        let started = Instant::now();
        let mut writer =
            PcmWavWriter::create(&root.join(id).join("audio.wav"), 24_000, started).unwrap();
        write_recording_metadata(
            &root,
            &RecordingMetadata {
                id: id.to_string(),
                created_at_ms: 1,
                name: "Active".to_string(),
                source: "microphone".to_string(),
                mime_type: "audio/wav".to_string(),
                file_name: "audio.wav".to_string(),
                status: "recording".to_string(),
                bytes: writer.file_bytes(),
                transcript: String::new(),
                error: String::new(),
            },
        )
        .unwrap();
        let details = fs::read(recording_metadata_path(&root, id)).unwrap();

        // Well past the header's once-a-second update.
        writer.append(&[0; 100], started).unwrap();
        writer
            .append(&[0; 50], started + std::time::Duration::from_secs(2))
            .unwrap();

        let listed = list_recording_metadata(&root).unwrap();
        assert_eq!(listed[0].bytes, 194);
        // Appending audio left the saved details alone.
        assert_eq!(
            fs::read(recording_metadata_path(&root, id)).unwrap(),
            details
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn saved_parts_are_kept_for_a_retry_and_removed_once_complete() {
        let root = std::env::temp_dir().join(format!("openwhisper-parts-test-{}", Uuid::new_v4()));
        let metadata = RecordingMetadata {
            id: "long".to_string(),
            created_at_ms: 1,
            name: "Long".to_string(),
            source: "microphone".to_string(),
            mime_type: "audio/wav".to_string(),
            file_name: "audio.wav".to_string(),
            status: "transcribing".to_string(),
            bytes: 44,
            transcript: String::new(),
            error: String::new(),
        };
        write_recording_metadata(&root, &metadata).unwrap();
        let parts = recording_parts_path(&root, "long");
        assert_eq!(parts, root.join("long").join("parts.json"));
        fs::write(&parts, b"{\"key\":\"k\",\"parts\":[]}").unwrap();

        let finish = |status: &str, transcript: &str, error: &str| {
            let none_open = std::sync::Mutex::new(HashMap::new());
            let (status, transcript, error) = (status.into(), transcript.into(), error.into());
            finish_recording(&none_open, &root, "long", status, transcript, error).unwrap();
        };
        for status in ["failed", "cancelled", "transcribing"] {
            finish(status, "", "Network");
            assert!(
                parts.exists(),
                "{status} keeps the finished parts for a retry"
            );
        }
        finish("failed", "", "Network");
        finish("cancelled", "", "Cancelled by user");
        let failed = read_recording_metadata(&root, "long").unwrap();
        assert_eq!(failed.error, "Network", "a cancel keeps a saved failure");
        finish("complete", "Hello.", "");
        assert!(!parts.exists());
        let finished = read_recording_metadata(&root, "long").unwrap();
        assert_eq!(finished.status, "complete");
        assert_eq!(finished.transcript, "Hello.");
        // Completing again without a parts file is fine.
        finish("complete", "Hello.", "");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recordings_an_earlier_run_left_open_are_repaired_and_marked_failed() {
        let root =
            std::env::temp_dir().join(format!("openwhisper-recover-test-{}", Uuid::new_v4()));
        let save = |id: &str, status: &str, bytes: u64| {
            fs::create_dir_all(root.join(id)).unwrap();
            let metadata = RecordingMetadata {
                id: id.to_string(),
                created_at_ms: 1,
                name: id.to_string(),
                source: "microphone".to_string(),
                mime_type: "audio/wav".to_string(),
                file_name: "audio.wav".to_string(),
                status: status.to_string(),
                bytes,
                transcript: if status == "complete" {
                    "Hello.".to_string()
                } else {
                    String::new()
                },
                error: String::new(),
            };
            write_recording_metadata(&root, &metadata).unwrap();
        };
        // The app stopped while recording: the header still says no audio.
        save("crashed", "recording", 44);
        let mut wav = recording_store::wav_header(0, 1, 2, 24_000).to_vec();
        wav.extend_from_slice(&[1, 2, 3, 4]);
        fs::write(root.join("crashed").join("audio.wav"), &wav).unwrap();
        save("sending", "transcribing", 48);
        fs::write(
            root.join("sending").join("audio.wav"),
            recording_store::wav_header(4, 1, 2, 24_000),
        )
        .unwrap();
        let parts = recording_parts_path(&root, "sending");
        fs::write(&parts, b"{\"key\":\"k\",\"parts\":[]}").unwrap();
        save("done", "complete", 48);
        let done_details = fs::read(recording_metadata_path(&root, "done")).unwrap();
        // Its audio file has gone; the others are still recovered.
        save("lost", "recording", 44);

        recover_interrupted(&root).unwrap();

        let wav = fs::read(root.join("crashed").join("audio.wav")).unwrap();
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 4);
        assert_eq!(&wav[44..], &[1, 2, 3, 4]);
        let crashed = read_recording_metadata(&root, "crashed").unwrap();
        assert_eq!(crashed.status, "failed");
        assert_eq!(crashed.error, RECORDING_INTERRUPTED_MESSAGE);
        assert_eq!(crashed.bytes, 48);
        let sending = read_recording_metadata(&root, "sending").unwrap();
        assert_eq!(sending.status, "failed");
        assert_eq!(sending.error, TRANSCRIPTION_INTERRUPTED_MESSAGE);
        assert!(
            parts.exists(),
            "a retry sends only the parts that did not finish"
        );
        let lost = read_recording_metadata(&root, "lost").unwrap();
        assert_eq!(lost.status, "failed");
        assert_eq!(lost.error, RECORDING_AUDIO_LOST_MESSAGE);
        assert_eq!(lost.bytes, 44);
        assert_eq!(
            fs::read(recording_metadata_path(&root, "done")).unwrap(),
            done_details
        );
        // Running it again changes nothing more.
        recover_interrupted(&root).unwrap();
        assert_eq!(
            read_recording_metadata(&root, "crashed").unwrap().status,
            "failed"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_recording_whose_metadata_cannot_be_written_does_not_stop_the_older_ones() {
        use std::os::unix::fs::PermissionsExt;
        let root =
            std::env::temp_dir().join(format!("openwhisper-recover-test-{}", Uuid::new_v4()));
        for (id, created_at_ms) in [("newest", 2), ("older", 1)] {
            fs::create_dir_all(root.join(id)).unwrap();
            let metadata = RecordingMetadata {
                id: id.to_string(),
                created_at_ms,
                name: id.to_string(),
                source: "microphone".to_string(),
                mime_type: "audio/wav".to_string(),
                file_name: "audio.wav".to_string(),
                status: "transcribing".to_string(),
                bytes: 44,
                transcript: String::new(),
                error: String::new(),
            };
            write_recording_metadata(&root, &metadata).unwrap();
        }
        let locked = root.join("newest");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();

        let result = recover_interrupted(&root);

        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_err());
        assert_eq!(
            read_recording_metadata(&root, "older").unwrap().status,
            "failed"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn imported_audio_is_copied_from_disk_into_saved_recordings() {
        let folder =
            std::env::temp_dir().join(format!("openwhisper-import-test-{}", Uuid::new_v4()));
        let root = folder.join("recordings");
        fs::create_dir_all(&folder).unwrap();
        let source = folder.join("Voice memo.M4A");
        fs::write(&source, b"m4a audio").unwrap();

        let id = import_recording(&root, &source).unwrap();

        let metadata = read_recording_metadata(&root, &id).unwrap();
        assert_eq!(metadata.name, "Voice memo.M4A");
        assert_eq!(metadata.source, "import");
        assert_eq!(metadata.mime_type, "audio/x-m4a");
        assert_eq!(metadata.file_name, "audio.m4a");
        assert_eq!(metadata.bytes, 9);
        assert_eq!(metadata.status, "saved");
        assert!(metadata.created_at_ms > 0);
        assert_eq!(
            (metadata.transcript.as_str(), metadata.error.as_str()),
            ("", "")
        );
        assert_eq!(
            fs::read(root.join(&id).join("audio.m4a")).unwrap(),
            b"m4a audio"
        );
        assert_eq!(
            fs::read(&source).unwrap(),
            b"m4a audio",
            "the original is untouched"
        );

        let empty = folder.join("empty.wav");
        fs::write(&empty, b"").unwrap();
        assert_eq!(
            import_recording(&root, &empty).err().as_deref(),
            Some("The selected audio file is empty")
        );
        assert_eq!(list_recording_metadata(&root).unwrap().len(), 1);
        fs::remove_dir_all(folder).unwrap();
    }
}
