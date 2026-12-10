//! The macOS app's microphone, opened natively instead of through WebKit.
//!
//! WebKit's getUserMedia on macOS starts Apple's call voice processing and
//! runs the page's audio on the speaker's clock: on 10 Dec 2026 a recording
//! started more than 13 s after the last began with 553-797 ms of silence.
//! An input-only CoreAudio stream (cpal) opens no speaker; its first
//! callback comes in about 50 ms, but a closed built-in microphone sends a
//! 20 ms blip and then zeros until 210-370 ms after opening. An open one
//! gives steady sound to a new stream in about 20 ms, so the stream stays
//! open after a dictation for as long as the "microphone ready" setting
//! says (`MicrophoneReady`), its sound dropped between dictations. Its audio
//! is converted to the 24 kHz PCM chunks the page's
//! worklet sends on Windows (openwhisper_core::pcm_resampler), raised to a
//! steady speech level (openwhisper_core::microphone_gain) and streamed
//! to the page over a channel, so the recording flow is the same on both.
//! The page's side is apps/desktop/src/native-microphone-capture.ts.

use serde::Serialize;
use tauri::ipc::{Channel, InvokeResponseBody};

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct NativeMicrophoneStarted {
    /// The microphone's name, as the menu lists it.
    device: String,
    /// The picked microphone was gone, so the system default was opened.
    fell_back: bool,
    /// The microphone's own rate, before conversion to 24 kHz.
    sample_rate: u32,
}

/// Opens `microphone` (a name from `native_microphone_list`, or "default"),
/// or reuses it if it is still open, and streams its audio to `on_audio` as
/// 24 kHz PCM16 chunks. An empty message follows the last chunk once the
/// capture stops. A capture already running is stopped first, without its
/// tail.
#[tauri::command]
pub async fn native_microphone_start(
    capture_id: u32,
    microphone: String,
    on_audio: Channel<InvokeResponseBody>,
) -> Result<NativeMicrophoneStarted, String> {
    tauri::async_runtime::spawn_blocking(move || platform::start(capture_id, &microphone, on_audio))
        .await
        .map_err(|error| error.to_string())?
}

/// Stops capture `capture_id` if it still runs. With `keep_tail` the samples
/// not yet sent go out before the empty end message; returns once it is sent.
#[tauri::command]
pub async fn native_microphone_stop(capture_id: u32, keep_tail: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || platform::stop(capture_id, keep_tail))
        .await
        .map_err(|error| error.to_string())
}

/// Sets how long the microphone stays open after a dictation; an open one
/// with nothing to record closes if the new setting says it should now.
pub fn set_microphone_ready(ready: openwhisper_core::settings::MicrophoneReady) {
    platform::set_microphone_ready(ready);
}

/// The names of the microphones, for the microphone menu.
#[tauri::command]
pub fn native_microphone_list() -> Result<Vec<String>, String> {
    platform::list()
}

#[cfg(target_os = "macos")]
mod platform {
    use super::NativeMicrophoneStarted;
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::{FromSample, SampleFormat, SizedSample};
    use openwhisper_core::log_line;
    use openwhisper_core::microphone_gain::MicrophoneGain;
    use openwhisper_core::pcm_resampler::{Pcm16Chunker, Resampler};
    use openwhisper_core::settings::MicrophoneReady;
    use std::collections::BTreeMap;
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use tauri::ipc::{Channel, InvokeResponseBody};

    /// How long `MicrophoneReady::TwoMinutes` keeps the microphone open.
    const READY_FOR: Duration = Duration::from_secs(120);
    /// An open microphone that has sent only zeros, or nothing, for this
    /// long has gone quiet (after the Mac slept, for example): it is opened
    /// afresh rather than reused. A live one sends room noise, never zeros.
    const QUIET_FOR: Duration = Duration::from_millis(300);

    enum Message {
        /// Mono samples at the microphone's own rate, from the audio thread.
        Samples(Vec<f32>),
        /// Starts sending the sound to `on_audio`; `started` hears true once
        /// it does, or false when a `reused` microphone has gone quiet and
        /// closes instead.
        Start {
            capture_id: u32,
            reused: bool,
            on_audio: Channel<InvokeResponseBody>,
            started: Sender<bool>,
        },
        Stop {
            capture_id: u32,
            keep_tail: bool,
            done: Sender<()>,
        },
        /// The "microphone ready" setting changed.
        ReadyChanged,
        /// Another microphone is opened instead.
        Close,
        /// The microphone failed; it closes.
        Failed(String),
    }

