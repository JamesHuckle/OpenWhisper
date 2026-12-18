//! Dictation sessions: each dictation starts one with the settings saved at
//! that moment, and it ends with one `final` or `error` event. Its transcript
//! or error is saved with its recording before the event is sent, so a page
//! reloaded meanwhile cannot lose it; `saved` says whether that worked.
//!
//! A Standard session is transcribed from the saved recording on disk when
//! the user stops (src/transcriber.rs). A Live session opens a Realtime
//! websocket at once and one task streams the recording's audio to it, in
//! order, while the user speaks (src/realtime.rs). When its Live text cannot be had (the connection
//! could not open or closed, a chunk could not be sent, or finalizing
//! failed), the saved recording is transcribed with the Standard model
//! instead, once, and the log says `using Standard`: the Windows Live smoke
//! test (qa/windows-overlay/realtime-target-smoke.py) fails on that line.
//! Either is tidied before its final event. Live text, warnings and the
//! result reach the window as `worker-session-event` payloads:
//! `{ session_id, event }`.
//!
//! Stopping a session cancels its token: whatever request it is waiting for
//! is dropped at once and it sends no more events. Reloading the window stops
//! the old page's sessions the same way, unless they are already finishing.
//! A session ends once: a stop after its `final` or `error` event fails, and
//! a session stopped first saves and sends no result.

