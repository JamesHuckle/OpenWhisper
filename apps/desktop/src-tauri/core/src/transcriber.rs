//! Turns a saved recording into text and tidies it, over the OpenAI API.
//!
//! A dictation goes in one request. A long recording goes in parts of a
//! fixed size, in order, each prompted with the end of the text before it;
//! each finished part is saved (src/saved_parts.rs), so a retry sends only
//! the rest. A microphone recording's parts go as lossless FLAC, made in
//! memory as each is sent, and as WAV once the service refuses one. The tidy
//! pass splits a long transcript at sentences and tidies up to five pieces at
//! once.
//!
//! The part rules are shared with the Android app
//! (packages/protocol/audio-examples/cases.json).

use crate::audio_rules::{
    kept_part_text, max_upload_bytes, pcm_is_silent, previous_part_text, rules,
};
use crate::flac_upload;
use crate::log_line;
use crate::openai_api::{ApiError, OpenAiApi};
use crate::recording_store::WAV_HEADER_BYTES;
use crate::saved_parts::{parts_key, SavedPart, SavedParts};
use crate::sync::lock;
use crate::wav_file::{read_wav_format, read_wav_part, WavFormat};
use futures_util::future::try_join_all;
use regex::Regex;
use std::fs::{self, File};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

const MIN_SENTENCES_PER_POLISH_CHUNK: usize = 4;
const MAX_PARALLEL_POLISH_CHUNKS: usize = 5;
const MAX_POLISH_CHUNK_CHARS: usize = 12_000;
/// Transcripts this short that already read cleanly are pasted without a
/// tidy call.
const MAX_SKIP_POLISH_WORDS: usize = 11;
/// Tidying a transcript needs no hidden thinking, which is billed and delays
/// the first word. A model that rejects "minimal" is asked again with "low".
pub const DEFAULT_POLISH_REASONING_EFFORT: &str = "minimal";
const FALLBACK_POLISH_REASONING_EFFORT: &str = "low";

const POLISH_SYSTEM: &str = "\
You are a master transcriber and transcript editor.
Return only the transcribed text, with only the modifications requested below.
Do not answer the speaker, continue the conversation, acknowledge instructions, add suggestions,
or add new content.