    /// The open microphone: what it was opened for and the way to reach its
    /// thread. Left behind once that thread ends; a send to it then fails.
    struct OpenMicrophone {
        /// The name asked for, or "default".
        asked_for: String,
        started: NativeMicrophoneStarted,
        messages: Sender<Message>,
    }

    static OPEN: Mutex<Option<OpenMicrophone>> = Mutex::new(None);
    /// The running capture's id.
    static RECORDING: Mutex<Option<u32>> = Mutex::new(None);
    static READY: Mutex<MicrophoneReady> = Mutex::new(MicrophoneReady::TwoMinutes);
    /// The room noise each microphone's last recording measured, by name.
    static ROOM_NOISE: Mutex<BTreeMap<String, f32>> = Mutex::new(BTreeMap::new());

    pub fn start(
        capture_id: u32,
        microphone: &str,
        on_audio: Channel<InvokeResponseBody>,
    ) -> Result<NativeMicrophoneStarted, String> {
        let previous = *RECORDING.lock().unwrap();
        if let Some(previous) = previous {
            stop(previous, false);
        }
        let mut open = OPEN.lock().unwrap();
        let reusable = open
            .as_ref()
            .filter(|open| still_the_microphone(open, microphone));
        if let Some(reused) = reusable {
            let started = queue_start(&reused.messages, capture_id, true, on_audio.clone());
            if began(started, capture_id) {
                log_line!(
                    "microphone",
                    "reused {} capture={capture_id}",
                    reused.started.device
                );
                return Ok(reused.started.clone());
            }
        }
        if let Some(old) = open.take() {
            let _ = old.messages.send(Message::Close);
        }
        let (messages, inbox) = mpsc::channel();
        // First in the queue, before any sound.
        let first_start = queue_start(&messages, capture_id, false, on_audio);
        let opened = open_on_its_thread(microphone, messages, inbox)?;
        let started = opened.started.clone();
        if !began(first_start, capture_id) {
            return Err("The microphone closed as it opened".into());
        }
        log_line!(
            "microphone",
            "opened {} rate={} fell_back={} capture={capture_id}",
            started.device,
            started.sample_rate,
            started.fell_back
        );
        *open = Some(opened);
        Ok(started)
    }

    /// True when `open` is what opening `microphone` now would give.
    fn still_the_microphone(open: &OpenMicrophone, microphone: &str) -> bool {
        if open.asked_for != microphone || open.started.fell_back {
            return false;
        }
        // The system default may have moved, to headphones for example.
        microphone != "default"
            || cpal::default_host()
                .default_input_device()
                .and_then(|device| device.name().ok())
                .is_some_and(|name| name == open.started.device)
    }

    /// Asks the microphone's thread to start capture `capture_id`; the
    /// answer says when it has.
    fn queue_start(
        messages: &Sender<Message>,
        capture_id: u32,
        reused: bool,
        on_audio: Channel<InvokeResponseBody>,
    ) -> Receiver<bool> {
        let (started, heard) = mpsc::channel();
        let _ = messages.send(Message::Start {
            capture_id,
            reused,
            on_audio,
            started,
        });
        heard
    }

    /// Waits for a queued start. False when the microphone had gone quiet, or
    /// its thread ended first: one that closes as the start arrives drops it,
    /// and with it the answer.
    fn began(heard: Receiver<bool>, capture_id: u32) -> bool {
        let began = heard.recv_timeout(Duration::from_secs(1)) == Ok(true);
        if began {
            *RECORDING.lock().unwrap() = Some(capture_id);
        }
        began
    }

    pub fn stop(capture_id: u32, keep_tail: bool) {
        {
            let mut recording = RECORDING.lock().unwrap();
            if *recording != Some(capture_id) {
                return;
            }
            *recording = None;
        }
        let messages = OPEN.lock().unwrap().as_ref().map(|open| open.messages.clone());
        let Some(messages) = messages else { return };
        let (done, finished) = mpsc::channel();
        let stop = Message::Stop {
            capture_id,
            keep_tail,
            done,
        };
        if messages.send(stop).is_ok() {
            let _ = finished.recv_timeout(Duration::from_secs(1));
        }
    }

    pub fn set_microphone_ready(ready: MicrophoneReady) {
        *READY.lock().unwrap() = ready;
        if let Some(open) = OPEN.lock().unwrap().as_ref() {
            let _ = open.messages.send(Message::ReadyChanged);
        }
    }

    pub fn list() -> Result<Vec<String>, String> {
        let devices = cpal::default_host()
            .input_devices()
            .map_err(|error| error.to_string())?;
        Ok(devices.filter_map(|device| device.name().ok()).collect())
    }

