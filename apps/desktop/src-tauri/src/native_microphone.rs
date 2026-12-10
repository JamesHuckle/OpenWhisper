//! The macOS app's microphone, opened natively instead of through WebKit.
//!
//! WebKit's getUserMedia on macOS starts Apple's call voice processing and
//! runs the page's audio on the speaker's clock: on 10 Dec 2026 the first
//! sound reached the recording 1.2-1.9 s after Ctrl+Space. An input-only
//! CoreAudio stream (cpal) gives its first sound in about 50 ms and opens no
//! speaker. Its audio is converted to the 24 kHz PCM chunks the page's
//! worklet sends on Windows (openwhisper_core::pcm_resampler), raised to a
//! steady speech level (openwhisper_core::microphone_gain) and streamed
//! to the page over a channel, so the recording flow is the same on both.
//! The page's side is apps/desktop/src/native-microphone-capture.ts.

use serde::Serialize;
use tauri::ipc::{Channel, InvokeResponseBody};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeMicrophoneStarted {
    /// The microphone's name, as the menu lists it.
    device: String,
    /// The picked microphone was gone, so the system default was opened.
    fell_back: bool,
    /// The microphone's own rate, before conversion to 24 kHz.
    sample_rate: u32,
}

/// Opens `microphone` (a name from `native_microphone_list`, or "default")
/// and streams its audio to `on_audio` as 24 kHz PCM16 chunks. An empty
/// message follows the last chunk once the capture stops. A capture already
/// running is stopped first, without its tail.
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
    use std::collections::BTreeMap;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::Mutex;
    use std::time::Duration;
    use tauri::ipc::{Channel, InvokeResponseBody};

    enum Message {
        /// Mono samples at the microphone's own rate, from the audio thread.
        Samples(Vec<f32>),
        Stop {
            keep_tail: bool,
            done: Sender<()>,
        },
    }

    /// The room noise each microphone's last recording measured, by name.
    static ROOM_NOISE: Mutex<BTreeMap<String, f32>> = Mutex::new(BTreeMap::new());

    /// The running capture's id and the way to reach its thread.
    static RUNNING: Mutex<Option<(u32, Sender<Message>)>> = Mutex::new(None);

    pub fn start(
        capture_id: u32,
        microphone: &str,
        on_audio: Channel<InvokeResponseBody>,
    ) -> Result<NativeMicrophoneStarted, String> {
        let previous = RUNNING.lock().unwrap().as_ref().map(|(id, _)| *id);
        if let Some(previous) = previous {
            stop(previous, false);
        }
        let (messages, inbox) = mpsc::channel();
        let (ready, opened) = mpsc::channel();
        let callback_messages = messages.clone();
        let microphone = microphone.to_string();
        // cpal's stream must stay on the thread that made it.
        std::thread::Builder::new()
            .name("microphone".into())
            .spawn(move || match open(&microphone, callback_messages) {
                Ok((stream, started)) => {
                    let (sample_rate, device) = (started.sample_rate, started.device.clone());
                    let _ = ready.send(Ok(started));
                    send_audio(stream, sample_rate, &device, inbox, on_audio);
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                }
            })
            .map_err(|error| error.to_string())?;
        let started = opened.recv().map_err(|error| error.to_string())??;
        *RUNNING.lock().unwrap() = Some((capture_id, messages));
        log_line!(
            "microphone",
            "opened {} rate={} fell_back={} capture={capture_id}",
            started.device,
            started.sample_rate,
            started.fell_back
        );
        Ok(started)
    }

    pub fn stop(capture_id: u32, keep_tail: bool) {
        let messages = {
            let mut running = RUNNING.lock().unwrap();
            match running.as_ref() {
                Some((id, _)) if *id == capture_id => running.take().map(|(_, messages)| messages),
                _ => None,
            }
        };
        let Some(messages) = messages else { return };
        let (done, finished) = mpsc::channel();
        if messages.send(Message::Stop { keep_tail, done }).is_ok() {
            let _ = finished.recv_timeout(Duration::from_secs(1));
        }
    }

    pub fn list() -> Result<Vec<String>, String> {
        let devices = cpal::default_host()
            .input_devices()
            .map_err(|error| error.to_string())?;
        Ok(devices.filter_map(|device| device.name().ok()).collect())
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

    // Mixes each frame to mono and hands it to the capture's thread; the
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
                |error| log_line!("microphone", "stream error={error}"),
                None,
            )
            .map_err(|error| error.to_string())
    }

    /// Turns the microphone's own samples into gained 24 kHz PCM16 chunks.
    struct Converter {
        resampler: Resampler,
        gain: MicrophoneGain,
        chunker: Pcm16Chunker,
        resampled: Vec<f32>,
        gained: Vec<f32>,
    }

    impl Converter {
        fn push(&mut self, samples: &[f32]) -> Vec<Vec<u8>> {
            self.resampled.clear();
            self.gained.clear();
            self.resampler.push(samples, &mut self.resampled);
            self.gain.push(&self.resampled, &mut self.gained);
            self.chunker.push(&self.gained)
        }

        // The samples still held by the filter, the gain and the last chunk.
        fn finish(&mut self) -> Vec<Vec<u8>> {
            self.resampled.clear();
            self.gained.clear();
            self.resampler.finish(&mut self.resampled);
            self.gain.push(&self.resampled, &mut self.gained);
            self.gain.finish(&mut self.gained);
            let mut chunks = self.chunker.push(&self.gained);
            chunks.extend(self.chunker.flush());
            chunks
        }
    }

    // Converts and sends the audio until the capture is stopped, then closes
    // the microphone, sends the tail if asked and the empty end message.
    fn send_audio(
        stream: cpal::Stream,
        sample_rate: u32,
        device: &str,
        inbox: Receiver<Message>,
        on_audio: Channel<InvokeResponseBody>,
    ) {
        let mut converter = Converter {
            resampler: Resampler::new(sample_rate),
            gain: MicrophoneGain::new(ROOM_NOISE.lock().unwrap().get(device).copied()),
            chunker: Pcm16Chunker::default(),
            resampled: Vec::new(),
            gained: Vec::new(),
        };
        let send = |chunk: Vec<u8>| {
            let _ = on_audio.send(InvokeResponseBody::Raw(chunk));
        };
        let mut stream = Some(stream);
        for message in inbox.iter() {
            match message {
                Message::Samples(samples) => converter.push(&samples).into_iter().for_each(send),
                Message::Stop { keep_tail, done } => {
                    drop(stream.take());
                    if keep_tail {
                        while let Ok(Message::Samples(samples)) = inbox.try_recv() {
                            converter.push(&samples).into_iter().for_each(send);
                        }
                        converter.finish().into_iter().for_each(send);
                    }
                    let room_noise = converter.gain.room_noise();
                    if let Some(room_noise) = room_noise {
                        ROOM_NOISE.lock().unwrap().insert(device.to_string(), room_noise);
                    }
                    log_line!(
                        "microphone",
                        "closed gain_db={:.1} room_noise_dbfs={:.1}",
                        converter.gain.gain_db(),
                        room_noise.map_or(f32::NAN, |noise| 20.0 * noise.log10())
                    );
                    send(Vec::new());
                    let _ = done.send(());
                    return;
                }
            }
        }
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

    pub fn list() -> Result<Vec<String>, String> {
        Err(MAC_ONLY.into())
    }
}