Rules (follow strictly):
- Strip filler words and verbal tics: um, uh, like (when used as filler), you know, sort of, \
kind of, basically, literally, right (at sentence ends), so (as a standalone sentence opener)
- Remove false starts and self-corrections (e.g. \"I want to\u{2014} I think we should\" \u{2192} \
\"I think we should\")
- Remove redundant repetition caused by mid-thought restarts
- Fix sentence boundaries, capitalisation, and punctuation
- Use a markdown bullet list ONLY if the speaker clearly enumerates three or more distinct items
- Do NOT paraphrase, add explanations, summarise, or change the speaker's meaning
- Never output acknowledgements such as \"Understood\", \"Got it\", or similar
- If the speaker includes meta-instructions about formatting or cleanup, apply them but do not
  include those instructions in the returned transcript unless they are clearly part of the
  dictated content
- Return ONLY the cleaned text \u{2014} no preamble, labels, or commentary";

#[derive(Debug, thiserror::Error)]
pub enum TranscribeError {
    #[error(transparent)]
    Api(#[from] ApiError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("{0}")]
    Message(String),
}

impl TranscribeError {
    /// The error without its message text, for logs.
    pub fn describe(&self) -> String {
        match self {
            TranscribeError::Api(error) => error.describe(),
            TranscribeError::Io(error) => format!("IoError kind={:?}", error.kind()),
            TranscribeError::Message(_) => "TranscriptionError".into(),
        }
    }

    /// Whether the service could not use the audio sent (HTTP 400): the
    /// part's WAV is sent instead.
    fn upload_refused(&self) -> bool {
        matches!(self, TranscribeError::Api(error) if error.is_bad_request())
    }
}

/// The tidy model and the reasoning effort it accepts. The effort is shared
/// by every dictation, so once a model refuses "minimal" later ones ask with
/// "low" at once.
#[derive(Clone)]
pub struct PolishSettings {
    pub model: String,
    pub effort: Arc<Mutex<String>>,
}

pub struct Transcriber<A> {
    api: A,
    model: String,
    polish: PolishSettings,
}

impl<A: OpenAiApi> Transcriber<A> {
    pub fn new(api: A, model: &str, polish: PolishSettings) -> Self {
        Self {
            api,
            model: model.to_string(),
            polish,
        }
    }

    /// Transcribes a whole recording in one request.
    pub async fn transcribe_bytes(
        &self,
        audio: Vec<u8>,
        mime_type: &str,
        prompt: &str,
    ) -> Result<String, TranscribeError> {
        if audio.is_empty() {
            return Err(TranscribeError::Message("No audio bytes provided".into()));
        }
        Ok(self
            .api
            .transcribe(audio, mime_type, &self.model, prompt)
            .await?)
    }

    /// Transcribes a saved recording. A WAV too large for one request, and
    /// any microphone WAV, goes in parts (`transcribe_wav_file`). With a
    /// `parts_path`, each finished part of a recording sent in more than one
    /// part is saved there and a later call with the same audio and settings
    /// (spoken language included) sends only the rest.
    pub async fn transcribe_recording(
        &self,
        audio: &SavedAudio,
        prompt: &str,
    ) -> Result<String, TranscribeError> {
        let size = fs::metadata(&audio.audio_path)
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        if size == 0 {
            return Err(TranscribeError::Message("No audio bytes provided".into()));
        }
        let limit = max_upload_bytes();
        if is_wav(&audio.mime_type) && (size > limit || audio.microphone) {
            return self.transcribe_wav_file(audio, prompt).await;
        }
        if size > limit {
            return Err(TranscribeError::Message(format!(
                "This compressed audio file is larger than {} MB. \
                 Convert it to a smaller MP3/M4A or split it before importing.",
                limit / (1 << 20)
            )));
        }
        let bytes = read_file(audio.audio_path.clone()).await?;
        self.transcribe_bytes(bytes, &audio.mime_type, prompt).await
    }

    /// Sends a saved WAV in parts of a fixed size, in order, each prompted
    /// with the end of the text before it. A microphone recording's parts go
    /// as lossless FLAC (src/flac_upload.rs), made in memory as each is sent,
    /// until one cannot be (`transcribe_wav_part`); the parts are the same
    /// either way, so a part saved as WAV is reused when a retry sends FLAC,
    /// and the other way round.
    async fn transcribe_wav_file(
        &self,
        audio: &SavedAudio,
        prompt: &str,
    ) -> Result<String, TranscribeError> {
        let path = &audio.audio_path;
        let format = read_wav_format(&mut File::open(path)?)?;
        let audio_bytes = format.data_bytes;
        let frame_bytes = format.frame_bytes();
        let wav_part_bytes = ((max_upload_bytes() - 128) / frame_bytes).max(1) * frame_bytes;
        let mut parts: Vec<(u64, u64)> = (0..audio_bytes)
            .step_by(wav_part_bytes as usize)
            .map(|start| (start, (start + wav_part_bytes).min(audio_bytes)))
            .collect();
        // The service refuses a clip that is too short, so a last part
        // shorter than the shortest recording worth sending takes the end of
        // the part before it.
        let min_part_frames = (rules().min_speech_seconds * f64::from(format.sample_rate)).ceil();
        let min_part_bytes = min_part_frames as u64 * frame_bytes;
        if let [.., (previous_start, previous_end), (last_start, _)] = parts.as_mut_slice() {
            if audio_bytes - *last_start < min_part_bytes
                && audio_bytes.saturating_sub(min_part_bytes) > *previous_start
            {
                *previous_end = audio_bytes - min_part_bytes;
                *last_start = *previous_end;
            }
        }
        // A recording sent in one request saves no parts: a retry sends it
        // whole again anyway.
        let parts_path = audio.parts_path.as_ref().filter(|_| parts.len() > 1);
        let key = parts_key(path, &self.model, self.api.language(), prompt)?;
        let mut saved = SavedParts::new(parts_path.cloned(), key);
        let mut flac = audio.microphone && format.sample_width == 2;

        let mut transcripts: Vec<String> = Vec::new();
        for (index, &(start, mut end)) in parts.iter().enumerate() {
            // A part finished on an earlier try is looked up before its audio
            // is read, so a retry reads only the parts still to send.
            let mut done = saved.get(index, start, end).map(|part| part.text.clone());
            let mut wav = Vec::new();
            if done.is_none() {
                wav = read_wav_file_part(path.clone(), format, start, end).await?;
                let audio_read = wav.len() as u64 - WAV_HEADER_BYTES;
                if audio_read == 0 {
                    break;
                }
                // A read that ended early (the file shrank after its format
                // was read) is looked up again with the range it read.
                end = start + audio_read;
                done = saved.get(index, start, end).map(|part| part.text.clone());
            }
            let text = match done {
                // Its text is reused, and builds the next part's prompt as
                // before.
                Some(text) => text,
                None => {
                    // A silent part is never uploaded: it costs a request and
                    // the model answers it by repeating its prompt. It is
                    // saved as finished and empty, so a retry skips it too.
                    let text = if format.sample_width == 2
                        && pcm_is_silent(&wav[WAV_HEADER_BYTES as usize..])
                    {
                        String::new()
                    } else {
                        let previous = previous_part_text(&transcripts);
                        let contextual_prompt = if previous.is_empty() {
                            prompt.to_string()
                        } else {
                            format!("{prompt}\nPrevious segment transcript: {previous}")
                                .trim()
                                .to_string()
                        };
                        let text = self
                            .transcribe_wav_part(wav, format, &mut flac, &contextual_prompt, index)
                            .await?;
                        kept_part_text(text.trim(), &contextual_prompt, &previous)
                    };
                    saved.add(
                        index,
                        SavedPart {
                            start,
                            end,
                            text: text.clone(),
                        },
                    );
                    text
                }
            };
            transcripts.push(text);
        }
        Ok(transcripts
            .iter()
            .filter(|text| !text.is_empty())
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" ")
            .trim()
            .to_string())
    }

    /// Sends one WAV part, encoded as FLAC while `flac` holds. When the FLAC
    /// cannot be made, is too large for one request or is refused by the
    /// service, the same WAV is sent instead, and `flac` is cleared so the
    /// rest of the recording goes as WAV.
    ///
    /// Logs how long the encoding took and the sizes before and after, so the
    /// wait it adds between stopping and the text appearing can be checked.
    async fn transcribe_wav_part(
        &self,
        wav: Vec<u8>,
        format: WavFormat,
        flac: &mut bool,
        prompt: &str,
        index: usize,
    ) -> Result<String, TranscribeError> {
        if !*flac {
            return self.transcribe_bytes(wav, "audio/wav", prompt).await;
        }
        let part = index + 1;
        let started = Instant::now();
        // Shared with the encoder's thread, so the WAV is still here to send
        // if encoding fails, even by a panic.
        let wav = Arc::new(wav);
        let encoded = {
            let wav = Arc::clone(&wav);
            blocking(move || flac_upload::encode_pcm16(&wav, &format)).await
        };
        let wav = Arc::try_unwrap(wav).unwrap_or_else(|wav| wav.to_vec());
        match encoded {
            Ok(body) if body.len() as u64 <= max_upload_bytes() => {
                log_line!(
                    "recording",
                    "FLAC upload part={part} encode_ms={} wav_bytes={} flac_bytes={}",
                    started.elapsed().as_millis(),
                    wav.len(),
                    body.len()
                );
                match self
                    .transcribe_bytes(body, flac_upload::MIME_TYPE, prompt)
                    .await
                {
                    Err(error) if error.upload_refused() => log_line!(
                        "parts",
                        "FLAC part refused part={part} error={}; sending the rest as WAV",
                        error.describe()
                    ),
                    sent => return sent,
                }
            }
            Ok(body) => log_line!(
                "recording",
                "FLAC upload part={part} too large flac_bytes={}; sending the rest as WAV",
                body.len()
            ),
            Err(error) => log_line!(
                "recording",
                "FLAC upload part={part} failed: {error}; sending the rest as WAV"
            ),
        }
        *flac = false;
        self.transcribe_bytes(wav, "audio/wav", prompt).await
    }

    /// Runs a fast model pass to strip filler words, fix sentence structure
    /// and add basic markdown formatting. Fails on API errors; the caller
    /// keeps the raw text.
    pub async fn polish(&self, text: &str, custom_prompt: &str) -> Result<String, ApiError> {
        let stripped = text.trim();
        if stripped.is_empty() {
            return Ok(text.to_string());
        }
        let system = build_polish_system(custom_prompt);
        let chunks = chunk_for_polish(stripped);
        log_line!(
            "polish",
            "chunk_plan model={} chunks={} input_chars={} custom_prompt_chars={}",
            self.polish.model,
            chunks.len(),
            stripped.chars().count(),
            custom_prompt.trim().chars().count()
        );
        let total = chunks.len();
        if total == 1 {
            return self.polish_chunk(&system, &chunks[0], 1, 1).await;
        }
        let limit = tokio::sync::Semaphore::new(MAX_PARALLEL_POLISH_CHUNKS);
        let jobs = chunks.iter().enumerate().map(|(index, chunk)| {
            let (limit, system) = (&limit, &system);
            async move {
                let _turn = limit.acquire().await;
                self.polish_chunk(system, chunk, index + 1, total).await
            }
        });
        let results = try_join_all(jobs).await?;
        Ok(join_polish_chunks(&results))
    }

    async fn polish_chunk(
        &self,
        system: &str,
        text: &str,
        chunk: usize,
        total: usize,
    ) -> Result<String, ApiError> {
        // Log only sizes, timings and error codes: the prompt, the dictated
        // words and the tidied result are private and must never reach the
        // log.
        let started = Instant::now();
        let chars = text.chars().count();
        match self.request_polish(system, text).await {
            Ok((result, effort)) => {
                log_line!(
                    "polish",
                    "chunk_done chunk={chunk}/{total} system_chars={} input_chars={chars} \
                     output_chars={} effort={effort} elapsed_ms={}",
                    system.chars().count(),
                    result.chars().count(),
                    started.elapsed().as_millis()
                );
                Ok(result)
            }
            Err(error) => {
                log_line!(
                    "polish",
                    "chunk_failed chunk={chunk}/{total} input_chars={chars} elapsed_ms={} error={}",
                    started.elapsed().as_millis(),
                    error.describe()
                );
                Err(error)
            }
        }
    }

    /// The tidied text and the reasoning effort used.
    async fn request_polish(&self, system: &str, text: &str) -> Result<(String, String), ApiError> {
        let mut effort = lock(&self.polish.effort).clone();
        let answer = match self
            .api
            .respond(&self.polish.model, system, text, &effort)
            .await
        {
            Err(error)
                if error.is_bad_request()
                    && error.param() == Some("reasoning.effort")
                    && effort != FALLBACK_POLISH_REASONING_EFFORT =>
            {
                // Remembered, so later chunks and dictations ask with "low" at once.
                effort = FALLBACK_POLISH_REASONING_EFFORT.to_string();
                *lock(&self.polish.effort) = effort.clone();
                log_line!(
                    "polish",
                    "effort_fallback model={} effort={effort} error={}",
                    self.polish.model,
                    error.describe()
                );
                self.api
                    .respond(&self.polish.model, system, text, &effort)
                    .await?
            }
            answer => answer?,
        };
        let answer = answer.trim();
        let result = if answer.is_empty() { text } else { answer };
        Ok((result.to_string(), effort))
    }
}

/// A saved recording to transcribe. Nothing here is changed or removed.
pub struct SavedAudio {
    pub audio_path: PathBuf,
    pub mime_type: String,
    /// A 16-bit PCM WAV from the microphone, uploaded as smaller lossless
    /// FLAC.
    pub microphone: bool,
    /// Where the finished parts of a long recording are saved, so a retry
    /// after a failure sends only the rest.
    pub parts_path: Option<PathBuf>,
}

fn is_wav(mime_type: &str) -> bool {
    matches!(mime_type, "audio/wav" | "audio/x-wav")
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| io::Error::other(error.to_string()))?
}

async fn read_file(path: PathBuf) -> io::Result<Vec<u8>> {
    blocking(move || fs::read(path)).await
}