    /// Opens `microphone` on a thread of its own, which keeps it until it
    /// closes: cpal's stream must stay on the thread that made it.
    fn open_on_its_thread(
        microphone: &str,
        messages: Sender<Message>,
        inbox: Receiver<Message>,
    ) -> Result<OpenMicrophone, String> {
        let (ready, opened) = mpsc::channel();
        let callback_messages = messages.clone();
        let asked_for = microphone.to_string();
        let to_open = asked_for.clone();
        std::thread::Builder::new()
            .name("microphone".into())
            .spawn(move || match open(&to_open, callback_messages) {
                Ok((stream, started)) => {
                    let (sample_rate, device) = (started.sample_rate, started.device.clone());
                    let _ = ready.send(Ok(started));
                    send_audio(stream, sample_rate, &device, inbox);
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                }
            })
            .map_err(|error| error.to_string())?;
        let started = opened.recv().map_err(|error| error.to_string())??;
        Ok(OpenMicrophone {
            asked_for,
            started,
            messages,
        })
    }

    fn open(
        microphone: &str,
        messages: Sender<Message>,
    ) -> Result<(cpal::Stream, NativeMicrophoneStarted), String> {
        let host = cpal::default_host();
        let picked = if microphone == "default" {
            None
        } else {
            host.input_devices()
                .map_err(|error| error.to_string())?
                .find(|device| device.name().ok().as_deref() == Some(microphone))
        };
        let fell_back = microphone != "default" && picked.is_none();
        let device = match picked {
            Some(device) => device,
            None => host.default_input_device().ok_or("No microphone found")?,
        };
        let config = device
            .default_input_config()
            .map_err(|error| error.to_string())?;
        let channels = config.channels() as usize;
        let stream_config = config.config();
        let stream = match config.sample_format() {
            SampleFormat::F32 => build::<f32>(&device, &stream_config, channels, messages),
            SampleFormat::I16 => build::<i16>(&device, &stream_config, channels, messages),
            SampleFormat::I32 => build::<i32>(&device, &stream_config, channels, messages),
            SampleFormat::U16 => build::<u16>(&device, &stream_config, channels, messages),
            other => {
                return Err(format!(
                    "The microphone gives {other} samples, which OpenWhisper cannot read"
                ))
            }
        }?;
        stream.play().map_err(|error| error.to_string())?;
        let started = NativeMicrophoneStarted {
            device: device.name().unwrap_or_default(),
            fell_back,
            sample_rate: config.sample_rate().0,
        };
        Ok((stream, started))
    }

    // Mixes each frame to mono and hands it to the microphone's thread; the
    // audio thread does nothing slower.
    fn build<T>(
        device: &cpal::Device,
        config: &cpal::StreamConfig,
        channels: usize,
        messages: Sender<Message>,
    ) -> Result<cpal::Stream, String>
    where
        T: SizedSample,
        f32: FromSample<T>,
    {
        let failures = messages.clone();
        device
            .build_input_stream(
                config,
                move |data: &[T], _| {
                    let mono = data
                        .chunks(channels)
                        .map(|frame| {
                            frame
                                .iter()
                                .map(|&sample| sample.to_sample::<f32>())
                                .sum::<f32>()
                                / channels as f32
                        })
                        .collect();
                    let _ = messages.send(Message::Samples(mono));
                },
                move |error| {
                    let _ = failures.send(Message::Failed(error.to_string()));
                },
                None,
            )
            .map_err(|error| error.to_string())
    }

    /// One dictation's audio: the microphone's own samples turned into gained
    /// 24 kHz PCM16 chunks and sent to the page.
    struct Recording {
        capture_id: u32,
        on_audio: Channel<InvokeResponseBody>,
        resampler: Resampler,
        gain: MicrophoneGain,
        chunker: Pcm16Chunker,
        resampled: Vec<f32>,
        gained: Vec<f32>,
    }

    impl Recording {
        fn push(&mut self, samples: &[f32]) {
            self.resampled.clear();
            self.gained.clear();
            self.resampler.push(samples, &mut self.resampled);
            self.gain.push(&self.resampled, &mut self.gained);
            for chunk in self.chunker.push(&self.gained) {
                self.send(chunk);
            }
        }