use crate::audio_rules::{
    echoes_prompt, made_of_glossary_entries, no_speech_reason, no_speech_reason_from_counters,
    pcm_is_silent, rules,
};
use crate::log_line;
use crate::models::{default_transcription_model, live_transcription_model, refine_model};
use crate::openai_api::{HttpApi, DEFAULT_BASE_URL};
use crate::realtime::{DeltaHandler, RealtimeStream, FINAL_TIMEOUT};
use crate::recording_store::MICROPHONE_SAMPLE_RATE;
use crate::recordings::LiveAudio;
use crate::settings::AppSettings;
use crate::sync::lock;
use crate::transcriber::{
    is_short_clean_transcript, PolishSettings, SavedAudio, Transcriber,
    DEFAULT_POLISH_REASONING_EFFORT,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// The Tauri event carrying one session update to the window.
pub const SESSION_EVENT: &str = "worker-session-event";

/// A Live session moves to a new Realtime connection after this much audio
/// (25 minutes), before the service's session limit.
pub const LIVE_ROTATE_BYTES: u64 = MICROPHONE_SAMPLE_RATE as u64 * 2 * 25 * 60;
/// A shorter prompt is too common to remove from an error message without
/// mangling it.
const MIN_REDACT_CHARS: usize = 4;
/// How long one Live audio chunk may take to send. A connection whose peer
/// stops reading is closed after this, so later chunks and the stop fail
/// instead of waiting for ever.
const APPEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// What starting a session returns to the window.
#[derive(Debug, serde::Serialize)]
pub struct SessionStart {
    pub session_id: String,
    /// False when Standard was chosen, or the Live connection could not open;
    /// then the saved recording is transcribed when the user stops.
    pub live: bool,
}

enum FinalizeAudio {
    Live {
        /// Sends the audio still queued, then hands back the connection.
        streaming: JoinHandle<Result<LiveStream, String>>,
        /// The same audio, saved, transcribed with Standard transcription
        /// instead when the Live text cannot be had. None when the saved
        /// recording could not be prepared: the Live text then stands alone.
        saved: Option<SavedAudio>,
    },
    /// The saved recording, always transcribed with Standard transcription.
    Saved(SavedAudio),
}

/// Why a session ends without text.
enum NoTranscript {
    /// Its audio held no speech; the reason is logged.
    NoAudio(String),
    Failed(String),
}

pub type EventSink = Arc<dyn Fn(Value) + Send + Sync>;

struct Session {
    id: String,
    prompt: String,
    /// AppSettings::transcription_language.
    language: String,
    refine_enabled: bool,
    refine_prompt: String,
    api_key: String,
    /// Transcribes the saved recording.
    model: String,
    cancel: CancellationToken,
    /// The window's page load that started it (see [`Sessions::stop_left_open`]).
    page: u64,
    /// The recording it transcribes, once it finalizes.
    recording_id: OnceLock<String>,
    state: Mutex<SessionState>,
}

#[derive(Default)]
struct SessionState {
    finalizing: bool,
    /// The task streaming a Live session's audio; None for a Standard one.
    streaming: Option<JoinHandle<Result<LiveStream, String>>>,
}

/// Opens a Live session's connections.
struct LiveConnector {
    base_url: String,
    api_key: String,
    /// AppSettings::transcription_language.
    language: String,
    on_delta: DeltaHandler,
}

impl LiveConnector {
    async fn connect(&self) -> Result<RealtimeStream, String> {
        let model = live_transcription_model();
        RealtimeStream::connect(
            &self.base_url,
            &self.api_key,
            model,
            &self.language,
            self.on_delta.clone(),
        )
        .await
    }
}

/// A Live session's connection and what it was sent: raw 16-bit mono PCM at
/// [`MICROPHONE_SAMPLE_RATE`]. Dropping it closes the connection.
struct LiveStream {
    connector: LiveConnector,
    rotate_bytes: u64,
    connection: RealtimeStream,
    /// Audio sent on the current connection.
    connection_bytes: u64,
    /// The text of earlier connections, in order.
    segments: Vec<String>,
    /// The size of all the audio, and whether it is silent so far, for the
    /// no-speech check at the end. The recording saves the audio, so no copy
    /// is kept here.
    audio_bytes: u64,
    silent: bool,
}

impl LiveStream {
    /// Sends the recording's audio, from its first chunk, until the recording
    /// closes. The first failure ends it: the Live text would miss words.
    async fn send_all(mut self, mut audio: LiveAudio) -> Result<Self, String> {
        while let Some(chunk) = audio.chunks.recv().await {
            self.send(&chunk).await?;
        }
        Ok(self)
    }

    /// Sends one chunk, first moving to a new connection when this one has
    /// had its share of audio.
    async fn send(&mut self, chunk: &[u8]) -> Result<(), String> {
        let bytes = chunk.len() as u64;
        if self.connection_bytes > 0 && self.connection_bytes + bytes > self.rotate_bytes {
            self.finish_connection().await?;
            self.connection = self.connector.connect().await?;
            self.connection_bytes = 0;
        }
        tokio::time::timeout(APPEND_TIMEOUT, self.connection.append(chunk))
            .await
            .map_err(|_| "Realtime audio send timed out")??;
        self.connection_bytes += bytes;
        self.audio_bytes += bytes;
        self.silent = self.silent && pcm_is_silent(chunk);
        Ok(())
    }

    /// Waits for the text of everything sent on the current connection.
    async fn finish_connection(&mut self) -> Result<(), String> {
        let segment = self.connection.finalize(FINAL_TIMEOUT).await?;
        let segment = segment.trim();
        if !segment.is_empty() {
            self.segments.push(segment.to_string());
        }
        Ok(())
    }
}

pub struct Sessions {
    client: reqwest::Client,
    base_url: String,
    polish: PolishSettings,
    live_rotate_bytes: u64,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    emit: EventSink,
    /// How many pages the window has started loading.
    page_loads: Arc<AtomicU64>,
}

fn env_or(name: &str, fallback: &str) -> String {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

fn bad_request(message: &str) -> String {
    format!("bad_request: {message}")
}

fn unknown_session() -> String {
    bad_request("Unknown session_id")
}

/// Removes the user's prompt from an error message before it is shown or
/// logged. Errors can quote the request they came from; the prompt is the
/// user's own words and must not reach notices, logs or bug reports.
fn without_prompt(message: &str, prompt: &str) -> String {
    let prompt = prompt.trim();
    if prompt.chars().count() < MIN_REDACT_CHARS {
        return message.to_string();
    }
    message.replace(prompt, "[redacted]")
}

impl Sessions {
    pub fn new(emit: EventSink, page_loads: Arc<AtomicU64>) -> Result<Self, String> {
        Ok(Self::with_base_url(
            crate::openai_api::new_http_client()?,
            DEFAULT_BASE_URL,
            emit,
            page_loads,
        ))
    }

    /// Sessions that talk to `base_url` instead of OpenAI (tests use a local
    /// stand-in).
    pub fn with_base_url(
        client: reqwest::Client,
        base_url: &str,
        emit: EventSink,
        page_loads: Arc<AtomicU64>,
    ) -> Self {
        Self {
            client,
            base_url: base_url.to_string(),
            polish: PolishSettings {
                model: env_or("OPENWHISPER_POLISH_MODEL", refine_model()),
                effort: Arc::new(Mutex::new(env_or(
                    "OPENWHISPER_POLISH_REASONING",
                    DEFAULT_POLISH_REASONING_EFFORT,
                ))),
            },
            live_rotate_bytes: LIVE_ROTATE_BYTES,
            sessions: Mutex::new(HashMap::new()),
            emit,
            page_loads,
        }
    }

    fn session(&self, session_id: &str) -> Result<Arc<Session>, String> {
        lock(&self.sessions)
            .get(session_id)
            .cloned()
            .ok_or_else(unknown_session)
    }

    fn transcriber_for(&self, session: &Session) -> Transcriber<HttpApi> {
        Transcriber::new(
            HttpApi::new(self.client.clone(), &self.base_url, &session.api_key)
                .with_language(&session.language),
            &session.model,
            self.polish.clone(),
        )
    }

    /// Sends one session update to the window at once.
    fn send(&self, session: &Session, event: Value) {
        (self.emit)(json!({ "session_id": session.id, "event": event }));
    }

    /// Sends an update that does not end the session, unless it stopped.
    fn emit(&self, session: &Session, event: Value) {
        if !session.cancel.is_cancelled() {
            self.send(session, event);
        }
    }

    /// Saves the transcript or error with its recording, then sends it as
    /// the `final` or `error` event, unless a stop or a reload ended the
    /// session first: forgetting it decides which, so only one of them wins.
    /// Its transcript then does not stay in memory either.
    fn end(
        &self,
        session: &Session,
        outcome: Result<String, String>,
        save: impl FnOnce(Result<&str, &str>) -> Result<(), String>,
    ) {
        // Held until the result is saved, so a stop never returns while it is written.
        let mut sessions = lock(&self.sessions);
        if session.cancel.is_cancelled() || sessions.remove(&session.id).is_none() {
            return;
        }
        let saved = save(outcome.as_deref().map(str::trim).map_err(String::as_str))
            .inspect_err(|error| {
                log_line!(
                    "transcriber",
                    "finalize session_id={:?} save failed={error}",
                    session.id
                )
            })
            .is_ok();
        drop(sessions);
        let (kind, text) = match outcome {
            Ok(text) => ("final", text),
            Err(error) => ("error", error),
        };
        self.send(session, json!({ "type": kind, "text": text, "saved": saved }));
    }

    /// Live text goes to the window as it arrives, until the session stops.
    fn delta_handler(&self, session_id: &str, cancel: &CancellationToken) -> DeltaHandler {
        let emit = self.emit.clone();
        let session_id = session_id.to_string();
        let cancel = cancel.clone();
        Arc::new(move |text: String| {
            if !cancel.is_cancelled() {
                emit(json!({
                    "session_id": session_id,
                    "event": { "type": "partial", "text": text },
                }));
            }
        })
    }

    /// Starts a dictation with the settings saved at this moment, so a later
    /// save applies to the next one. `live_audio` is the audio of a recording
    /// made for Live transcription: its session connects at once, so the first
    /// words are heard. When it cannot, or Standard was saved since, the
    /// session is a Standard one and the window keeps recording.
    pub async fn start(
        &self,
        settings: AppSettings,
        live_audio: Option<LiveAudio>,
    ) -> Result<SessionStart, String> {
        let chosen = settings.transcription_model;
        // Never log the key, the prompts or the dictated text.
        log_line!(
            "transcriber",
            "start_session model={chosen} live_audio={} \
             transcription_prompt_chars={} language={:?} refine_enabled={} refine_prompt_chars={}",
            live_audio.is_some(),
            settings.transcription_prompt.chars().count(),
            settings.transcription_language,
            settings.refine_enabled,
            settings.refine_prompt.chars().count()
        );
        let live_chosen = chosen == live_transcription_model();
        let session = Arc::new(Session {
            id: Uuid::new_v4().to_string(),
            prompt: settings.transcription_prompt,
            language: settings.transcription_language,
            refine_enabled: settings.refine_enabled,
            refine_prompt: settings.refine_prompt,
            // Trimmed where it is sent (HttpApi::new, RealtimeStream::connect).
            api_key: settings.openai_api_key,
            // Live transcription hears audio only as it is streamed, so a
            // saved recording uses the Standard model.
            model: if live_chosen {
                default_transcription_model()
            } else {
                chosen
            },
            // Stopping the recording's Live audio also ends its session, so
            // none of the audio queued for it is sent.
            cancel: live_audio
                .as_ref()
                .map_or_else(CancellationToken::new, |audio| audio.stopped.child_token()),
            page: self.page_loads.load(Ordering::SeqCst),
            recording_id: OnceLock::new(),
            state: Mutex::default(),
        });
        // Kept before its Live connection opens, so a reload meanwhile stops it.
        lock(&self.sessions).insert(session.id.clone(), session.clone());
        // The page reloaded while this started, perhaps after its page load
        // stopped the sessions left open.
        let now = self.page_loads.load(Ordering::SeqCst);
        if now != session.page {
            self.stop_left_open(now);
        }
        let streaming = match live_audio {
            Some(audio) if live_chosen => self.start_streaming(&session, audio).await,
            _ => None,
        };
        let started = SessionStart {
            session_id: session.id.clone(),
            live: streaming.is_some(),
        };
        lock(&session.state).streaming = streaming;
        Ok(started)
    }

    /// Opens the session's Live connection and starts streaming the
    /// recording's audio to it. None when it cannot open.
    async fn start_streaming(
        &self,
        session: &Session,
        audio: LiveAudio,
    ) -> Option<JoinHandle<Result<LiveStream, String>>> {
        let connector = LiveConnector {
            base_url: self.base_url.clone(),
            api_key: session.api_key.clone(),
            language: session.language.clone(),
            on_delta: self.delta_handler(&session.id, &session.cancel),
        };
        let connection = match until_cancelled(&session.cancel, connector.connect()).await {
            // The recording was cancelled, or its page reloaded, while this
            // connected: the half-open connection is dropped.
            None => return None,
            Some(Ok(connection)) => connection,
            Some(Err(error)) => {
                log_line!(
                    "transcriber",
                    "live connection failed={error}; using Standard"
                );
                return None;
            }
        };
        if audio.chunks.is_closed() {
            // The recording was cancelled or failed while this connected, so
            // none of its audio is streamed. The window stops the session.
            return None;
        }
        let stream = LiveStream {
            connector,
            rotate_bytes: self.live_rotate_bytes,
            connection,
            connection_bytes: 0,
            segments: Vec::new(),
            audio_bytes: 0,
            silent: true,
        };
        let cancel = session.cancel.clone();
        Some(tokio::spawn(async move {
            // Stopping the session drops the stream, which closes its connection.
            until_cancelled(&cancel, stream.send_all(audio))
                .await
                .unwrap_or_else(|| Err(unknown_session()))
        }))
    }

    /// Stops a session at once: a running transcription is dropped and
    /// sends nothing more. Fails once the session has ended.
    pub fn stop(&self, session_id: &str) -> Result<(), String> {
        let session = lock(&self.sessions)
            .remove(session_id)
            .ok_or_else(unknown_session)?;
        // Cancelled before the state lock, so a finalize preparing its
        // recording under that lock sends nothing once it ends. Taking the
        // lock then waits for that preparation.
        session.cancel.cancel();
        drop(lock(&session.state));
        Ok(())
    }

    /// Stops the sessions that pages before the window's page load `page`
    /// started and had not begun to finish: a reloaded page can never finish
    /// them, so their Live connections close. The newer page's sessions, and
    /// those already finishing, carry on.
    pub fn stop_left_open(&self, page: u64) {
        let older: Vec<Arc<Session>> = lock(&self.sessions)
            .values()
            .filter(|session| session.page < page)
            .cloned()
            .collect();
        for session in older {
            // Decided under the state lock, so a finalize cannot begin between.
            let state = lock(&session.state);
            if state.finalizing {
                continue;
            }
            session.cancel.cancel();
            drop(state);
            lock(&self.sessions).remove(&session.id);
        }
    }

    /// Transcribes and tidies a session's audio. Its result arrives as a
    /// `final` or `error` event before this returns; a stopped session
    /// sends nothing. An older session still transcribing the same recording,
    /// left by a page that reloaded, is stopped first, so it never replaces
    /// this one's result.
    ///
    /// `prepare` marks the saved recording as being transcribed and
    /// describes its audio. It runs only for a session that is neither
    /// stopped nor already finalizing, and [`Self::stop`] waits for it, so a
    /// status saved after stopping is never overwritten. A Standard session
    /// needs the recording, and is kept when it cannot be had. A Live session
    /// without it has only its Live text. `prepare` also closes the
    /// recording, which ends the audio a Live session streams. `save` stores
    /// the transcript or error with the recording before the `final` or
    /// `error` event is sent.
    pub async fn finalize(
        &self,
        session_id: &str,
        recording_id: &str,
        prepare: impl FnOnce() -> Result<SavedAudio, String>,
        save: impl FnOnce(Result<&str, &str>) -> Result<(), String>,
    ) -> Result<(), String> {
        let session = self.session(session_id)?;
        let older: Vec<String> = {
            // Named and looked up under one lock, so two never stop each other.
            let sessions = lock(&self.sessions);
            let _ = session.recording_id.set(recording_id.to_string());
            sessions
                .values()
                .filter(|other| {
                    other.id != session.id && other.recording_id == session.recording_id
                })
                .map(|other| other.id.clone())
                .collect()
        };
        for id in older {
            // Fails when it has just ended, its result saved.
            let _ = self.stop(&id);
        }
        let audio = {
            let mut state = lock(&session.state);
            if state.finalizing {
                return Err(bad_request("Session is already finalizing"));
            }
            if session.cancel.is_cancelled() {
                Self::log_cancelled(&session);
                return Ok(());
            }
            let saved = prepare();
            let audio = match state.streaming.take() {
                Some(streaming) => FinalizeAudio::Live {
                    streaming,
                    saved: saved
                        .inspect_err(|error| {
                            log_line!(
                                "transcriber",
                                "saved recording unavailable for Standard error={error}"
                            )
                        })
                        .ok(),
                },
                None => FinalizeAudio::Saved(saved?),
            };
            state.finalizing = true;
            audio
        };
        // Its final or error event has forgotten the session, or a stop has.
        let finished =
            until_cancelled(&session.cancel, self.run_finalize(&session, audio, save)).await;
        if finished.is_none() {
            Self::log_cancelled(&session);
        }
        Ok(())
    }

    fn log_cancelled(session: &Session) {
        log_line!(
            "transcriber",
            "finalize session_id={:?} cancelled",
            session.id
        );
    }

    async fn run_finalize(
        &self,
        session: &Session,
        audio: FinalizeAudio,
        save: impl FnOnce(Result<&str, &str>) -> Result<(), String>,
    ) {
        let outcome = self.transcript_or_error(session, audio).await;
        self.end(session, outcome, save);
    }

    /// The session's tidied transcript, or the error to show instead.
    async fn transcript_or_error(
        &self,
        session: &Session,
        audio: FinalizeAudio,
    ) -> Result<String, String> {
        let mut text = match self.transcribe(session, audio).await {
            Ok(text) => text,
            Err(NoTranscript::NoAudio(reason)) => return Err(Self::no_audio(session, &reason)),
            Err(NoTranscript::Failed(error)) => {
                let message = without_prompt(&error, &session.prompt);
                let message = message.trim();
                return Err(if message.is_empty() {
                    "Transcription failed".into()
                } else {
                    message.into()
                });
            }
        };

        if text.trim().is_empty() {
            return Err(Self::no_audio(session, "empty_transcript"));
        }
        if echoes_prompt(&text, &session.prompt) || made_of_glossary_entries(&text, &session.prompt)
        {
            return Err(Self::no_audio(session, "prompt_echo"));
        }

        // A short clean transcript is pasted at once: the default tidy pass
        // would not change it. A custom prompt can ask for any change, so it
        // always runs.
        let skip_short_clean = session.refine_enabled
            && session.refine_prompt.trim().is_empty()
            && is_short_clean_transcript(&text);
        if session.refine_enabled && !skip_short_clean {
            log_line!(
                "transcriber",
                "refine begin session_id={:?} text_chars={} custom_prompt_chars={}",
                session.id,
                text.chars().count(),
                session.refine_prompt.chars().count()
            );
            let polished = self
                .transcriber_for(session)
                .polish(&text, &session.refine_prompt)
                .await;
            match polished {
                Ok(tidied) => {
                    text = tidied;
                    log_line!(
                        "transcriber",
                        "refine done session_id={:?} text_chars={}",
                        session.id,
                        text.chars().count()
                    );
                }
                Err(error) => {
                    // The error text can quote the transcript or custom
                    // prompt that was sent, so only its type and codes are
                    // reported.
                    let error = error.describe();
                    log_line!(
                        "transcriber",
                        "refine failed session_id={:?} error={error}",
                        session.id
                    );
                    self.emit(
                        session,
                        json!({
                            "type": "warning",
                            "text": format!("Refinement failed; using the raw transcript ({error})"),
                        }),
                    );
                }
            }
        } else {
            log_line!(
                "transcriber",
                "refine skipped session_id={:?} reason={}",
                session.id,
                if skip_short_clean {
                    "short_clean"
                } else {
                    "disabled"
                }
            );
        }

        Ok(text)
    }

    /// The session's text: the Live text, or the saved recording's when it
    /// was given one, or the Live text cannot be had.
    async fn transcribe(
        &self,
        session: &Session,
        audio: FinalizeAudio,
    ) -> Result<String, NoTranscript> {
        let (streaming, saved) = match audio {
            FinalizeAudio::Saved(saved) => return self.transcribe_saved(session, &saved).await,
            FinalizeAudio::Live { streaming, saved } => (streaming, saved),
        };
        let sent = streaming
            .await
            .unwrap_or_else(|error| Err(error.to_string()));
        let mut stream = match sent {
            Ok(stream) => stream,
            Err(error) => {
                // The Live text would miss words, so it is never pasted.
                let error = without_prompt(&error, &session.prompt);
                log_line!(
                    "transcriber",
                    "finalize session_id={:?} live audio was not all sent={error}",
                    session.id
                );
                let Some(saved) = &saved else {
                    return Err(NoTranscript::Failed("Live audio could not be sent".into()));
                };
                log_line!(
                    "transcriber",
                    "finalize session_id={:?} using Standard",
                    session.id
                );
                return self.transcribe_saved(session, saved).await;
            }
        };
        if stream.audio_bytes == 0 {
            return Err(NoTranscript::NoAudio("no_bytes".into()));
        }
        if stream.segments.is_empty() {
            if let Some(reason) = no_speech_reason_from_counters(
                stream.audio_bytes,
                stream.silent,
                MICROPHONE_SAMPLE_RATE,
            ) {
                return Err(NoTranscript::NoAudio(reason));
            }
        }
        let live = stream
            .finish_connection()
            .await
            .map(|()| stream.segments.join(" "));
        drop(stream);
        match (live, saved) {
            (Err(error), Some(saved)) => {
                let error = without_prompt(&error, &session.prompt);
                log_line!(
                    "transcriber",
                    "finalize session_id={:?} live failed={error}; using Standard",
                    session.id
                );
                self.transcribe_saved(session, &saved).await
            }
            (live, _) => live.map_err(NoTranscript::Failed),
        }
    }

    async fn transcribe_saved(
        &self,
        session: &Session,
        saved: &SavedAudio,
    ) -> Result<String, NoTranscript> {
        let size = std::fs::metadata(&saved.audio_path)
            .map(|m| m.len())
            .unwrap_or(0);
        if size == 0 {
            return Err(NoTranscript::NoAudio("no_bytes".into()));
        }
        if let Some(reason) = no_speech_reason(&saved.audio_path, &saved.mime_type) {
            return Err(NoTranscript::NoAudio(reason));
        }
        self.transcriber_for(session)
            .transcribe_recording(saved, &session.prompt)
            .await
            .map_err(|error| NoTranscript::Failed(error.to_string()))
    }

    /// Logs why the session heard no speech; returns the error to show.
    fn no_audio(session: &Session, reason: &str) -> String {
        log_line!(
            "transcriber",
            "finalize session_id={:?} no_audio={reason}",
            session.id
        );
        rules().no_audio_message.clone()
    }
}

/// Runs `work` until it finishes (Some) or the session stops (None).
async fn until_cancelled<T>(
    cancel: &CancellationToken,
    work: impl Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => None,
        result = work => Some(result),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_rules::max_upload_bytes;
    use crate::openai_api::new_http_client;
    use crate::openai_api::test_server::{Reply, TestServer};
    use crate::realtime::test_server::{completed, delta, failed, RealtimeServer, Script};
    use crate::recording_store::wav_header;
    use crate::recordings::{
        append_audio, begin_recording, begin_transcription, stop_live_audio, take_live_audio,
    };
    use crate::wav_file::wav_bytes;
    use base64::Engine;
    use std::io::{Seek, SeekFrom, Write};
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU64;
    use std::time::{Duration, Instant};
    use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

    const PROMPT: &str = "Glossary: OpenWhisper, Tauri, Kotlin";
    const DICTATED: &str = "My bank PIN is four four seven one, please remind me at noon.";

    struct Harness {
        sessions: Arc<Sessions>,
        events: Arc<Mutex<Vec<Value>>>,
        /// The transcripts and errors saved with their recordings, in order.
        saved: Arc<Mutex<Vec<Result<String, String>>>>,
        dir: PathBuf,
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn harness(base_url: &str) -> Harness {
        let events: Arc<Mutex<Vec<Value>>> = Arc::default();
        let sink = events.clone();
        let sessions = Sessions::with_base_url(
            new_http_client().unwrap(),
            base_url,
            Arc::new(move |event| sink.lock().unwrap().push(event)),
            Arc::default(),
        );
        let dir = std::env::temp_dir().join(format!("openwhisper-sessions-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Harness {
            sessions: Arc::new(sessions),
            events,
            saved: Arc::default(),
            dir,
        }
    }

    impl Harness {
        /// The (type, text, is last) of every event so far.
        fn events(&self) -> Vec<(String, String, bool)> {
            self.events
                .lock()
                .unwrap()
                .iter()
                .map(|event| {
                    (
                        event["event"]["type"].as_str().unwrap().to_string(),
                        event["event"]["text"].as_str().unwrap_or("").to_string(),
                        matches!(event["event"]["type"].as_str(), Some("final" | "error")),
                    )
                })
                .collect()
        }

        /// Saves a session's transcript or error in `saved`, and checks that
        /// its final or error event is not sent yet.
        fn save(&self) -> impl FnOnce(Result<&str, &str>) -> Result<(), String> + Send + 'static {
            let (saved, events) = (self.saved.clone(), self.events.clone());
            move |outcome| {
                let ended = |event: &&Value| {
                    matches!(event["event"]["type"].as_str(), Some("final" | "error"))
                };
                let mut saved = saved.lock().unwrap();
                assert_eq!(events.lock().unwrap().iter().filter(ended).count(), saved.len());
                saved.push(outcome.map(str::to_string).map_err(str::to_string));
                Ok(())
            }
        }

        fn last(&self) -> (String, String, bool) {
            self.events().pop().expect("an event")
        }

        async fn start(&self, model: &str, refine_enabled: bool, refine_prompt: &str) -> String {
            self.sessions
                .start(
                    AppSettings {
                        openai_api_key: "sk-test".into(),
                        transcription_model: model.into(),
                        transcription_prompt: PROMPT.into(),
                        refine_enabled,
                        refine_prompt: refine_prompt.into(),
                        ..AppSettings::default()
                    },
                    None,
                )
                .await
                .unwrap()
                .session_id
        }

        /// A Live session and the sender of its recording's audio; dropping
        /// the sender closes the recording.
        async fn start_live(&self) -> (String, UnboundedSender<Vec<u8>>) {
            let (audio, live_audio) = live_audio();
            let started = self
                .sessions
                .start(live_settings(), Some(live_audio))
                .await
                .unwrap();
            assert!(started.live);
            (started.session_id, audio)
        }

        /// A Live session that connects to the Realtime stand-in; its saved
        /// file then goes to `server`.
        async fn live_session(
            &mut self,
            server: &TestServer,
        ) -> (String, UnboundedSender<Vec<u8>>) {
            let session = self.start_live().await;
            Arc::get_mut(&mut self.sessions).unwrap().base_url = server.base_url.clone();
            session
        }

        /// A saved 24 kHz 16-bit recording of `seconds` of tone at `amplitude`.
        fn wav(&self, seconds: f64, amplitude: i16) -> PathBuf {
            let path = self.dir.join(format!("{}.wav", Uuid::new_v4()));
            std::fs::write(&path, wav_bytes(&tone(seconds, amplitude), 1, 2, 24_000)).unwrap();
            path
        }

        async fn finalize_saved(&self, session_id: &str, path: PathBuf) {
            self.sessions
                .finalize(session_id, "recording", || Ok(saved_wav(path)), self.save())
                .await
                .unwrap()
        }

        /// A whole Standard dictation of one second of speech.
        async fn dictate(&self, refine_enabled: bool, refine_prompt: &str) {
            let id = self
                .start("gpt-transcribe", refine_enabled, refine_prompt)
                .await;
            let path = self.wav(1.0, 6_000);
            self.finalize_saved(&id, path).await
        }
    }

    /// Where a Live connection's session.update names the spoken language.
    const LANGUAGES: &str = "/session/audio/input/transcription/languages";

    fn live_settings() -> AppSettings {
        AppSettings {
            openai_api_key: "sk-test".into(),
            transcription_model: "gpt-live-transcribe".into(),
            transcription_prompt: PROMPT.into(),
            refine_enabled: false,
            ..AppSettings::default()
        }
    }

    /// A recording's Live audio and the sender of its chunks.
    fn live_audio() -> (UnboundedSender<Vec<u8>>, LiveAudio) {
        let (audio, chunks) = unbounded_channel();
        let stopped = CancellationToken::new();
        (audio, LiveAudio { chunks, stopped })
    }

    /// Sends audio until the session takes no more, as its connection closed.
    async fn lose_live_audio(audio: UnboundedSender<Vec<u8>>, amplitude: i16) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while audio.send(tone(0.5, amplitude)).is_ok() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the connection stayed open");
    }

    /// Waits until the app closes its first Live connection.
    async fn wait_until_closed(server: &RealtimeServer) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !server
                .connections
                .lock()
                .unwrap()
                .first()
                .is_some_and(|first| first.closed)
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the Live connection stayed open");
    }

    fn close_on_audio() -> Script {
        Script {
            close_on_audio: true,
            on_commit: vec![completed("Only part of it.")],
            ..Script::default()
        }
    }

    /// The first Live connection was sent its commit.
    fn committed(server: &RealtimeServer) -> bool {
        server.event_types().first().is_some_and(|events| {
            events
                .iter()
                .any(|kind| kind == "input_audio_buffer.commit")
        })
    }

    fn saved_wav(path: PathBuf) -> SavedAudio {
        SavedAudio {
            audio_path: path,
            mime_type: "audio/wav".into(),
            microphone: false,
            parts_path: None,
        }
    }

    /// Waits until `server` has received `count` requests; fails if they never come.
    async fn wait_for_requests(server: &TestServer, count: usize) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while server.received().len() < count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the request was not sent");
    }

    fn tone(seconds: f64, amplitude: i16) -> Vec<u8> {
        let samples = (seconds * 24_000.0) as usize;
        (0..samples)
            .flat_map(|n| {
                let value = if n % 48 < 24 { amplitude } else { -amplitude };
                value.to_le_bytes()
            })
            .collect()
    }

    #[tokio::test]
    async fn a_dictation_is_transcribed_tidied_and_ends_with_its_final_event() {
        let server = TestServer::start(vec![
            Reply::transcript(DICTATED),
            Reply::response("My bank PIN is 4471. Please remind me at noon."),
        ])
        .await;
        let h = harness(&server.base_url);

        h.dictate(true, "").await;

        assert_eq!(
            h.events(),
            [(
                "final".into(),
                "My bank PIN is 4471. Please remind me at noon.".into(),
                true
            )]
        );
        // Saved with its recording before it was sent.
        assert_eq!(
            *h.saved.lock().unwrap(),
            [Ok("My bank PIN is 4471. Please remind me at noon.".into())]
        );
        assert_eq!(h.events.lock().unwrap()[0]["event"]["saved"], true);
        let received = server.received();
        assert_eq!(received[0].field("prompt").as_deref(), Some(PROMPT));
        assert_eq!(received[0].authorization, "Bearer sk-test");
        let id = h.events.lock().unwrap()[0]["session_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            h.sessions.stop(&id).is_err(),
            "a finished session is forgotten"
        );
    }

    #[tokio::test]
    async fn short_clean_transcripts_are_pasted_without_a_tidy_call() {
        let server =
            TestServer::start(vec![Reply::transcript("Send me the report by Friday.")]).await;
        let h = harness(&server.base_url);

        h.dictate(true, "").await;

        assert_eq!(
            h.last(),
            ("final".into(), "Send me the report by Friday.".into(), true)
        );
        assert_eq!(server.received().len(), 1);
    }

    #[tokio::test]
    async fn a_custom_refine_prompt_always_gets_the_tidy_call() {
        let server = TestServer::start(vec![
            Reply::transcript("Send me the report by Friday."),
            Reply::response("SEND ME THE REPORT BY FRIDAY."),
        ])
        .await;
        let h = harness(&server.base_url);

        h.dictate(true, "Use capitals.").await;

        assert_eq!(h.last().1, "SEND ME THE REPORT BY FRIDAY.");
        let tidy = server.received()[1].json();
        assert!(tidy["input"][0]["content"]
            .as_str()
            .unwrap()
            .ends_with("Use capitals."));
    }

    #[tokio::test]
    async fn refine_disabled_pastes_the_raw_transcript() {
        let server = TestServer::start(vec![Reply::transcript("um so yeah")]).await;
        let h = harness(&server.base_url);

        h.dictate(false, "").await;

        assert_eq!(h.events(), [("final".into(), "um so yeah".into(), true)]);
    }

    #[tokio::test]
    async fn failed_refinement_keeps_the_transcript_out_of_the_notice() {
        let server = TestServer::start(vec![
            Reply::transcript(DICTATED),
            Reply::error(
                400,
                &format!("Could not process input: {DICTATED}"),
                "invalid_input",
                None,
            ),
        ])
        .await;
        let h = harness(&server.base_url);

        h.dictate(true, "").await;

        assert_eq!(
            h.events(),
            [
                (
                    "warning".into(),
                    "Refinement failed; using the raw transcript (BadRequestError status=400 code=invalid_input)".into(),
                    false
                ),
                ("final".into(), DICTATED.into(), true),
            ]
        );
    }

    #[tokio::test]
    async fn a_failed_transcription_notice_leaves_out_the_vocabulary_prompt() {
        let server = TestServer::start(vec![Reply::error(
            400,
            &format!("Prompt rejected: {PROMPT}"),
            "invalid_prompt",
            None,
        )])
        .await;
        let h = harness(&server.base_url);

        h.dictate(true, "").await;

        let (kind, text, done) = h.last();
        assert_eq!(kind, "error");
        assert!(done);
        assert_eq!(text, "Error code: 400 - Prompt rejected: [redacted]");
    }

    #[tokio::test]
    async fn quick_taps_silence_and_empty_files_report_no_audio_without_sending() {
        let server = TestServer::start(vec![]).await;
        let h = harness(&server.base_url);
        let empty = h.dir.join("empty.wav");
        std::fs::write(&empty, b"").unwrap();
        let no_audio = rules().no_audio_message.clone();

        for path in [h.wav(0.1, 6_000), h.wav(1.0, 0), empty] {
            let id = h.start("gpt-transcribe", true, "").await;
            h.finalize_saved(&id, path).await;
            assert_eq!(h.last(), ("error".into(), no_audio.clone(), true));
        }
        // Each ends with its no-audio error alone: no text reaches the window.
        assert_eq!(h.events(), vec![("error".into(), no_audio, true); 3]);
        assert!(server.received().is_empty());
    }

    #[tokio::test]
    async fn the_chosen_language_is_sent_with_the_glossary_and_auto_sends_none() {
        let server =
            TestServer::start(vec![Reply::transcript("One."), Reply::transcript("Two.")]).await;
        let h = harness(&server.base_url);
        for language in ["en", ""] {
            let id = h
                .sessions
                .start(
                    AppSettings {
                        openai_api_key: "sk-test".into(),
                        transcription_model: "gpt-transcribe".into(),
                        transcription_prompt: PROMPT.into(),
                        transcription_language: language.into(),
                        refine_enabled: false,
                        ..AppSettings::default()
                    },
                    None,
                )
                .await
                .unwrap()
                .session_id;
            h.finalize_saved(&id, h.wav(1.0, 6_000)).await;
        }
        let sent = server.received();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].field("language").as_deref(), Some("en"));
        assert_eq!(sent[0].field("prompt").as_deref(), Some(PROMPT));
        assert_eq!(sent[1].field("language"), None);
    }

    #[tokio::test]
    async fn a_dictionary_echo_is_not_pasted_but_real_speech_is() {
        let server = TestServer::start(vec![
            Reply::transcript("OpenWhisper, Tauri, Kotlin."),
            Reply::transcript("Kotlin."),
            Reply::transcript("Tauri, OpenWhisper."),
            Reply::transcript("Rewrite it in Kotlin."),
        ])
        .await;
        let h = harness(&server.base_url);
        let no_audio = ("error".into(), rules().no_audio_message.clone(), true);

        for _ in 0..3 {
            h.dictate(true, "").await;
            assert_eq!(h.last(), no_audio);
        }
        h.dictate(true, "").await;
        assert_eq!(
            h.last(),
            ("final".into(), "Rewrite it in Kotlin.".into(), true)
        );
        // One request a dictation: nothing is sent twice.
        assert_eq!(server.received().len(), 4);
    }

    #[tokio::test]
    async fn long_recordings_send_only_their_final_text_to_the_window() {
        // Every part of a long recording is checked by src/transcriber.rs;
        // here the parts reach the window only as the final text.
        let server =
            TestServer::start(vec![Reply::transcript("One."), Reply::transcript("Two.")]).await;
        let h = harness(&server.base_url);
        let id = h.start("gpt-transcribe", false, "").await;
        // A saved WAV too large for one request, with speech at the start
        // of each part. Sparse, so it costs no disk space.
        let path = h.dir.join("long.wav");
        let pcm_bytes = max_upload_bytes() + 48_000;
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(&wav_header(pcm_bytes as u32, 1, 2, 24_000))
            .unwrap();
        file.set_len(44 + pcm_bytes).unwrap();
        for offset in [0, pcm_bytes - 48_000] {
            file.seek(SeekFrom::Start(44 + offset)).unwrap();
            file.write_all(&tone(1.0, 6_000)).unwrap();
        }
        drop(file);

        let prepare = || {
            Ok(SavedAudio {
                audio_path: path,
                mime_type: "audio/wav".into(),
                microphone: false,
                parts_path: Some(h.dir.join("parts.json")),
            })
        };
        h.sessions
            .finalize(&id, "recording", prepare, h.save())
            .await
            .unwrap();

        assert_eq!(h.events(), [("final".into(), "One. Two.".into(), true)]);
        assert!(h.dir.join("parts.json").exists());
    }

    #[tokio::test]
    async fn cancel_answers_while_a_long_transcription_is_still_running() {
        let server = server_that_answers_too_late().await;
        let h = harness(&server.base_url);
        let id = h.start("gpt-transcribe", true, "").await;
        let path = h.wav(1.0, 6_000);
        let sessions = h.sessions.clone();
        let finalize_id = id.clone();
        let save = h.save();
        let running = tokio::spawn(async move {
            sessions
                .finalize(&finalize_id, "recording", || Ok(saved_wav(path)), save)
                .await
        });
        wait_for_requests(&server, 1).await;

        let started = Instant::now();
        h.sessions.stop(&id).unwrap();
        running.await.unwrap().unwrap();

        // The finalize returned without waiting for the 20-second reply, and
        // sent no event.
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(h.events().is_empty());
        assert_eq!(
            h.sessions.stop(&id).unwrap_err(),
            "bad_request: Unknown session_id"
        );
    }

    /// While a session's saved recording is transcribed, and once it is
    /// stopped, another finalize is refused before it touches the recording.
    async fn a_refused_finalize_never_touches_its_recording(
        h: Harness,
        id: String,
        server: TestServer,
    ) {
        let path = h.wav(1.0, 6_000);
        let sessions = h.sessions.clone();
        let finalize_id = id.clone();
        let save = h.save();
        let running = tokio::spawn(async move {
            sessions
                .finalize(&finalize_id, "recording", || Ok(saved_wav(path)), save)
                .await
        });
        wait_for_requests(&server, 1).await;
        let touched = || panic!("the recording was touched");

        assert_eq!(
            h.sessions
                .finalize(&id, "recording", touched, h.save())
                .await
                .unwrap_err(),
            "bad_request: Session is already finalizing"
        );
        h.sessions.stop(&id).unwrap();
        assert_eq!(
            h.sessions
                .finalize(&id, "recording", touched, h.save())
                .await
                .unwrap_err(),
            "bad_request: Unknown session_id"
        );
        running.await.unwrap().unwrap();
        assert!(h.events().is_empty());
    }

    async fn server_that_answers_too_late() -> TestServer {
        TestServer::start(vec![
            Reply::transcript("Too late.").after(Duration::from_secs(20))
        ])
        .await
    }

    #[tokio::test]
    async fn a_refused_standard_finalize_never_touches_its_recording() {
        let server = server_that_answers_too_late().await;
        let h = harness(&server.base_url);
        let id = h.start("gpt-transcribe", true, "").await;
        a_refused_finalize_never_touches_its_recording(h, id, server).await;
    }

    #[tokio::test]
    async fn a_refused_live_finalize_never_touches_its_recording() {
        let realtime = RealtimeServer::start(vec![Script::default()]).await;
        let server = server_that_answers_too_late().await;
        let mut h = harness(&realtime.base_url);
        let (id, audio) = h.live_session(&server).await;
        // The connection closes without a transcript, so the file is sent.
        audio.send(tone(0.5, 6_000)).unwrap();
        drop(audio);
        a_refused_finalize_never_touches_its_recording(h, id, server).await;
    }

    #[tokio::test]
    async fn stop_waits_for_a_finalize_to_prepare_its_recording() {
        let server = TestServer::start(vec![Reply::transcript("Too late.")]).await;
        let h = harness(&server.base_url);
        let id = h.start("gpt-transcribe", true, "").await;
        let session = h.sessions.session(&id).unwrap();
        let path = h.wav(1.0, 6_000);
        // The recording's saved status, and the stop that then cancels it.
        let status = Arc::new(Mutex::new(""));
        let (sessions, cancelled, stop_id) = (h.sessions.clone(), status.clone(), id.clone());
        let mut stopping = None;

        h.sessions
            .finalize(
                &id,
                "recording",
                || {
                    stopping = Some(std::thread::spawn(move || {
                        sessions.stop(&stop_id).unwrap();
                        *lock(&cancelled) = "cancelled";
                    }));
                    // The stop cancels at once, so nothing is sent once this
                    // preparation ends.
                    let started = Instant::now();
                    while !session.cancel.is_cancelled()
                        && started.elapsed() < Duration::from_secs(2)
                    {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    assert!(session.cancel.is_cancelled());
                    *lock(&status) = "transcribing";
                    Ok(saved_wav(path))
                },
                h.save(),
            )
            .await
            .unwrap();

        stopping.unwrap().join().unwrap();
        assert_eq!(*lock(&status), "cancelled");
        // The stop began during preparation, so the recording is never sent.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(server.received().is_empty());
        assert!(h.events().is_empty());
    }

    #[tokio::test]
    async fn a_session_whose_recording_cannot_be_prepared_is_kept() {
        let h = harness("http://127.0.0.1:9/v1");
        let id = h.start("gpt-transcribe", true, "").await;

        let refused = h
            .sessions
            .finalize(&id, "recording", || Err("unreadable".into()), h.save())
            .await;

        assert_eq!(refused.unwrap_err(), "unreadable");
        assert!(h.events().is_empty());
        h.sessions.stop(&id).unwrap();
    }

    #[tokio::test]
    async fn live_text_stands_alone_when_its_recording_cannot_be_prepared() {
        for (audio_lost, ending) in [
            (false, ("final", "Hello world.")),
            (true, ("error", "Live audio could not be sent")),
        ] {
            let server = RealtimeServer::start(vec![Script {
                on_commit: vec![completed("Hello world.")],
                close_on_audio: audio_lost,
                ..Script::default()
            }])
            .await;
            let h = harness(&server.base_url);
            let (id, audio) = h.start_live().await;
            if audio_lost {
                lose_live_audio(audio, 6_000).await;
            } else {
                audio.send(tone(0.5, 6_000)).unwrap();
                drop(audio);
            }

            h.sessions
                .finalize(&id, "recording", || Err("unreadable".into()), h.save())
                .await
                .unwrap();

            assert_eq!(h.events(), [(ending.0.into(), ending.1.into(), true)]);
        }
    }

    #[tokio::test]
    async fn cancel_after_transcription_skips_tidying() {
        let server = TestServer::start(vec![
            Reply::transcript(DICTATED),
            Reply::response("Too late.").after(Duration::from_secs(20)),
        ])
        .await;
        let h = harness(&server.base_url);
        let id = h.start("gpt-transcribe", true, "").await;
        let path = h.wav(1.0, 6_000);
        let sessions = h.sessions.clone();
        let finalize_id = id.clone();
        let save = h.save();
        let running = tokio::spawn(async move {
            sessions
                .finalize(&finalize_id, "recording", || Ok(saved_wav(path)), save)
                .await
        });
        wait_for_requests(&server, 2).await;

        h.sessions.stop(&id).unwrap();

        running.await.unwrap().unwrap();
        assert!(h.events().is_empty());
        assert!(h.saved.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_reload_while_a_session_finishes_still_saves_and_sends_its_result() {
        let refused = Reply::error(400, "Audio too short", "invalid_value", None);
        for (reply, outcome, ending) in [
            (Reply::transcript(DICTATED), DICTATED, "final"),
            (refused, "Error code: 400 - Audio too short", "error"),
        ] {
            let server = TestServer::start(vec![reply.after(Duration::from_millis(300))]).await;
            let h = harness(&server.base_url);
            let id = h.start("gpt-transcribe", false, "").await;
            let path = h.wav(1.0, 6_000);
            let sessions = h.sessions.clone();
            let finalize_id = id.clone();
            let save = h.save();
            let running = tokio::spawn(async move {
                sessions
                    .finalize(&finalize_id, "recording", || Ok(saved_wav(path)), save)
                    .await
            });
            wait_for_requests(&server, 1).await;

            h.sessions.page_loads.fetch_add(1, Ordering::SeqCst);
            h.sessions.stop_left_open(1);
            running.await.unwrap().unwrap();

            let saved = h.saved.lock().unwrap()[0].clone();
            assert_eq!(saved.unwrap_or_else(|error| error), outcome);
            assert_eq!(h.events(), [(ending.into(), outcome.into(), true)]);
            assert_eq!(h.events.lock().unwrap()[0]["event"]["saved"], true);
        }
    }

    #[tokio::test]
    async fn a_retry_stops_the_session_a_reload_left_transcribing_its_recording() {
        // Bug: the older session saved its result over the retry's.
        let server = TestServer::start(vec![
            Reply::transcript("Older text.").after(Duration::from_millis(300)),
            Reply::transcript("Retried text."),
        ])
        .await;
        let h = harness(&server.base_url);
        let older = h.start("gpt-transcribe", false, "").await;
        let (sessions, path, save) = (h.sessions.clone(), h.wav(1.0, 6_000), h.save());
        let running = tokio::spawn(async move {
            sessions
                .finalize(&older, "recording", || Ok(saved_wav(path)), save)
                .await
        });
        wait_for_requests(&server, 1).await;

        let retry = h.start("gpt-transcribe", false, "").await;
        h.finalize_saved(&retry, h.wav(1.0, 6_000)).await;
        running.await.unwrap().unwrap();

        assert_eq!(*h.saved.lock().unwrap(), [Ok("Retried text.".into())]);
        assert_eq!(h.events(), [("final".into(), "Retried text.".into(), true)]);
    }

    #[tokio::test]
    async fn a_transcript_that_could_not_be_saved_is_still_sent() {
        let server = TestServer::start(vec![Reply::transcript(DICTATED)]).await;
        let h = harness(&server.base_url);
        let id = h.start("gpt-transcribe", false, "").await;
        let path = h.wav(1.0, 6_000);

        h.sessions
            .finalize(
                &id,
                "recording",
                || Ok(saved_wav(path)),
                |_| Err("Disk full".into()),
            )
            .await
            .unwrap();

        let event = &h.events.lock().unwrap()[0]["event"];
        assert_eq!(
            (&event["text"], &event["saved"]),
            (&json!(DICTATED), &json!(false))
        );
    }

    #[tokio::test]
    async fn a_failed_session_is_forgotten() {
        // A server error is tried three times before the dictation fails.
        let boom = Reply::error(500, "boom", "server_error", None);
        let server = TestServer::start(vec![boom.clone(), boom.clone(), boom]).await;
        let h = harness(&server.base_url);
        let id = h.start("gpt-transcribe", true, "").await;
        let path = h.wav(1.0, 6_000);

        h.finalize_saved(&id, path).await;

        assert_eq!(
            h.last(),
            ("error".into(), "Error code: 500 - boom".into(), true)
        );
        assert_eq!(
            h.sessions.stop(&id).unwrap_err(),
            "bad_request: Unknown session_id"
        );
        assert_eq!(
            h.sessions
                .finalize(&id, "recording", || unreachable!(), h.save())
                .await
                .unwrap_err(),
            "bad_request: Unknown session_id"
        );
    }

    #[tokio::test]
    async fn new_settings_apply_to_the_next_dictation_only() {
        let server =
            TestServer::start(vec![Reply::transcript("One."), Reply::transcript("Two.")]).await;
        let h = harness(&server.base_url);
        let first = h.start("gpt-transcribe", false, "").await;
        let second = h
            .sessions
            .start(
                AppSettings {
                    // The saved key is sent without the spaces around it.
                    openai_api_key: " sk-new \n".into(),
                    transcription_model: "gpt-transcribe".into(),
                    transcription_prompt: String::new(),
                    refine_enabled: false,
                    ..AppSettings::default()
                },
                None,
            )
            .await
            .unwrap()
            .session_id;

        h.finalize_saved(&first, h.wav(1.0, 6_000)).await;
        h.finalize_saved(&second, h.wav(1.0, 6_000)).await;

        let received = server.received();
        assert_eq!(received[0].authorization, "Bearer sk-test");
        assert_eq!(received[1].authorization, "Bearer sk-new");
        assert_eq!(
            received[1].field("model").as_deref(),
            Some("gpt-transcribe")
        );
    }

    #[tokio::test]
    async fn a_live_recording_opens_no_connection_once_standard_is_saved() {
        // A Live connection would reach this stand-in.
        let realtime = RealtimeServer::start(vec![]).await;
        let h = harness(&realtime.base_url);
        let (audio, live_audio) = live_audio();
        let settings = AppSettings {
            transcription_model: "gpt-transcribe".into(),
            ..live_settings()
        };

        let started = h.sessions.start(settings, Some(live_audio)).await.unwrap();

        assert!(!started.live);
        assert!(audio.is_closed(), "its audio is not kept in memory");
        assert!(realtime.connections.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn live_audio_is_forwarded_and_deltas_arrive_before_finalize() {
        let server = RealtimeServer::start(vec![Script {
            on_connect: vec![],
            on_commit: vec![delta("hello"), completed("Hello world.")],
            ..Script::default()
        }])
        .await;
        let h = harness(&server.base_url);
        let (id, audio) = h.start_live().await;

        audio.send(tone(0.5, 6_000)).unwrap();
        drop(audio);
        h.finalize_saved(&id, h.wav(0.5, 6_000)).await;

        assert_eq!(
            h.events(),
            [
                ("partial".into(), "hello".into(), false),
                ("final".into(), "Hello world.".into(), true),
            ]
        );
        assert_eq!(
            server.event_types(),
            [[
                "session.update",
                "input_audio_buffer.append",
                "input_audio_buffer.commit"
            ]]
        );
        // Detect automatically sends no language.
        let connections = server.connections.lock().unwrap();
        assert!(connections[0].events[0].pointer(LANGUAGES).is_none());
    }

    #[tokio::test]
    async fn a_recordings_audio_reaches_its_session_and_its_file_once_and_in_order() {
        let server = RealtimeServer::start(vec![Script {
            on_commit: vec![completed("Hello world.")],
            ..Script::default()
        }])
        .await;
        let h = harness(&server.base_url);
        let recordings = Mutex::default();
        let page_loads = AtomicU64::new(0);
        let recording =
            begin_recording(&recordings, &h.dir, "Live".into(), true, &page_loads).unwrap();
        let chunks: Vec<Vec<u8>> = (1..=4).map(|step| tone(0.25, step * 1_000)).collect();

        // Two chunks are recorded before the connection opens.
        for chunk in &chunks[..2] {
            append_audio(&recordings, &recording, chunk.clone()).unwrap();
        }
        let live_audio = take_live_audio(&recordings, &recording);
        let id = h
            .sessions
            .start(live_settings(), live_audio)
            .await
            .unwrap()
            .session_id;
        // The last ones may still be queued as finalizing closes the recording.
        for chunk in &chunks[2..] {
            append_audio(&recordings, &recording, chunk.clone()).unwrap();
        }
        let prepare = || {
            begin_transcription(&recordings, &h.dir, &recording).unwrap();
            Ok(saved_wav(h.dir.join(&recording).join("audio.wav")))
        };
        h.sessions
            .finalize(&id, "recording", prepare, h.save())
            .await
            .unwrap();

        assert_eq!(h.events(), [("final".into(), "Hello world.".into(), true)]);
        let wav = std::fs::read(h.dir.join(&recording).join("audio.wav")).unwrap();
        assert_eq!(wav[44..], chunks.concat());
        let encode = |chunk: &Vec<u8>| base64::engine::general_purpose::STANDARD.encode(chunk);
        let connections = server.connections.lock().unwrap();
        let events = &connections[0].events;
        let sent: Vec<&str> = events
            .iter()
            .filter_map(|event| event["audio"].as_str())
            .collect();
        assert_eq!(sent, chunks.iter().map(encode).collect::<Vec<_>>());
        assert_eq!(events.last().unwrap()["type"], "input_audio_buffer.commit");
    }

    #[tokio::test]
    async fn a_recording_stopped_while_its_connection_opens_streams_none_of_its_audio() {
        let server = RealtimeServer::start(vec![]).await;
        let h = harness(&server.base_url);
        let recordings = Mutex::default();
        let page_loads = AtomicU64::new(0);
        let recording =
            begin_recording(&recordings, &h.dir, "Live".into(), true, &page_loads).unwrap();
        append_audio(&recordings, &recording, tone(0.5, 6_000)).unwrap();
        let live_audio = take_live_audio(&recordings, &recording);

        stop_live_audio(&recordings, &recording);
        // Its last samples are still saved.
        append_audio(&recordings, &recording, tone(0.5, 6_000)).unwrap();
        let started = h.sessions.start(live_settings(), live_audio).await.unwrap();

        assert!(!started.live);
        assert!(server.connections.lock().unwrap().is_empty(), "none opens");
        assert_eq!(
            begin_transcription(&recordings, &h.dir, &recording)
                .unwrap()
                .bytes,
            48_044
        );
    }

    #[tokio::test]
    async fn a_reload_while_a_live_connection_opens_stops_its_session_at_once() {
        // Takes the connection but never answers its handshake.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let h = harness(&format!("http://{}/v1", listener.local_addr().unwrap()));
        let sessions = h.sessions.clone();
        let (_audio, live_audio) = live_audio();
        let starting =
            tokio::spawn(async move { sessions.start(live_settings(), Some(live_audio)).await });
        let _handshake = listener.accept().await.unwrap();

        let reloaded = Instant::now();
        h.sessions.page_loads.fetch_add(1, Ordering::SeqCst);
        h.sessions.stop_left_open(1);

        let started = starting.await.unwrap().unwrap();
        assert!(reloaded.elapsed() < Duration::from_secs(5));
        assert!(!started.live);
        assert!(
            h.sessions.stop(&started.session_id).is_err(),
            "it is forgotten"
        );
    }

    #[tokio::test]
    async fn a_reload_closes_the_old_pages_live_connection_and_a_newer_session_finishes() {
        let server = RealtimeServer::start(vec![
            Script::default(),
            Script {
                on_commit: vec![completed("Hello world.")],
                ..Script::default()
            },
        ])
        .await;
        let h = harness(&server.base_url);
        let (old, old_audio) = h.start_live().await;
        old_audio.send(tone(0.5, 6_000)).unwrap();

        h.sessions.page_loads.fetch_add(1, Ordering::SeqCst);
        h.sessions.stop_left_open(1);
        // Then its recording closes, ending its audio.
        drop(old_audio);

        wait_until_closed(&server).await;
        assert!(h.sessions.stop(&old).is_err(), "it is forgotten");
        let (new, new_audio) = h.start_live().await;
        new_audio.send(tone(0.5, 6_000)).unwrap();
        drop(new_audio);
        h.finalize_saved(&new, h.wav(0.5, 6_000)).await;
        assert_eq!(h.events(), [("final".into(), "Hello world.".into(), true)]);
    }

    #[tokio::test]
    async fn long_live_audio_moves_to_a_new_connection_and_joins_the_text() {
        let server = RealtimeServer::start(vec![
            Script {
                on_commit: vec![completed("First stretch.")],
                ..Script::default()
            },
            Script {
                on_commit: vec![completed("Second stretch.")],
                ..Script::default()
            },
        ])
        .await;
        let mut h = harness(&server.base_url);
        Arc::get_mut(&mut h.sessions).unwrap().live_rotate_bytes = 30_000;
        let (audio, live_audio) = live_audio();
        let settings = AppSettings {
            transcription_language: "en".into(),
            ..live_settings()
        };
        let id = h
            .sessions
            .start(settings, Some(live_audio))
            .await
            .unwrap()
            .session_id;

        audio.send(tone(0.5, 6_000)).unwrap();
        audio.send(tone(0.5, 6_000)).unwrap();
        drop(audio);
        h.finalize_saved(&id, h.wav(1.0, 6_000)).await;

        assert_eq!(
            h.events(),
            [(
                "final".into(),
                "First stretch. Second stretch.".into(),
                true
            )]
        );
        // The rotated connection hears the chosen language too.
        for connection in server.connections.lock().unwrap().iter() {
            let languages = connection.events[0].pointer(LANGUAGES);
            assert_eq!(languages, Some(&json!(["en"])));
        }
        assert_eq!(server.event_types().len(), 2);
    }

    #[tokio::test]
    async fn stop_during_a_live_rotation_opens_no_new_connection() {
        // The first connection never answers its commit.
        let server = RealtimeServer::start(vec![Script {
            hang_on_commit: true,
            ..Script::default()
        }])
        .await;
        let mut h = harness(&server.base_url);
        Arc::get_mut(&mut h.sessions).unwrap().live_rotate_bytes = 30_000;
        let (id, audio) = h.start_live().await;
        audio.send(tone(0.5, 6_000)).unwrap();
        audio.send(tone(0.5, 6_000)).unwrap();
        while !committed(&server) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        h.sessions.stop(&id).unwrap();

        tokio::time::timeout(Duration::from_secs(5), audio.closed())
            .await
            .unwrap();
        wait_until_closed(&server).await;
        assert_eq!(server.connections.lock().unwrap().len(), 1);
        assert!(h.events().iter().all(|(kind, _, _)| kind == "partial"));
    }

    #[tokio::test]
    async fn stop_while_finalize_waits_for_the_live_transcript_closes_its_connection() {
        // The connection never answers its commit; the saved file could be sent.
        let realtime = RealtimeServer::start(vec![Script {
            hang_on_commit: true,
            ..Script::default()
        }])
        .await;
        let server = TestServer::start(vec![Reply::transcript(DICTATED)]).await;
        let mut h = harness(&realtime.base_url);
        let (id, audio) = h.live_session(&server).await;
        audio.send(tone(0.5, 6_000)).unwrap();
        drop(audio);
        let path = h.wav(1.0, 6_000);
        let sessions = h.sessions.clone();
        let finalize_id = id.clone();
        let save = h.save();
        let running = tokio::spawn(async move {
            sessions
                .finalize(&finalize_id, "recording", || Ok(saved_wav(path)), save)
                .await
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            while !committed(&realtime) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the commit was not sent");

        let started = Instant::now();
        h.sessions.stop(&id).unwrap();
        running.await.unwrap().unwrap();
        wait_until_closed(&realtime).await;

        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(h.events().iter().all(|(kind, _, _)| kind == "partial"));
        assert!(server.received().is_empty());
    }

    #[tokio::test]
    async fn silent_or_too_short_live_audio_reports_no_audio() {
        let server = RealtimeServer::start(vec![Script::default(), Script::default()]).await;
        let h = harness(&server.base_url);

        for (seconds, amplitude) in [(1.0, 0), (0.1, 6_000)] {
            let (id, audio) = h.start_live().await;
            audio.send(tone(seconds, amplitude)).unwrap();
            drop(audio);
            // Its saved file is not sent to Standard: it held no speech.
            let path = h.wav(seconds, amplitude);
            h.finalize_saved(&id, path).await;
            assert_eq!(
                h.last(),
                ("error".into(), rules().no_audio_message.clone(), true)
            );
        }
    }

    #[tokio::test]
    async fn live_speech_between_silent_chunks_is_transcribed() {
        let server = RealtimeServer::start(vec![Script {
            on_commit: vec![completed("Hello world.")],
            ..Script::default()
        }])
        .await;
        let h = harness(&server.base_url);
        let (id, audio) = h.start_live().await;

        for amplitude in [0, 6_000, 0] {
            audio.send(tone(0.2, amplitude)).unwrap();
        }
        drop(audio);
        h.finalize_saved(&id, h.wav(0.6, 6_000)).await;

        assert_eq!(h.last(), ("final".into(), "Hello world.".into(), true));
    }

    #[tokio::test]
    async fn stop_closes_the_live_connection_and_streams_no_more_audio() {
        let server = RealtimeServer::start(vec![Script::default()]).await;
        let h = harness(&server.base_url);
        let (id, audio) = h.start_live().await;

        h.sessions.stop(&id).unwrap();

        wait_until_closed(&server).await;
        assert!(audio.send(tone(0.5, 6_000)).is_err());
        assert_eq!(server.event_types(), [["session.update"]]);
    }

    /// A Live dictation whose connection fails at `failure` ends with the
    /// Standard transcript of its saved file, once.
    async fn live_failure_falls_back_to_standard(script: Script, failure: &str) {
        let realtime = RealtimeServer::start(vec![script]).await;
        let server = TestServer::start(vec![Reply::transcript(DICTATED)]).await;
        let mut h = harness(&realtime.base_url);
        let (id, audio) = h.live_session(&server).await;
        audio.send(tone(0.5, 6_000)).unwrap();
        drop(audio);
        let path = h.wav(1.0, 6_000);

        h.finalize_saved(&id, path).await;

        assert_eq!(
            h.events(),
            [("final".into(), DICTATED.into(), true)],
            "{failure}"
        );
        let received = server.received();
        assert_eq!(received.len(), 1);
        assert_eq!(
            received[0].field("model").as_deref(),
            Some("gpt-transcribe")
        );
    }

    #[tokio::test]
    async fn a_live_dictation_whose_commit_fails_is_transcribed_with_standard() {
        let script = Script {
            on_commit: vec![failed("Audio could not be decoded")],
            ..Script::default()
        };
        live_failure_falls_back_to_standard(script, "commit").await;
    }

    #[tokio::test]
    async fn a_live_connection_that_closes_before_its_transcript_is_transcribed_with_standard() {
        live_failure_falls_back_to_standard(Script::default(), "close").await;
    }

    #[tokio::test]
    async fn live_audio_that_was_not_all_sent_is_transcribed_with_standard_without_a_commit() {
        // Silent, as the chunks that were sent may be: the file decides.
        for amplitude in [0, 6_000] {
            let realtime = RealtimeServer::start(vec![close_on_audio()]).await;
            let server = TestServer::start(vec![Reply::transcript(DICTATED)]).await;
            let mut h = harness(&realtime.base_url);
            let (id, audio) = h.live_session(&server).await;
            lose_live_audio(audio, amplitude).await;
            let path = h.wav(1.0, 6_000);

            h.finalize_saved(&id, path).await;

            assert_eq!(h.events(), [("final".into(), DICTATED.into(), true)]);
            let received = server.received();
            assert_eq!(received.len(), 1);
            assert_eq!(
                received[0].field("model").as_deref(),
                Some("gpt-transcribe")
            );
            assert_eq!(realtime.connections.lock().unwrap().len(), 1);
            assert!(!committed(&realtime));
        }
    }

    #[tokio::test]
    async fn a_rotation_that_fails_is_transcribed_with_standard() {
        let realtime = RealtimeServer::start(vec![Script {
            on_commit: vec![failed("Audio could not be decoded")],
            ..Script::default()
        }])
        .await;
        let server = TestServer::start(vec![Reply::transcript(DICTATED)]).await;
        let mut h = harness(&realtime.base_url);
        Arc::get_mut(&mut h.sessions).unwrap().live_rotate_bytes = 30_000;
        let (id, audio) = h.live_session(&server).await;
        audio.send(tone(0.5, 6_000)).unwrap();
        audio.send(tone(0.5, 6_000)).unwrap();
        drop(audio);
        let path = h.wav(1.0, 6_000);

        h.finalize_saved(&id, path).await;

        assert_eq!(h.events(), [("final".into(), DICTATED.into(), true)]);
        assert_eq!(realtime.connections.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_failed_standard_fallback_is_reported_once() {
        let realtime = RealtimeServer::start(vec![Script::default()]).await;
        let boom = Reply::error(500, "boom", "server_error", None);
        let server = TestServer::start(vec![boom.clone(), boom.clone(), boom]).await;
        let mut h = harness(&realtime.base_url);
        let (id, audio) = h.live_session(&server).await;
        audio.send(tone(0.5, 6_000)).unwrap();
        drop(audio);
        let path = h.wav(1.0, 6_000);

        h.finalize_saved(&id, path).await;

        assert_eq!(
            h.events(),
            [("error".into(), "Error code: 500 - boom".into(), true)]
        );
        assert_eq!(server.received().len(), 3);
    }

    #[tokio::test]
    async fn a_failed_live_finalize_is_reported_when_its_recording_cannot_be_prepared() {
        let realtime = RealtimeServer::start(vec![Script::default()]).await;
        let h = harness(&realtime.base_url);
        let (id, audio) = h.start_live().await;
        audio.send(tone(0.5, 6_000)).unwrap();
        drop(audio);

        h.sessions
            .finalize(&id, "recording", || Err("unreadable".into()), h.save())
            .await
            .unwrap();

        let (kind, text, done) = h.last();
        assert_eq!((kind.as_str(), done), ("error", true));
        assert!(
            text.contains("closed before the transcript arrived"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn cancel_answers_while_a_live_dictation_is_transcribed_with_standard() {
        let realtime = RealtimeServer::start(vec![Script::default()]).await;
        let server = server_that_answers_too_late().await;
        let mut h = harness(&realtime.base_url);
        let (id, audio) = h.live_session(&server).await;
        audio.send(tone(0.5, 6_000)).unwrap();
        drop(audio);
        let path = h.wav(1.0, 6_000);
        let sessions = h.sessions.clone();
        let finalize_id = id.clone();
        let save = h.save();
        let running = tokio::spawn(async move {
            sessions
                .finalize(&finalize_id, "recording", || Ok(saved_wav(path)), save)
                .await
        });
        wait_for_requests(&server, 1).await;

        let started = Instant::now();
        h.sessions.stop(&id).unwrap();
        running.await.unwrap().unwrap();

        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(h.events().is_empty());
    }

    #[tokio::test]
    async fn a_recording_stopped_as_its_session_opens_streams_none_of_its_queued_audio() {
        let server = RealtimeServer::start(vec![]).await;
        let h = harness(&server.base_url);
        let recordings = Mutex::default();
        let page_loads = AtomicU64::new(0);
        let recording =
            begin_recording(&recordings, &h.dir, "Live".into(), true, &page_loads).unwrap();
        append_audio(&recordings, &recording, tone(0.5, 6_000)).unwrap();
        let live_audio = take_live_audio(&recordings, &recording);
        let started = h.sessions.start(live_settings(), live_audio).await.unwrap();
        assert!(started.live);

        // Cancelled before the window has the session's id to stop it with.
        stop_live_audio(&recordings, &recording);

        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(server.event_types(), [["session.update"]]);
        wait_until_closed(&server).await;
        h.sessions.stop(&started.session_id).unwrap();
    }

    #[tokio::test]
    async fn a_live_connection_that_cannot_open_starts_a_standard_session() {
        // Nothing listens here, so the Live connection is refused.
        let server = TestServer::start(vec![Reply::transcript(DICTATED)]).await;
        let mut h = harness("http://127.0.0.1:9/v1");
        let (audio, live_audio) = live_audio();
        let started = h
            .sessions
            .start(live_settings(), Some(live_audio))
            .await
            .unwrap();
        assert!(!started.live);
        assert!(audio.is_closed(), "its audio is not kept in memory");
        let id = started.session_id;
        Arc::get_mut(&mut h.sessions).unwrap().base_url = server.base_url.clone();
        let path = h.wav(1.0, 6_000);

        h.finalize_saved(&id, path).await;

        assert_eq!(h.last(), ("final".into(), DICTATED.into(), true));
        assert_eq!(
            server.received()[0].field("model").as_deref(),
            Some("gpt-transcribe")
        );
    }

    #[tokio::test]
    async fn a_session_without_a_live_recording_opens_no_connection() {
        // A Live connection would reach the HTTP stand-in as its first request.
        let server = TestServer::start(vec![Reply::transcript(DICTATED)]).await;
        let h = harness(&server.base_url);
        let started = h.sessions.start(live_settings(), None).await.unwrap();
        assert!(!started.live);
        let id = started.session_id;
        let path = h.wav(1.0, 6_000);

        h.finalize_saved(&id, path).await;

        assert_eq!(h.last(), ("final".into(), DICTATED.into(), true));
        assert_eq!(
            server.received()[0].field("model").as_deref(),
            Some("gpt-transcribe")
        );
    }

    #[test]
    fn the_prompt_is_removed_from_errors() {
        for (message, prompt, shown) in [
            // The spaces around a prompt are not part of it.
            (
                "bad prompt: Glossary: Zoon and Zoon",
                "  Glossary: Zoon ",
                "bad prompt: [redacted] and Zoon",
            ),
            (
                "bad prompt: Glossary: Zoon and Zoon",
                "Zoon",
                "bad prompt: Glossary: [redacted] and [redacted]",
            ),
            ("an error", "an", "an error"),
            // Four characters, not bytes, are the shortest removed.
            ("an éèê error", " éèê ", "an éèê error"),
            ("an error", "", "an error"),
        ] {
            assert_eq!(without_prompt(message, prompt), shown);
        }
    }
}