/// The WAV's audio from byte `start` to `end` (or its end), as the WAV
/// file uploaded for it.
async fn read_wav_file_part(
    path: PathBuf,
    format: WavFormat,
    start: u64,
    end: u64,
) -> io::Result<Vec<u8>> {
    #[cfg(test)]
    lock(&tests::AUDIO_READS).push((path.clone(), start, end));
    blocking(move || read_wav_part(File::open(path)?, format, start, end)).await
}

fn build_polish_system(custom_prompt: &str) -> String {
    let extra = custom_prompt.trim();
    if extra.is_empty() {
        return POLISH_SYSTEM.to_string();
    }
    format!(
        "{POLISH_SYSTEM}\n\nAdditional modifications requested by the user (apply these too, \
         while still returning only the cleaned transcript text):\n{extra}"
    )
}

/// The transcript in sentences: each ends at `.`, `!` or `?`, with any
/// closing quotes or brackets after it, followed by white space.
fn split_sentences(text: &str) -> Vec<&str> {
    static SENTENCE_END: OnceLock<Regex> = OnceLock::new();
    let sentence_end = SENTENCE_END.get_or_init(|| {
        Regex::new(r#"[.!?]["'\x{201d}\x{2019})\]]*\s+"#).expect("the sentence-end pattern")
    });
    let text = text.trim();
    let mut start = 0;
    let mut sentences: Vec<&str> = sentence_end
        .find_iter(text)
        .map(|sentence_end| {
            let sentence = text[start..sentence_end.end()].trim();
            start = sentence_end.end();
            sentence
        })
        .collect();
    sentences.push(text[start..].trim());
    sentences.retain(|sentence| !sentence.is_empty());
    if sentences.is_empty() {
        vec![text]
    } else {
        sentences
    }
}

fn chunk_for_polish(text: &str) -> Vec<String> {
    let sentences = split_sentences(text);
    if sentences.len() <= MIN_SENTENCES_PER_POLISH_CHUNK
        && text.chars().count() <= MAX_POLISH_CHUNK_CHARS
    {
        return vec![text.to_string()];
    }
    let mut chunks = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    let mut current_chars = 0;
    for sentence in sentences {
        let chars = sentence.chars().count();
        let added = chars + usize::from(!current.is_empty());
        if !current.is_empty() && current_chars + added > MAX_POLISH_CHUNK_CHARS {
            chunks.push(current.join(" "));
            current.clear();
            current_chars = 0;
        }
        current.push(sentence);
        current_chars += chars + usize::from(current.len() > 1);
    }
    if !current.is_empty() {
        chunks.push(current.join(" "));
    }
    if chunks.is_empty() {
        vec![text.to_string()]
    } else {
        chunks
    }
}

fn join_polish_chunks(chunks: &[String]) -> String {
    let cleaned: Vec<&str> = chunks
        .iter()
        .map(|chunk| chunk.trim())
        .filter(|chunk| !chunk.is_empty())
        .collect();
    let separator = if cleaned.iter().any(|chunk| chunk.contains('\n')) {
        "\n\n"
    } else {
        " "
    };
    cleaned.join(separator)
}

/// Signs that the default tidy pass would change a transcript: filler words
/// and verbal tics, a sentence opened with "so", a tag "right" at the end,
/// self-corrections marked by dashes, what may be a spoken formatting command
/// ("Put this in capitals: hello.") or an enumeration the list rule could
/// format (two or more commas). Stuttered repeats ("the the") are checked in
/// `has_repeated_word`.
fn polish_needed() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)\b(?:um+|uh+|uhm|erm|er|ah|hmm+|mm+|you know|i mean|sort of|kind of|basically|literally)\b",
            r"|(?:^|,\s*)like\b|\blike,",
            r"|^so\b",
            r"|,\s*right\W*$",
            r"|--|\x{2014}|\x{2013}|\s-\s|\.\.\.|\x{2026}",
            r"|[:;]|,[^,]*,",
            r"|\b(?:capitals?|capitali[sz]e\w*|upper ?case|lower ?case|all caps|bold|italics?",
            r"|bullets?|bullet points?|numbered|list|new line|new paragraph|full stop|comma",
            r"|question mark|exclamation (?:mark|point)|quotes?|quotation marks?|format\w*)\b",
        ))
        .expect("the tidy-needed pattern")
    })
}

/// A word said twice in a row ("the the"), in any case.
fn has_repeated_word(text: &str) -> bool {
    static WORD: OnceLock<Regex> = OnceLock::new();
    let word = WORD.get_or_init(|| Regex::new(r"\w+").expect("the word pattern"));
    let words: Vec<_> = word.find_iter(text).collect();
    words.windows(2).any(|pair| {
        let between = &text[pair[0].end()..pair[1].start()];
        !between.is_empty()
            && between.chars().all(char::is_whitespace)
            && pair[0].as_str().to_lowercase() == pair[1].as_str().to_lowercase()
    })
}