        /// Sends the samples still held by the filter and the gain if
        /// `keep_tail`, then the empty end message, and keeps the room noise
        /// for the next recording.
        fn end(mut self, keep_tail: bool, device: &str) {
            if keep_tail {
                self.resampled.clear();
                self.gained.clear();
                self.resampler.finish(&mut self.resampled);
                self.gain.push(&self.resampled, &mut self.gained);
                self.gain.finish(&mut self.gained);
                let mut chunks = self.chunker.push(&self.gained);
                chunks.extend(self.chunker.flush());
                for chunk in chunks {
                    self.send(chunk);
                }
            }
            let room_noise = self.gain.room_noise();
            if let Some(room_noise) = room_noise {
                ROOM_NOISE.lock().unwrap().insert(device.to_string(), room_noise);
            }
            log_line!(
                "microphone",
                "capture {} ended gain_db={:.1} room_noise_dbfs={:.1}",
                self.capture_id,
                self.gain.gain_db(),
                room_noise.map_or(f32::NAN, |noise| 20.0 * noise.log10())
            );
            self.send(Vec::new());
        }

        fn send(&self, chunk: Vec<u8>) {
            let _ = self.on_audio.send(InvokeResponseBody::Raw(chunk));
        }
    }

    /// When an open microphone with nothing to record closes, by the setting.
    fn close_at(idle_since: Instant) -> Option<Instant> {
        match *READY.lock().unwrap() {
            MicrophoneReady::Off => Some(idle_since),
            MicrophoneReady::TwoMinutes => Some(idle_since + READY_FOR),
            MicrophoneReady::Always => None,
        }
    }

    // Sends each recording's audio while the microphone is open, and drops the
    // sound between recordings; closes the microphone when the setting says
    // or it fails.
    fn send_audio(stream: cpal::Stream, sample_rate: u32, device: &str, inbox: Receiver<Message>) {
        let mut recording: Option<Recording> = None;
        let mut idle_since = Instant::now();
        let mut last_sound: Option<Instant> = None;
        let closed_because = loop {
            let message = match recording.is_none().then(|| close_at(idle_since)).flatten() {
                Some(close) => match inbox.recv_timeout(close.saturating_duration_since(Instant::now())) {
                    Ok(message) => message,
                    Err(RecvTimeoutError::Timeout) => break "ready time over".to_string(),
                    Err(RecvTimeoutError::Disconnected) => break "app closing".to_string(),
                },
                None => match inbox.recv() {
                    Ok(message) => message,
                    Err(_) => break "app closing".to_string(),
                },
            };
            match message {
                Message::Samples(samples) => {
                    if samples.iter().any(|&sample| sample != 0.0) {
                        last_sound = Some(Instant::now());
                    }
                    if let Some(recording) = recording.as_mut() {
                        recording.push(&samples);
                    }
                }
                Message::Start {
                    capture_id,
                    reused,
                    on_audio,
                    started,
                } => {
                    if reused && !last_sound.is_some_and(|at| at.elapsed() < QUIET_FOR) {
                        let _ = started.send(false);
                        break "it had gone quiet".to_string();
                    }
                    if let Some(earlier) = recording.take() {
                        earlier.end(false, device);
                    }
                    recording = Some(Recording {
                        capture_id,
                        on_audio,
                        resampler: Resampler::new(sample_rate),
                        gain: MicrophoneGain::new(ROOM_NOISE.lock().unwrap().get(device).copied()),
                        chunker: Pcm16Chunker::default(),
                        resampled: Vec::new(),
                        gained: Vec::new(),
                    });
                    let _ = started.send(true);
                }
                Message::Stop {
                    capture_id,
                    keep_tail,
                    done,
                } => {
                    if recording.as_ref().is_some_and(|r| r.capture_id == capture_id) {
                        recording.take().expect("the recording").end(keep_tail, device);
                        idle_since = Instant::now();
                    }
                    let _ = done.send(());
                }
                // The loop works out the new closing time.
                Message::ReadyChanged => {}
                Message::Close => break "another microphone opened".to_string(),
                Message::Failed(error) => break format!("stream error={error}"),
            }
        };
        drop(stream);
        if let Some(recording) = recording {
            recording.end(true, device);
        }
        log_line!("microphone", "closed {device}: {closed_because}");
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::NativeMicrophoneStarted;
    use tauri::ipc::{Channel, InvokeResponseBody};

    const MAC_ONLY: &str = "The native microphone is only used on macOS";

    pub fn start(
        _: u32,
        _: &str,
        _: Channel<InvokeResponseBody>,
    ) -> Result<NativeMicrophoneStarted, String> {
        Err(MAC_ONLY.into())
    }

    pub fn stop(_: u32, _: bool) {}

    pub fn set_microphone_ready(_: openwhisper_core::settings::MicrophoneReady) {}

    pub fn list() -> Result<Vec<String>, String> {
        Err(MAC_ONLY.into())
    }
}
