//! The dictation rules the Android app also follows: the shortest recording
//! worth sending, the silence level, the prompt-echo check and the largest
//! upload. They live in packages/protocol/audio-rules.json, built into the
//! app, and their examples in packages/protocol/audio-examples/cases.json.

use crate::wav_file::read_wav_format;
use serde::Deserialize;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::OnceLock;

const SHARED_AUDIO_RULES_JSON: &str =
    include_str!("../../../../../packages/protocol/audio-rules.json");

/// How much of a saved recording the silence check reads at a time: whole
/// 16-bit samples.
const PCM_SCAN_BYTES: usize = 1024 * 1024;
/// How much of the text before it a long recording's next part is prompted with.
pub const PREVIOUS_PART_CHARS: usize = 1200;

#[derive(Debug, Deserialize)]
pub struct AudioRules {
    /// A quick tap of the shortcut captures a fraction of a second of PCM.
    /// Uploading it either fails (the API rejects clips under 0.1 s) or makes
    /// the model echo the dictionary prompt back, so anything this short is
    /// no audio.
    pub min_speech_seconds: f64,
    /// A muted or disconnected microphone produces near-digital silence. Real
    /// speech peaks far above this, even on quiet microphones.
    pub silent_pcm_peak: i32,
    /// A transcript that repeats at least this share of the prompt, and
    /// nothing else, is the model answering silence.
    pub prompt_echo_min_share: f64,
    /// The largest file sent in one transcription request.
    pub max_upload_bytes: u64,
    pub no_audio_message: String,
}

pub fn rules() -> &'static AudioRules {
    static RULES: OnceLock<AudioRules> = OnceLock::new();
    RULES.get_or_init(|| {
        serde_json::from_str(SHARED_AUDIO_RULES_JSON)
            .expect("packages/protocol/audio-rules.json is not a valid rule list")
    })
}

/// The largest file sent in one transcription request, shared with the
/// Android app.
pub fn max_upload_bytes() -> u64 {
    rules().max_upload_bytes
}

/// True when the 16-bit little-endian samples in `pcm` never reach the
/// silence level. The scan stops at the first sample that does.
///
/// The same check decides whether a whole recording is a muted microphone
/// and whether one part of a long recording is worth uploading.
pub fn pcm_is_silent(pcm: &[u8]) -> bool {
    let level = rules().silent_pcm_peak;
    pcm.chunks_exact(2)
        .all(|sample| i32::from(i16::from_le_bytes([sample[0], sample[1]])).abs() < level)
}

/// [`pcm_is_silent`] for audio read from `source`, one block at a time.
fn pcm_source_is_silent(source: &mut impl Read) -> io::Result<bool> {
    let mut block = Vec::with_capacity(PCM_SCAN_BYTES);
    loop {
        block.clear();
        let mut next_block = source.by_ref().take(PCM_SCAN_BYTES as u64);
        next_block.read_to_end(&mut block)?;
        if !pcm_is_silent(&block) {
            return Ok(false);
        }
        if block.len() < PCM_SCAN_BYTES {
            return Ok(true);
        }
    }
}