/// Whether the default tidy pass would leave this transcript as it is.
///
/// True for one short, already punctuated sentence with no filler words or
/// false starts, so the caller can paste it at once instead of paying for a
/// model call and waiting for it.
pub fn is_short_clean_transcript(text: &str) -> bool {
    let stripped = text.trim();
    if stripped.is_empty() || stripped.split_whitespace().count() > MAX_SKIP_POLISH_WORDS {
        return false;
    }
    let first = stripped.chars().next().unwrap_or(' ');
    if !(first.is_uppercase() || first.is_numeric()) {
        return false;
    }
    let last = stripped.chars().last().unwrap_or(' ');
    let body = &stripped[..stripped.len() - last.len_utf8()];
    let mut body_chars = body.chars().peekable();
    let mut inner_sentence_end = false;
    while let Some(c) = body_chars.next() {
        if matches!(c, '.' | '?' | '!')
            && body_chars.peek().is_some_and(|next| next.is_whitespace())
        {
            inner_sentence_end = true;
        }
    }
    if !matches!(last, '.' | '?' | '!') || inner_sentence_end || stripped.contains('\n') {
        return false;
    }
    !polish_needed().is_match(stripped) && !has_repeated_word(stripped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_rules::rules;
    use crate::wav_file::wav_bytes;
    use serde_json::Value;
    use std::collections::VecDeque;
    use std::io::{Seek, SeekFrom, Write};
    use std::path::Path;

    const SPEECH: i16 = 8_000;

    /// Every WAV byte range `read_wav_file_part` read, with its file.
    pub(super) static AUDIO_READS: Mutex<Vec<(PathBuf, u64, u64)>> = Mutex::new(Vec::new());

    fn part_bytes() -> u64 {
        (max_upload_bytes() - 128) / 2 * 2
    }

    /// A stand-in for OpenAI: answers transcriptions and tidy requests from
    /// queues, and keeps what it was sent.
    #[derive(Default)]
    struct FakeApi {
        transcripts: Mutex<VecDeque<Result<String, ApiError>>>,
        responses: Mutex<VecDeque<Result<String, ApiError>>>,
        /// Each upload's type, prompt and (for FLAC) bytes.
        sent: Mutex<Vec<(String, String, Option<Vec<u8>>)>>,
        /// Each WAV upload's bytes.
        wavs: Mutex<Vec<Vec<u8>>>,
        /// Each tidy request's text and effort.
        tidied: Mutex<Vec<(String, String)>>,
        /// The spoken language chosen, or empty to detect it.
        language: String,
    }

    impl FakeApi {
        fn transcribing(replies: Vec<Result<String, ApiError>>) -> Self {
            Self {
                transcripts: Mutex::new(replies.into()),
                ..Self::default()
            }
        }
    }

    impl OpenAiApi for FakeApi {
        fn language(&self) -> &str {
            &self.language
        }

        async fn transcribe(
            &self,
            audio: Vec<u8>,
            mime_type: &str,
            _model: &str,
            prompt: &str,
        ) -> Result<String, ApiError> {
            let flac = if mime_type == "audio/wav" {
                assert_eq!(&audio[..4], b"RIFF");
                assert!(audio.len() as u64 <= max_upload_bytes());
                lock(&self.wavs).push(audio);
                None
            } else {
                (mime_type == "audio/flac").then_some(audio)
            };
            lock(&self.sent).push((mime_type.into(), prompt.into(), flac));
            lock(&self.transcripts)
                .pop_front()
                .expect("a queued transcript")
        }

        async fn respond(
            &self,
            _model: &str,
            _system: &str,
            text: &str,
            effort: &str,
        ) -> Result<String, ApiError> {
            lock(&self.tidied).push((text.into(), effort.into()));
            lock(&self.responses)
                .pop_front()
                .expect("a queued response")
        }
    }

    fn transcriber(api: FakeApi) -> Transcriber<FakeApi> {
        Transcriber::new(
            api,
            "gpt-transcribe",
            PolishSettings {
                model: "gpt-5-nano".into(),
                effort: Arc::new(Mutex::new(DEFAULT_POLISH_REASONING_EFFORT.into())),
            },
        )
    }

    fn bad_request(param: Option<&str>) -> ApiError {
        ApiError::Status {
            status: 400,
            code: Some("invalid_input".into()),
            param: param.map(str::to_string),
            message: "Could not process input".into(),
            retry_after: None,
        }
    }

    /// A saved desktop recording just long enough to be sent in one part per
    /// entry of `peaks`. Each part is silence with one sample at its level
    /// (0 leaves it silent). The file is sparse, so it costs no disk space.
    fn long_wav(dir: &Path, peaks: &[i16]) -> PathBuf {
        let parts = peaks.len() as u64;
        let pcm_bytes = (parts - 1) * part_bytes() + 24_000 * 2;
        let path = dir.join("audio.wav");
        let mut file = File::create(&path).unwrap();
        file.write_all(&crate::recording_store::wav_header(
            pcm_bytes as u32,
            1,
            2,
            24_000,
        ))
        .unwrap();
        file.set_len(44 + pcm_bytes).unwrap();
        for (index, &peak) in peaks.iter().enumerate() {
            if peak != 0 {
                file.seek(SeekFrom::Start(44 + index as u64 * part_bytes() + 1_000))
                    .unwrap();
                file.write_all(&(-peak).to_le_bytes()).unwrap();
            }
        }
        path
    }

    /// The PCM bytes a FLAC upload decodes to.
    fn decoded_pcm(flac: &[u8]) -> Vec<u8> {
        claxon::FlacReader::new(flac)
            .unwrap()
            .samples()
            .flat_map(|sample| (sample.unwrap() as i16).to_le_bytes())
            .collect()
    }

    fn saved_texts(path: &Path) -> Vec<(u64, u64, String)> {
        let saved: Value =
            serde_json::from_str(&fs::read_to_string(path.with_file_name("parts.json")).unwrap())
                .unwrap();
        saved["parts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|part| {
                (
                    part["start"].as_u64().unwrap(),
                    part["end"].as_u64().unwrap(),
                    part["text"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    struct LongRun {
        result: Result<String, TranscribeError>,
        prompts: Vec<String>,
        sent: Vec<(String, Option<Vec<u8>>)>,
        /// The WAV byte ranges read, in order.
        reads: Vec<(u64, u64)>,
        /// Each WAV upload's bytes.
        wavs: Vec<Vec<u8>>,
    }

    /// Transcribes the WAV at `path` with its parts saved beside it, as a
    /// microphone recording or an import, detecting the spoken language.
    async fn transcribe_long(
        path: &Path,
        replies: Vec<Result<String, ApiError>>,
        prompt: &str,
        microphone: bool,
    ) -> LongRun {
        transcribe_long_in("", path, replies, prompt, microphone).await
    }

    /// `transcribe_long` with `language` chosen ("en"), or detected when empty.
    async fn transcribe_long_in(
        language: &str,
        path: &Path,
        replies: Vec<Result<String, ApiError>>,
        prompt: &str,
        microphone: bool,
    ) -> LongRun {
        let count = replies.len();
        let transcriber = transcriber(FakeApi {
            language: language.into(),
            ..FakeApi::transcribing(replies)
        });
        // Each test has its own folder, so reads of `path` are this run's.
        let reads_before = audio_reads(path).len();
        let recording = SavedAudio {
            audio_path: path.to_path_buf(),
            mime_type: "audio/wav".into(),
            microphone,
            parts_path: Some(path.with_file_name("parts.json")),
        };
        let result = transcriber.transcribe_recording(&recording, prompt).await;
        assert!(
            lock(&transcriber.api.transcripts).is_empty() || result.is_err(),
            "every one of {count} replies was used"
        );
        let sent = lock(&transcriber.api.sent).clone();
        let wavs = std::mem::take(&mut *lock(&transcriber.api.wavs));
        LongRun {
            result,
            prompts: sent.iter().map(|(_, prompt, _)| prompt.clone()).collect(),
            sent: sent
                .into_iter()
                .map(|(mime, _, flac)| (mime, flac))
                .collect(),
            reads: audio_reads(path).split_off(reads_before),
            wavs,
        }
    }

    /// The WAV file a part of `path`'s audio is uploaded as: the header for
    /// its length, then its audio as the file holds it.
    fn wav_part(path: &Path, start: u64, end: u64) -> Vec<u8> {
        let audio = fs::read(path).unwrap();
        let pcm = &audio[44 + start as usize..44 + end as usize];
        [
            &crate::recording_store::wav_header(pcm.len() as u32, 1, 2, 24_000)[..],
            pcm,
        ]
        .concat()
    }

    /// The byte ranges read from `path`'s audio.
    fn audio_reads(path: &Path) -> Vec<(u64, u64)> {
        lock(&AUDIO_READS)
            .iter()
            .filter(|(read, _, _)| read == path)
            .map(|&(_, start, end)| (start, end))
            .collect()
    }

    fn ok(texts: &[&str]) -> Vec<Result<String, ApiError>> {
        texts.iter().map(|text| Ok(text.to_string())).collect()
    }

    #[tokio::test]
    async fn a_sixty_minute_wav_is_transcribed_in_bounded_ordered_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let pcm_bytes: u64 = 60 * 60 * 24_000 * 2;
        let path = dir.path().join("sixty-minutes.wav");
        let mut file = File::create(&path).unwrap();
        file.write_all(&crate::recording_store::wav_header(
            pcm_bytes as u32,
            1,
            2,
            24_000,
        ))
        .unwrap();
        file.set_len(44 + pcm_bytes).unwrap();
        // A loud sample every megabyte, so no part is silent.
        for offset in (0..pcm_bytes).step_by(1 << 20) {
            file.seek(SeekFrom::Start(44 + offset)).unwrap();
            file.write_all(&SPEECH.to_le_bytes()).unwrap();
        }
        let parts = pcm_bytes.div_ceil(part_bytes()) as usize;
        let replies = (1..=parts).map(|n| Ok(format!("segment-{n}"))).collect();
        let transcriber = transcriber(FakeApi::transcribing(replies));

        let imported = SavedAudio {
            audio_path: path,
            mime_type: "audio/wav".into(),
            microphone: false,
            parts_path: None,
        };

        let text = transcriber
            .transcribe_recording(&imported, "")
            .await
            .unwrap();

        assert!(parts > 1);
        assert_eq!(lock(&transcriber.api.sent).len(), parts);
        assert_eq!(
            text,
            (1..=parts)
                .map(|n| format!("segment-{n}"))
                .collect::<Vec<_>>()
                .join(" ")
        );
    }

    /// Fills part `index` of the long WAV at `path` with loud noise, which
    /// FLAC cannot make smaller.
    fn fill_with_noise(path: &Path, index: u64) {
        let mut seed = 12_345_u32;
        let noise: Vec<u8> = (0..part_bytes())
            .map(|_| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                (seed >> 24) as u8
            })
            .collect();
        let mut file = File::options().write(true).open(path).unwrap();
        file.seek(SeekFrom::Start(44 + index * part_bytes()))
            .unwrap();
        file.write_all(&noise).unwrap();
    }

    #[tokio::test]
    async fn a_long_recording_is_sent_as_flac_parts_with_chained_prompts() {
        let dir = tempfile::tempdir().unwrap();
        let path = long_wav(dir.path(), &[SPEECH; 3]);
        let audio_bytes = fs::metadata(&path).unwrap().len() - 44;

        let run = transcribe_long(&path, ok(&["First.", "Second.", "Third."]), "Zoon", true).await;
        let saved = saved_texts(&path);
        // A retry after every part finished uploads nothing.
        let retry = transcribe_long(&path, vec![], "Zoon", true).await;

        assert_eq!(run.result.unwrap(), "First. Second. Third.");
        let ranges = [
            (0, part_bytes()),
            (part_bytes(), 2 * part_bytes()),
            (2 * part_bytes(), audio_bytes),
        ];
        assert_eq!(run.sent.len(), 3);
        for ((mime, flac), (start, end)) in run.sent.iter().zip(ranges) {
            assert_eq!(mime, "audio/flac");
            let flac = flac.as_ref().unwrap();
            assert!(flac.len() as u64 <= max_upload_bytes());
            // Each part is one whole FLAC file of exactly its WAV range.
            assert!(decoded_pcm(flac)[..] == wav_part(&path, start, end)[44..]);
        }
        assert_eq!(
            run.prompts,
            [
                "Zoon",
                "Zoon\nPrevious segment transcript: First.",
                "Zoon\nPrevious segment transcript: Second.",
            ]
        );
        assert_eq!(
            saved,
            [
                (0, part_bytes(), "First.".to_string()),
                (part_bytes(), 2 * part_bytes(), "Second.".to_string()),
                (2 * part_bytes(), audio_bytes, "Third.".to_string()),
            ]
        );
        assert_eq!(retry.result.unwrap(), "First. Second. Third.");
        assert!(retry.sent.is_empty());
        assert!(retry.reads.is_empty());
    }

    #[tokio::test]
    async fn a_refused_flac_part_is_resent_as_its_wav_and_the_rest_goes_as_wav() {
        let dir = tempfile::tempdir().unwrap();
        let path = long_wav(dir.path(), &[SPEECH; 3]);
        let audio_bytes = fs::metadata(&path).unwrap().len() - 44;

        let run = transcribe_long(
            &path,
            vec![
                Ok("One.".into()),
                Err(bad_request(None)),
                Ok("Two.".into()),
                Ok("Three.".into()),
            ],
            "Zoon",
            true,
        )
        .await;
        // The parts are the same as FLAC or WAV, so a retry reuses them all.
        let retry = transcribe_long(&path, vec![], "Zoon", true).await;

        assert_eq!(run.result.unwrap(), "One. Two. Three.");
        assert_eq!(
            run.sent
                .iter()
                .map(|(mime, _)| mime.as_str())
                .collect::<Vec<_>>(),
            ["audio/flac", "audio/flac", "audio/wav", "audio/wav"]
        );
        assert_eq!(
            run.prompts,
            [
                "Zoon",
                "Zoon\nPrevious segment transcript: One.",
                "Zoon\nPrevious segment transcript: One.",
                "Zoon\nPrevious segment transcript: Two.",
            ]
        );
        // The refused part's audio is sent again from the WAV it was encoded
        // from: each part is read once.
        assert!(
            run.wavs
                == [
                    wav_part(&path, part_bytes(), 2 * part_bytes()),
                    wav_part(&path, 2 * part_bytes(), audio_bytes),
                ]
        );
        assert_eq!(
            run.reads,
            [
                (0, part_bytes()),
                (part_bytes(), 2 * part_bytes()),
                (2 * part_bytes(), audio_bytes),
            ]
        );
        assert_eq!(retry.result.unwrap(), "One. Two. Three.");
        assert!(retry.sent.is_empty());
    }

    #[tokio::test]
    async fn a_retry_after_falling_back_to_wav_sends_only_the_unfinished_audio() {
        let dir = tempfile::tempdir().unwrap();
        let path = long_wav(dir.path(), &[SPEECH; 3]);
        let audio_bytes = fs::metadata(&path).unwrap().len() - 44;

        let failed = transcribe_long(
            &path,
            vec![
                Ok("One.".into()),
                Err(bad_request(None)),
                Ok("Two.".into()),
                Err(ApiError::Connection("reset".into())),
            ],
            "Zoon",
            true,
        )
        .await;
        let retry = transcribe_long(&path, ok(&["Three."]), "Zoon", true).await;

        assert!(failed.result.is_err());
        assert_eq!(retry.result.unwrap(), "One. Two. Three.");
        // Only the part that did not finish is read and sent, as FLAC again.
        assert_eq!(retry.reads, [(2 * part_bytes(), audio_bytes)]);
        assert_eq!(retry.sent.len(), 1);
        assert_eq!(retry.sent[0].0, "audio/flac");
        assert!(
            decoded_pcm(retry.sent[0].1.as_ref().unwrap())[..]
                == wav_part(&path, 2 * part_bytes(), audio_bytes)[44..]
        );
        assert_eq!(retry.prompts, ["Zoon\nPrevious segment transcript: Two."]);
    }

    #[tokio::test]
    async fn a_flac_part_too_large_for_one_request_is_sent_as_wav() {
        let dir = tempfile::tempdir().unwrap();
        let path = long_wav(dir.path(), &[SPEECH; 2]);
        let audio_bytes = fs::metadata(&path).unwrap().len() - 44;
        fill_with_noise(&path, 0);

        let run = transcribe_long(&path, ok(&["Noise.", "Speech."]), "Zoon", true).await;

        assert_eq!(run.result.unwrap(), "Noise. Speech.");
        assert!(run.sent.iter().all(|(mime, _)| mime == "audio/wav"));
        assert!(
            run.wavs
                == [
                    wav_part(&path, 0, part_bytes()),
                    wav_part(&path, part_bytes(), audio_bytes),
                ]
        );
    }

    #[tokio::test]
    async fn a_silent_flac_part_is_never_uploaded() {
        let dir = tempfile::tempdir().unwrap();
        let path = long_wav(dir.path(), &[SPEECH, 0, 0]);
        let audio_bytes = fs::metadata(&path).unwrap().len() - 44;

        let run = transcribe_long(&path, ok(&["Only part."]), "Zoon", true).await;

        assert_eq!(run.result.unwrap(), "Only part.");
        assert_eq!(
            run.sent
                .iter()
                .map(|(mime, _)| mime.as_str())
                .collect::<Vec<_>>(),
            ["audio/flac"]
        );
        assert_eq!(
            saved_texts(&path),
            [
                (0, part_bytes(), "Only part.".to_string()),
                (part_bytes(), 2 * part_bytes(), String::new()),
                (2 * part_bytes(), audio_bytes, String::new()),
            ]
        );
    }

    #[tokio::test]
    async fn long_recordings_follow_the_part_rules_shared_with_android() {
        let cases: Value = serde_json::from_str(include_str!(
            "../../../../../packages/protocol/audio-examples/cases.json"
        ))
        .unwrap();
        let cases = cases["long_recording_parts"].as_array().unwrap();
        assert!(!cases.is_empty());
        for case in cases {
            for as_flac in [false, true] {
                let about = format!("{} (as_flac={as_flac})", case["about"]);
                let replies: Vec<Option<&str>> = case["parts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(Value::as_str)
                    .collect();
                let dir = tempfile::tempdir().unwrap();
                // A silent part (null) never reaches the silence level.
                let peaks: Vec<i16> = replies
                    .iter()
                    .map(|reply| if reply.is_some() { SPEECH } else { 0 })
                    .collect();
                let path = long_wav(dir.path(), &peaks);

                let run = transcribe_long(
                    &path,
                    replies
                        .iter()
                        .flatten()
                        .map(|text| Ok(text.to_string()))
                        .collect(),
                    "Zoon",
                    as_flac,
                )
                .await;

                assert_eq!(run.result.unwrap(), case["transcript"], "{about}");
                let mime = if as_flac { "audio/flac" } else { "audio/wav" };
                assert!(run.sent.iter().all(|(sent, _)| sent == mime), "{about}");
                let expected_prompts: Vec<String> = case["quoted"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|quoted| {
                        if quoted.is_empty() {
                            "Zoon".to_string()
                        } else {
                            format!("Zoon\nPrevious segment transcript: {quoted}")
                        }
                    })
                    .collect();
                assert_eq!(run.prompts, expected_prompts, "{about}");
                let dropped: Vec<u64> = case["dropped"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|index| index.as_u64().unwrap())
                    .collect();
                let expected_saved: Vec<String> = replies
                    .iter()
                    .enumerate()
                    .map(|(index, reply)| match reply {
                        Some(text) if !dropped.contains(&(index as u64)) => text.trim().to_string(),
                        _ => String::new(),
                    })
                    .collect();
                let saved: Vec<String> = saved_texts(&path)
                    .into_iter()
                    .map(|(_, _, text)| text)
                    .collect();
                assert_eq!(saved, expected_saved, "{about}");
            }
        }
    }

    #[tokio::test]
    async fn a_retry_after_a_failed_last_part_sends_only_that_part_in_the_same_language() {
        let dir = tempfile::tempdir().unwrap();
        let path = long_wav(dir.path(), &[SPEECH; 3]);
        let two_parts_then_a_failure = || {
            vec![
                Ok("First part.".into()),
                Ok("Second part.".into()),
                Err(ApiError::Connection("reset".into())),
            ]
        };

        let failed = transcribe_long(&path, two_parts_then_a_failure(), "Zoon", false).await;
        // Parts saved while the language was detected are not reused once
        // English is chosen, and the other way round.
        let english =
            transcribe_long_in("en", &path, two_parts_then_a_failure(), "Zoon", false).await;
        let retry = transcribe_long_in("en", &path, ok(&["Third part."]), "Zoon", false).await;

        assert!(failed.result.is_err());
        assert!(english.result.is_err());
        assert_eq!(english.sent.len(), 3);
        assert_eq!(
            retry.result.unwrap(),
            "First part. Second part. Third part."
        );
        // The last part's prompt is rebuilt from the saved text before it.
        assert_eq!(
            retry.prompts,
            ["Zoon\nPrevious segment transcript: Second part."]
        );
        // Only the last part's audio is read and uploaded again.
        let audio_bytes = fs::metadata(&path).unwrap().len() - 44;
        assert_eq!(failed.reads.len(), 3);
        assert_eq!(retry.reads, [(2 * part_bytes(), audio_bytes)]);
        assert_eq!(retry.sent.len(), 1);
    }

    #[tokio::test]
    async fn a_refused_wav_part_is_reported_without_sending_it_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = long_wav(dir.path(), &[SPEECH; 3]);

        let run = transcribe_long(
            &path,
            vec![Ok("First part.".into()), Err(bad_request(None))],
            "Zoon",
            false,
        )
        .await;

        assert_eq!(
            run.result.unwrap_err().to_string(),
            "Error code: 400 - Could not process input"
        );
        assert_eq!(run.sent.len(), 2);
        // The part that finished stays saved for a retry.
        assert_eq!(
            saved_texts(&path)
                .into_iter()
                .map(|(_, _, text)| text)
                .collect::<Vec<_>>(),
            ["First part."]
        );
    }

    #[tokio::test]
    async fn a_retry_resumes_parts_saved_with_their_prompts_by_an_older_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = long_wav(dir.path(), &[SPEECH; 3]);
        let failed = transcribe_long(
            &path,
            vec![
                Ok("First part.".into()),
                Ok("Second part.".into()),
                Err(ApiError::Connection("reset".into())),
            ],
            "Zoon",
            false,
        )
        .await;
        // Older versions also saved the prompt each part was sent with.
        let parts_path = path.with_file_name("parts.json");
        let mut saved: Value =
            serde_json::from_str(&fs::read_to_string(&parts_path).unwrap()).unwrap();
        let older_prompts = ["Zoon", "Zoon\nPrevious segment transcript: First part."];
        let parts = saved["parts"].as_array_mut().unwrap();
        assert!(parts.iter().all(|part| part.get("prompt").is_none()));
        for (part, prompt) in parts.iter_mut().zip(older_prompts) {
            part["prompt"] = prompt.into();
        }
        fs::write(&parts_path, saved.to_string()).unwrap();

        let retry = transcribe_long(&path, ok(&["Third part."]), "Zoon", false).await;

        assert!(failed.result.is_err());
        assert_eq!(
            retry.result.unwrap(),
            "First part. Second part. Third part."
        );
        assert_eq!(
            retry.prompts,
            ["Zoon\nPrevious segment transcript: Second part."]
        );
        assert_eq!(retry.sent.len(), 1);
    }

    #[tokio::test]
    async fn a_recording_cut_short_is_reused_on_a_retry() {
        let dir = tempfile::tempdir().unwrap();
        let path = long_wav(dir.path(), &[SPEECH; 3]);
        // The header claims more audio than the file holds, as after a crash
        // mid-recording: the last part ends where the file does.
        let audio_bytes = fs::metadata(&path).unwrap().len() - 44;
        let mut file = File::options().write(true).open(&path).unwrap();
        file.write_all(&crate::recording_store::wav_header(
            (audio_bytes + 24_000) as u32,
            1,
            2,
            24_000,
        ))
        .unwrap();
        drop(file);

        let run = transcribe_long(&path, ok(&["One.", "Two.", "Three."]), "Zoon", false).await;
        let retry = transcribe_long(&path, ok(&[]), "Zoon", false).await;

        assert_eq!(run.result.unwrap(), "One. Two. Three.");
        // The last part's header states the audio the file holds, not the
        // length its own header claims.
        assert!(
            run.wavs
                == [
                    wav_part(&path, 0, part_bytes()),
                    wav_part(&path, part_bytes(), 2 * part_bytes()),
                    wav_part(&path, 2 * part_bytes(), audio_bytes),
                ]
        );
        assert_eq!(
            saved_texts(&path)[2],
            (2 * part_bytes(), audio_bytes, "Three.".into())
        );
        assert_eq!(retry.result.unwrap(), "One. Two. Three.");
        assert!(retry.prompts.is_empty());
        // Every part is reused without reading its audio.
        assert!(retry.reads.is_empty());
    }

    #[tokio::test]
    async fn an_empty_part_that_finished_is_not_sent_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = long_wav(dir.path(), &[SPEECH; 3]);

        let failed = transcribe_long(
            &path,
            vec![
                Ok("First part.".into()),
                Ok(String::new()),
                Err(ApiError::Connection("reset".into())),
            ],
            "Zoon",
            false,
        )
        .await;
        let retry = transcribe_long(&path, ok(&["Third part."]), "Zoon", false).await;

        assert!(failed.result.is_err());
        assert_eq!(retry.result.unwrap(), "First part. Third part.");
        // The prompt quotes the last part that had text.
        assert_eq!(
            retry.prompts,
            ["Zoon\nPrevious segment transcript: First part."]
        );
    }

    #[tokio::test]
    async fn quiet_speech_and_a_short_last_part_are_still_uploaded() {
        let dir = tempfile::tempdir().unwrap();
        let quiet = rules().silent_pcm_peak as i16;
        let path = long_wav(dir.path(), &[SPEECH, quiet]);

        let run = transcribe_long(&path, ok(&["Loud.", "Quiet."]), "", false).await;

        assert_eq!(run.result.unwrap(), "Loud. Quiet.");
        assert_eq!(run.prompts, ["", "Previous segment transcript: Loud."]);
    }

    #[tokio::test]
    async fn a_last_part_too_short_to_send_takes_the_end_of_the_part_before_it() {
        let dir = tempfile::tempdir().unwrap();
        // 50 ms of speech past one full part.
        let audio_bytes = part_bytes() + 2_400;
        let path = dir.path().join("audio.wav");
        let mut file = File::create(&path).unwrap();
        file.write_all(&crate::recording_store::wav_header(
            audio_bytes as u32,
            1,
            2,
            24_000,
        ))
        .unwrap();
        file.set_len(44 + audio_bytes).unwrap();
        for offset in [1_000, audio_bytes - 100] {
            file.seek(SeekFrom::Start(44 + offset)).unwrap();
            file.write_all(&SPEECH.to_le_bytes()).unwrap();
        }
        let min_part_bytes = (rules().min_speech_seconds * 24_000.0).ceil() as u64 * 2;
        let split = audio_bytes - min_part_bytes;

        let run = transcribe_long(&path, ok(&["First.", "Last."]), "", false).await;

        assert_eq!(run.result.unwrap(), "First. Last.");
        assert_eq!(run.reads, [(0, split), (split, audio_bytes)]);
        assert!(run.wavs[0] == wav_part(&path, 0, split));
        assert!(run.wavs[1] == wav_part(&path, split, audio_bytes));
    }

    #[tokio::test]
    async fn changed_settings_or_audio_start_the_parts_afresh() {
        for change in ["prompt", "audio"] {
            let dir = tempfile::tempdir().unwrap();
            let path = long_wav(dir.path(), &[SPEECH; 3]);
            let failed = transcribe_long(
                &path,
                vec![Ok("One.".into()), Ok("Two.".into()), Err(ApiError::Timeout)],
                "Zoon",
                false,
            )
            .await;
            let prompt = if change == "prompt" {
                "Zoon Robotics"
            } else {
                let file = File::options().write(true).open(&path).unwrap();
                let later = fs::metadata(&path).unwrap().modified().unwrap()
                    + std::time::Duration::from_secs(1);
                file.set_modified(later).unwrap();
                "Zoon"
            };

            let retry = transcribe_long(&path, ok(&["Uno.", "Dos.", "Tres."]), prompt, false).await;

            assert!(failed.result.is_err());
            assert_eq!(retry.result.unwrap(), "Uno. Dos. Tres.", "{change}");
            assert_eq!(retry.prompts.len(), 3, "{change}");
        }
    }

    #[tokio::test]
    async fn a_damaged_parts_file_starts_afresh() {
        let dir = tempfile::tempdir().unwrap();
        let path = long_wav(dir.path(), &[SPEECH; 3]);
        fs::write(path.with_file_name("parts.json"), "{not json").unwrap();

        let run = transcribe_long(&path, ok(&["One.", "Two.", "Three."]), "Zoon", false).await;

        assert_eq!(run.result.unwrap(), "One. Two. Three.");
        assert_eq!(run.prompts.len(), 3);
    }

    /// A saved one-second microphone recording.
    fn recording(dir: &Path) -> SavedAudio {
        let audio_path = dir.join("audio.wav");
        let pcm: Vec<u8> = (0..24_000_i32)
            .flat_map(|n| (((n % 50) * 200) as i16).to_le_bytes())
            .collect();
        fs::write(&audio_path, wav_bytes(&pcm, 1, 2, 24_000)).unwrap();
        SavedAudio {
            audio_path,
            mime_type: "audio/wav".into(),
            microphone: true,
            parts_path: Some(dir.join("parts.json")),
        }
    }

    /// The files in `dir`.
    fn files(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    #[tokio::test]
    async fn a_dictation_is_sent_as_one_flac_file_of_the_saved_audio() {
        let dir = tempfile::tempdir().unwrap();
        let recording = recording(dir.path());
        let transcriber = transcriber(FakeApi::transcribing(ok(&["Hello."])));

        let text = transcriber.transcribe_recording(&recording, "Zoon").await;

        assert_eq!(text.unwrap(), "Hello.");
        let sent = lock(&transcriber.api.sent);
        assert_eq!(sent.len(), 1);
        let (mime, prompt, upload) = &sent[0];
        assert_eq!((mime.as_str(), prompt.as_str()), ("audio/flac", "Zoon"));
        let saved = fs::read(&recording.audio_path).unwrap();
        assert_eq!(decoded_pcm(upload.as_ref().unwrap()), saved[44..]);
        // One request: no parts are saved.
        assert_eq!(files(dir.path()), ["audio.wav"]);
    }

    #[tokio::test]
    async fn a_refused_dictation_falls_back_to_the_saved_wav_once() {
        let dir = tempfile::tempdir().unwrap();
        let recording = recording(dir.path());
        let transcriber = transcriber(FakeApi::transcribing(vec![
            Err(bad_request(None)),
            Ok("From WAV.".into()),
        ]));

        let text = transcriber.transcribe_recording(&recording, "Zoon").await;

        assert_eq!(text.unwrap(), "From WAV.");
        let sent = lock(&transcriber.api.sent);
        assert_eq!(
            sent.iter()
                .map(|(mime, _, _)| mime.as_str())
                .collect::<Vec<_>>(),
            ["audio/flac", "audio/wav"]
        );
        assert_eq!(
            *lock(&transcriber.api.wavs),
            [fs::read(&recording.audio_path).unwrap()]
        );
        assert_eq!(files(dir.path()), ["audio.wav"]);
    }

    #[tokio::test]
    async fn other_upload_failures_are_reported_without_a_second_upload() {
        let dir = tempfile::tempdir().unwrap();
        let recording = recording(dir.path());
        let transcriber = transcriber(FakeApi::transcribing(vec![Err(ApiError::Status {
            status: 401,
            code: Some("invalid_api_key".into()),
            param: None,
            message: "Incorrect API key provided".into(),
            retry_after: None,
        })]));

        let error = transcriber
            .transcribe_recording(&recording, "Zoon")
            .await
            .unwrap_err();

        assert_eq!(
            error.to_string(),
            "Error code: 401 - Incorrect API key provided"
        );
        assert_eq!(lock(&transcriber.api.sent).len(), 1);
        assert_eq!(files(dir.path()), ["audio.wav"]);
    }

    #[tokio::test]
    async fn only_microphone_recordings_are_uploaded_as_flac() {
        let dir = tempfile::tempdir().unwrap();
        let imported = SavedAudio {
            microphone: false,
            ..recording(dir.path())
        };
        let transcriber = transcriber(FakeApi::transcribing(ok(&["Imported WAV."])));

        let text = transcriber.transcribe_recording(&imported, "Zoon").await;

        assert_eq!(text.unwrap(), "Imported WAV.");
        assert_eq!(lock(&transcriber.api.sent)[0].0, "audio/wav");
    }

    #[tokio::test]
    async fn compressed_imports_go_straight_to_the_model() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("import.mp3");
        fs::write(&path, b"ID3 mp3 audio").unwrap();
        let transcriber = transcriber(FakeApi::transcribing(ok(&["Imported."])));
        let recording = SavedAudio {
            audio_path: path,
            mime_type: "audio/mpeg".into(),
            microphone: false,
            parts_path: None,
        };

        let text = transcriber.transcribe_recording(&recording, "").await;

        assert_eq!(text.unwrap(), "Imported.");
        assert_eq!(lock(&transcriber.api.sent)[0].0, "audio/mpeg");
    }

    #[tokio::test]
    async fn an_empty_or_missing_file_is_reported_and_never_sent() {
        let dir = tempfile::tempdir().unwrap();
        let recording = recording(dir.path());
        let transcriber = transcriber(FakeApi::default());

        fs::write(&recording.audio_path, b"").unwrap();
        let empty = transcriber.transcribe_recording(&recording, "").await;
        fs::remove_file(&recording.audio_path).unwrap();
        let missing = transcriber.transcribe_recording(&recording, "").await;

        assert_eq!(empty.unwrap_err().to_string(), "No audio bytes provided");
        assert_eq!(missing.unwrap_err().to_string(), "No audio bytes provided");
        assert!(lock(&transcriber.api.sent).is_empty());
    }

    #[test]
    fn errors_show_the_text_users_read() {
        let status = ApiError::Status {
            status: 429,
            code: Some("rate_limit_exceeded".into()),
            param: Some("model".into()),
            message: "Slow down {0}".into(),
            retry_after: None,
        };
        let api_errors = [
            (status, "Error code: 429 - Slow down {0}"),
            (
                ApiError::Connection("reset".into()),
                "Connection error: reset",
            ),
            (ApiError::Timeout, "Request timed out."),
            (ApiError::MissingKey, "Add your OpenAI API key in settings"),
            (
                ApiError::Unexpected("no text".into()),
                "Unexpected answer from OpenAI: no text",
            ),
        ];
        for (error, text) in api_errors {
            assert_eq!(error.to_string(), text);
            assert_eq!(TranscribeError::from(error).to_string(), text);
        }
        let io_error = io::Error::new(io::ErrorKind::NotFound, "no recording");
        assert_eq!(TranscribeError::from(io_error).to_string(), "no recording");
    }

    #[tokio::test]
    async fn only_a_compressed_import_over_the_upload_limit_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let recording = SavedAudio {
            audio_path: dir.path().join("import.mp3"),
            mime_type: "audio/mpeg".into(),
            microphone: false,
            parts_path: Some(dir.path().join("parts.json")),
        };
        let file = File::create(&recording.audio_path).unwrap();
        let transcriber = transcriber(FakeApi::transcribing(ok(&["At the limit."])));

        file.set_len(max_upload_bytes()).unwrap();
        let at_limit = transcriber.transcribe_recording(&recording, "").await;
        file.set_len(max_upload_bytes() + 1).unwrap();
        let over_limit = transcriber.transcribe_recording(&recording, "").await;

        assert_eq!(at_limit.unwrap(), "At the limit.");
        assert_eq!(
            over_limit.unwrap_err().to_string(),
            format!(
                "This compressed audio file is larger than {} MB. \
                 Convert it to a smaller MP3/M4A or split it before importing.",
                max_upload_bytes() / (1 << 20)
            )
        );
        assert_eq!(lock(&transcriber.api.sent).len(), 1);
        assert_eq!(files(dir.path()), ["import.mp3"]);
    }

    #[tokio::test]
    async fn an_x_wav_import_is_sent_whole_until_it_needs_parts() {
        let dir = tempfile::tempdir().unwrap();
        let long = SavedAudio {
            audio_path: long_wav(dir.path(), &[SPEECH; 2]),
            mime_type: "audio/x-wav".into(),
            microphone: false,
            parts_path: Some(dir.path().join("parts.json")),
        };
        let short_dir = tempfile::tempdir().unwrap();
        let short = SavedAudio {
            mime_type: "audio/x-wav".into(),
            microphone: false,
            ..recording(short_dir.path())
        };
        let transcriber = transcriber(FakeApi::transcribing(ok(&["Short.", "One.", "Two."])));

        let short_text = transcriber.transcribe_recording(&short, "").await;
        let long_text = transcriber.transcribe_recording(&long, "").await;

        assert_eq!(short_text.unwrap(), "Short.");
        assert_eq!(long_text.unwrap(), "One. Two.");
        // The whole file keeps its type; parts are WAV files of their own.
        assert_eq!(
            lock(&transcriber.api.sent)
                .iter()
                .map(|(mime, _, _)| mime.as_str())
                .collect::<Vec<_>>(),
            ["audio/x-wav", "audio/wav", "audio/wav"]
        );
        assert_eq!(files(short_dir.path()), ["audio.wav"]);
        assert_eq!(saved_texts(&long.audio_path).len(), 2);
    }

    #[tokio::test]
    async fn polish_asks_for_minimal_reasoning() {
        let api = FakeApi::default();
        lock(&api.responses).push_back(Ok("  Tidied.  ".into()));
        let transcriber = transcriber(api);

        let text = transcriber.polish("um tidied", "").await.unwrap();

        assert_eq!(text, "Tidied.");
        assert_eq!(
            *lock(&transcriber.api.tidied),
            [("um tidied".to_string(), "minimal".to_string())]
        );
    }

    #[tokio::test]
    async fn rejected_minimal_reasoning_retries_once_with_low_and_remembers_it() {
        let api = FakeApi::default();
        lock(&api.responses).extend([
            Err(bad_request(Some("reasoning.effort"))),
            Ok("First.".into()),
            Ok("Second.".into()),
        ]);
        let transcriber = transcriber(api);

        assert_eq!(transcriber.polish("first", "").await.unwrap(), "First.");
        assert_eq!(transcriber.polish("second", "").await.unwrap(), "Second.");

        let efforts: Vec<String> = lock(&transcriber.api.tidied)
            .iter()
            .map(|(_, e)| e.clone())
            .collect();
        assert_eq!(efforts, ["minimal", "low", "low"]);
        assert_eq!(*lock(&transcriber.polish.effort), "low");
    }

    #[tokio::test]
    async fn rejected_low_reasoning_and_other_errors_are_not_retried() {
        let api = FakeApi::default();
        lock(&api.responses).extend([Err(bad_request(Some("reasoning.effort")))]);
        let transcriber = transcriber(api);
        *lock(&transcriber.polish.effort) = "low".into();
        assert!(transcriber.polish("text", "").await.is_err());

        let api = FakeApi::default();
        lock(&api.responses).extend([Err(bad_request(Some("input")))]);
        let transcriber2 = self::transcriber(api);
        assert!(transcriber2.polish("text", "").await.is_err());

        assert_eq!(lock(&transcriber.api.tidied).len(), 1);
        assert_eq!(lock(&transcriber2.api.tidied).len(), 1);
    }

    #[tokio::test]
    async fn a_long_transcript_is_tidied_in_sentence_chunks_kept_in_order() {
        let sentence = format!("{}.", "word ".repeat(600).trim());
        let text = vec![sentence.as_str(); 8].join(" ");
        let chunks = chunk_for_polish(&text);
        let api = FakeApi::default();
        lock(&api.responses).extend((1..=chunks.len()).map(|n| Ok(format!("Chunk {n}."))));
        let transcriber = transcriber(api);

        let tidied = transcriber.polish(&text, "").await.unwrap();

        assert!(chunks.len() > 1);
        assert!(chunks
            .iter()
            .all(|chunk| chunk.chars().count() <= MAX_POLISH_CHUNK_CHARS));
        assert_eq!(chunks.join(" "), text);
        assert_eq!(
            tidied,
            (1..=chunks.len())
                .map(|n| format!("Chunk {n}."))
                .collect::<Vec<_>>()
                .join(" ")
        );
    }

    #[test]
    fn a_custom_prompt_is_added_to_the_tidy_rules() {
        assert_eq!(build_polish_system("  "), POLISH_SYSTEM);
        let system = build_polish_system("Use British spelling.");
        assert!(system.starts_with(POLISH_SYSTEM));
        assert!(system.ends_with("Use British spelling."));
    }

    #[test]
    fn sentences_split_after_their_closing_quotes() {
        assert_eq!(
            split_sentences("He said \"Hi.\" Then left!  Why? ok"),
            ["He said \"Hi.\"", "Then left!", "Why?", "ok"]
        );
        assert_eq!(split_sentences("No end"), ["No end"]);
        assert_eq!(
            split_sentences("She said \u{201c}go.\u{201d} It\u{2019}s \u{2018}fine.\u{2019} Done"),
            [
                "She said \u{201c}go.\u{201d}",
                "It\u{2019}s \u{2018}fine.\u{2019}",
                "Done"
            ]
        );
        assert_eq!(
            split_sentences("(See above.) [Really?]\u{a0}Yes!\u{3000}\nNext"),
            ["(See above.)", "[Really?]", "Yes!", "Next"]
        );
        assert_eq!(
            split_sentences("  v1.2 is out.Really e.g.x  "),
            ["v1.2 is out.Really e.g.x"]
        );
        assert_eq!(split_sentences(" ... "), ["..."]);
    }

    #[test]
    fn up_to_four_short_sentences_are_tidied_unchanged_in_one_chunk() {
        let text = "One.  Two! Three? Four.";
        assert_eq!(chunk_for_polish(text), [text]);
        let five = "One.  Two! Three? Four. Five";
        assert_eq!(chunk_for_polish(five), ["One. Two! Three? Four. Five"]);
        let long_sentence = format!("{}.", "w".repeat(MAX_POLISH_CHUNK_CHARS + 1));
        assert_eq!(
            chunk_for_polish(&format!("{long_sentence} Short.")),
            [long_sentence.as_str(), "Short."]
        );
    }

    #[test]
    fn short_clean_transcripts_are_recognised() {
        for text in [
            "Send me the report by Friday.",
            "  Can you call me back?  ",
            "I like it, thanks!",
            "3 people are coming.",
            "Thanks, see you tomorrow.",
            "Meet me at 3.30 today.",
        ] {
            assert!(is_short_clean_transcript(text), "{text:?} needs no tidying");
        }
        for text in [
            "",
            "send me the report by Friday.",
            "Send me the report by Friday",
            "Um, send me the report.",
            "So we should go.",
            "It works, right?",
            "I want to -- I think we should go.",
            "Send the the report.",
            "Send The the report.",
            "Buy eggs, milk, and bread.",
            "Note: buy eggs.",
            "Put this in capitals please.",
            "New paragraph please.",
            "Like, it works.",
            "First sentence. Second sentence.",
            "One two three four five six seven eight nine ten eleven twelve.",
            "Line one.\nLine two.",
            "Wait... what?",
            "send me the report by friday.",
            "Send me the report. Thanks.",
            "Send it now\nThanks.",
            "Please send me the full quarterly sales report and the budget by Friday.",
            "Uh send me the report.",
            "Send me, you know, the report.",
            "Send me the, like, report.",
            "It is basically done.",
            "Send me the report, right?",
            "I want\u{2014} I think we should go.",
            "Make the next word bold please.",
            "New line thanks for coming.",
            "Buy apples, pears, plums and figs.",
        ] {
            assert!(!is_short_clean_transcript(text), "{text:?} needs tidying");
        }
    }
}