/// Lower case letters and digits of any script only, one space between words.
fn normalize_words(text: &str) -> String {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Transcription models answer silent or near-silent audio by repeating the
/// prompt they were sent. Such a transcript is no speech, not dictation.
pub fn echoes_prompt(text: &str, prompt: &str) -> bool {
    let spoken = normalize_words(text);
    let hints = normalize_words(prompt);
    if spoken.is_empty() || hints.is_empty() {
        return false;
    }
    hints.contains(&spoken)
        && spoken.chars().count() as f64
            >= hints.chars().count() as f64 * rules().prompt_echo_min_share
}

/// Transcription models answer unclear audio by saying back entries of the
/// glossary they were sent ("Zoon.", "Euphoric, Zoon."), which
/// [`echoes_prompt`] misses when they are under its share of the prompt. An
/// answer made only of whole entries, in any order, is no speech. Entries
/// are split at commas, semicolons, colons, new lines and sentence ends; a
/// dictation that is only a glossary name is dropped with them.
pub fn made_of_glossary_entries(text: &str, prompt: &str) -> bool {
    let spoken: Vec<String> = normalize_words(text)
        .split(' ')
        .filter(|word| !word.is_empty())
        .map(String::from)
        .collect();
    let mut chars = prompt.chars().peekable();
    let mut entries = vec![String::new()];
    while let Some(c) = chars.next() {
        let sentence_end =
            matches!(c, '.' | '!' | '?') && chars.peek().is_none_or(|next| next.is_whitespace());
        if matches!(c, ',' | ';' | ':' | '\n' | '\r') || sentence_end {
            entries.push(String::new());
        } else {
            entries.last_mut().expect("an entry").push(c);
        }
    }
    let entries: Vec<Vec<String>> = entries
        .iter()
        .map(|entry| normalize_words(entry))
        .filter(|entry| !entry.is_empty())
        .map(|entry| entry.split(' ').map(String::from).collect())
        .collect();
    if spoken.is_empty() || entries.is_empty() {
        return false;
    }
    // ends[i]: the first i spoken words are whole entries, one after another.
    let mut ends = vec![false; spoken.len() + 1];
    ends[0] = true;
    for start in 0..spoken.len() {
        if !ends[start] {
            continue;
        }
        for entry in &entries {
            if spoken[start..].starts_with(entry) {
                ends[start + entry.len()] = true;
            }
        }
    }
    ends[spoken.len()]
}

/// The text a long recording's next part is prompted with: the end of the
/// last part that had text.
pub fn previous_part_text(transcripts: &[String]) -> String {
    let previous = transcripts
        .iter()
        .rev()
        .find(|text| !text.is_empty())
        .map(String::as_str)
        .unwrap_or("");
    let chars = previous.chars().count();
    previous
        .chars()
        .skip(chars.saturating_sub(PREVIOUS_PART_CHARS))
        .collect()
}

/// A part's text, or nothing when it only repeats the prompt it was sent
/// with or the earlier text that prompt quotes. A part that is mostly
/// silence makes the model say its prompt back, which would paste a sentence
/// twice. The rules and their examples are shared with the Android app
/// (packages/protocol/audio-examples/cases.json, long_recording_parts).
pub fn kept_part_text(text: &str, prompt: &str, previous: &str) -> String {
    if echoes_prompt(text, prompt) || echoes_prompt(text, previous) {
        String::new()
    } else {
        text.to_string()
    }
}

fn too_short(seconds: f64) -> Option<String> {
    (seconds < rules().min_speech_seconds).then(|| format!("too_short={seconds:.2}s"))
}

/// Why raw 16-bit mono PCM of `size` bytes at `rate` Hz, `silent` when
/// [`pcm_is_silent`] for all of it, holds no speech, or None. Live sessions
/// check their chunks this way instead of keeping them.
pub fn no_speech_reason_from_counters(size: u64, silent: bool, rate: u32) -> Option<String> {
    let seconds = size as f64 / (f64::from(rate) * 2.0);
    too_short(seconds).or_else(|| silent.then(|| "silent".to_string()))
}

/// Why a saved 16-bit PCM WAV holds no speech, or None.
///
/// WAV is how the desktop saves a microphone recording. Other audio, and a
/// file that is not a plain PCM WAV, is left to the model.
pub fn no_speech_reason(path: &Path, mime_type: &str) -> Option<String> {
    if !matches!(mime_type, "audio/wav" | "audio/x-wav") {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let format = read_wav_format(&mut file).ok()?;
    if format.sample_width != 2 {
        return None;
    }
    if let Some(reason) = too_short(format.seconds()) {
        return Some(reason);
    }
    file.seek(SeekFrom::Start(format.data_offset)).ok()?;
    let mut audio = BufReader::new(file).take(format.data_bytes);
    pcm_source_is_silent(&mut audio)
        .ok()?
        .then(|| "silent".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::path::PathBuf;

    /// The shared examples, found from the core crate.
    fn examples_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .map(|dir| dir.join("packages/protocol/audio-examples"))
            .find(|dir| dir.is_dir())
            .expect("packages/protocol/audio-examples")
    }

    fn shared_cases() -> Value {
        serde_json::from_str(include_str!(
            "../../../../../packages/protocol/audio-examples/cases.json"
        ))
        .unwrap()
    }

    #[test]
    fn the_app_uses_exactly_the_shared_rules() {
        let shared: Value = serde_json::from_str(SHARED_AUDIO_RULES_JSON).unwrap();
        let rules = rules();
        assert_eq!(shared["min_speech_seconds"], rules.min_speech_seconds);
        assert_eq!(shared["silent_pcm_peak"], rules.silent_pcm_peak);
        assert_eq!(shared["prompt_echo_min_share"], rules.prompt_echo_min_share);
        assert_eq!(shared["max_upload_bytes"], rules.max_upload_bytes);
        assert_eq!(shared["no_audio_message"], rules.no_audio_message.as_str());
        assert!(max_upload_bytes() > 1_000_000);
    }

    fn expected_answer(reason: Option<String>) -> &'static str {
        match reason.as_deref() {
            None => "speech",
            Some("silent") => "silent",
            Some(reason) if reason.starts_with("too_short=") => "too_short",
            Some(_) => "unknown",
        }
    }

    #[test]
    fn every_example_recording_gets_its_expected_answer() {
        let cases = shared_cases();
        let cases = cases["audio"].as_array().unwrap();
        assert!(!cases.is_empty());
        for case in cases {
            let path = examples_dir().join(case["file"].as_str().unwrap());
            assert_eq!(
                expected_answer(no_speech_reason(&path, "audio/wav")),
                case["expected"],
                "{}",
                case["about"]
            );
        }
    }

    #[test]
    fn example_recordings_sent_as_raw_pcm_get_the_same_answer() {
        let cases = shared_cases();
        for case in cases["audio"].as_array().unwrap() {
            let path = examples_dir().join(case["file"].as_str().unwrap());
            let mut file = File::open(&path).unwrap();
            let format = read_wav_format(&mut file).unwrap();
            file.seek(SeekFrom::Start(format.data_offset)).unwrap();
            let mut pcm = vec![0; format.data_bytes as usize];
            file.read_exact(&mut pcm).unwrap();
            // A Live session checks its chunks instead of keeping them.
            let silent = pcm.chunks(4_800).all(pcm_is_silent);
            let reason =
                no_speech_reason_from_counters(pcm.len() as u64, silent, format.sample_rate);
            assert_eq!(
                expected_answer(reason),
                case["expected"],
                "{}",
                case["about"]
            );
        }
    }

    #[test]
    fn every_example_transcript_gets_its_expected_answer() {
        let cases = shared_cases();
        for case in cases["prompt_echo"].as_array().unwrap() {
            assert_eq!(
                echoes_prompt(
                    case["text"].as_str().unwrap(),
                    case["prompt"].as_str().unwrap()
                ),
                case["expected"].as_bool().unwrap(),
                "{}",
                case["about"]
            );
        }
    }

    #[test]
    fn every_glossary_example_gets_its_expected_answer() {
        let cases = shared_cases();
        for case in cases["glossary_entries"].as_array().unwrap() {
            assert_eq!(
                made_of_glossary_entries(
                    case["text"].as_str().unwrap(),
                    case["prompt"].as_str().unwrap()
                ),
                case["expected"].as_bool().unwrap(),
                "{}",
                case["about"]
            );
        }
    }

    #[test]
    fn other_audio_is_left_to_the_model() {
        let path = examples_dir().join("muted.wav");
        assert_eq!(no_speech_reason(&path, "audio/mpeg"), None);
        assert_eq!(
            no_speech_reason(Path::new("missing.wav"), "audio/wav"),
            None
        );
    }

    #[test]
    fn audio_is_silent_until_a_sample_reaches_the_silence_level() {
        let level = rules().silent_pcm_peak as i16;
        // Two whole blocks and a short one, all just too quiet.
        let quiet = (level - 1).to_le_bytes().repeat(PCM_SCAN_BYTES + 1);
        let silent = |pcm: &[u8]| {
            let answer = pcm_is_silent(pcm);
            assert_eq!(pcm_source_is_silent(&mut &pcm[..]).unwrap(), answer);
            answer
        };
        assert!(silent(&quiet));
        assert!(silent(&[]));
        // One sample in the first, second or short last block is enough.
        for start in [0, PCM_SCAN_BYTES, 2 * PCM_SCAN_BYTES] {
            let mut loud = quiet.clone();
            loud[start..start + 2].copy_from_slice(&(-level).to_le_bytes());
            assert!(!silent(&loud));
        }
    }

    #[test]
    fn the_silence_check_counts_either_sign_and_whole_samples_only() {
        let level = rules().silent_pcm_peak as i16;
        assert!(!pcm_is_silent(&level.to_le_bytes()));
        assert!(!pcm_is_silent(&i16::MIN.to_le_bytes()));
        // An odd last byte is no sample, and hides none before it.
        assert!(pcm_is_silent(&[0x10, 0x00, 0x7F]));
        assert!(!pcm_is_silent(&[0x00, 0x7F, 0x00]));
    }

    /// Gives its audio an odd number of bytes at a time, interrupted before
    /// each read, then ends or fails.
    struct UnsteadySource<'a> {
        pcm: &'a [u8],
        interrupted: bool,
        fails: bool,
    }

    impl Read for UnsteadySource<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.interrupted = !self.interrupted;
            if self.interrupted {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if self.pcm.is_empty() && self.fails {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let bytes = buffer.len().min(1_001);
            self.pcm.read(&mut buffer[..bytes])
        }
    }

    #[test]
    fn saved_audio_is_checked_in_whole_samples_however_it_is_read() {
        // Any sample read one byte off would be far above the silence level.
        let quiet = (rules().silent_pcm_peak as i16 - 1)
            .to_le_bytes()
            .repeat(PCM_SCAN_BYTES / 2 + 5);
        let check = |fails| {
            pcm_source_is_silent(&mut UnsteadySource {
                pcm: &quiet,
                interrupted: false,
                fails,
            })
        };
        assert!(check(false).unwrap());
        assert_eq!(
            check(true).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn the_next_part_quotes_the_end_of_the_last_part_with_text() {
        let long = "é".repeat(PREVIOUS_PART_CHARS + 5);
        assert_eq!(
            previous_part_text(&["First.".into(), long.clone(), String::new()]),
            "é".repeat(PREVIOUS_PART_CHARS)
        );
        assert_eq!(previous_part_text(&[]), "");
    }
}
