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
/// not yet sent go out before the empty end message; returns once it is sent,
/// or an error if the microphone does not confirm the stop within 1 s.
#[tauri::command]
pub async fn native_microphone_stop(capture_id: u32, keep_tail: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || platform::stop(capture_id, keep_tail))
        .await
        .map_err(|error| error.to_string())?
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

#[cfg(all(target_os = "macos", feature = "native-microphone"))]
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
    /// A recording's microphone that sends nothing for this long has gone: an
    /// open one sends sound many times a second, and cpal reports the loss
    /// only of a microphone picked by name, not of the system default.
    const GONE_AFTER: Duration = Duration::from_secs(3);

    enum Message {
        /// Mono samples at the microphone's own rate, from the audio thread.
        Samples(Vec<f32>),
        /// Starts sending the sound to `on_audio`, ending a running capture
        /// without its tail; `started` hears back once it does.
        Start {
            capture_id: u32,
            on_audio: Channel<InvokeResponseBody>,
            started: Sender<()>,
        },
        Stop {
            capture_id: u32,
            keep_tail: bool,
            done: Sender<()>,
        },
        /// The "microphone ready" setting changed.
        ReadyChanged,
        /// Another microphone is opened instead; a capture running ends
        /// without its tail.
        Close,
        /// The microphone failed; it closes.
        Failed(String),
    }

    /// The open microphone: what it was opened for and the way to reach its
    /// thread. Left behind once that thread ends; a send to it then fails.
    struct OpenMicrophone {
        /// The name asked for, or "default".
        asked_for: String,
        /// The system default input device's CoreAudio id as it opened: two
        /// microphones can share a name.
        system_default: Option<u32>,
        started: NativeMicrophoneStarted,
        messages: Sender<Message>,
    }

    static OPEN: Mutex<Option<OpenMicrophone>> = Mutex::new(None);
    static READY: Mutex<MicrophoneReady> = Mutex::new(MicrophoneReady::TwoMinutes);
    /// The room noise each microphone's last recording measured, by name.
    static ROOM_NOISE: Mutex<BTreeMap<String, f32>> = Mutex::new(BTreeMap::new());

    pub fn start(
        capture_id: u32,
        microphone: &str,
        on_audio: Channel<InvokeResponseBody>,
    ) -> Result<NativeMicrophoneStarted, String> {
        let mut open = OPEN.lock().unwrap();
        let reusable = open
            .as_ref()
            .filter(|open| still_the_microphone(open, microphone));
        if let Some(reused) = reusable {
            let started = queue_start(&reused.messages, capture_id, on_audio.clone());
            if began(started) {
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
        let first_start = queue_start(&messages, capture_id, on_audio);
        let opened = open_on_its_thread(microphone, messages, inbox)?;
        let started = opened.started.clone();
        if !began(first_start) {
            // Its thread drops a late start; this closes the microphone too.
            let _ = opened.messages.send(Message::Close);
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
            || (core_audio::system_default_input() == open.system_default
                && default_microphone().is_some_and(|name| name == open.started.device))
    }

    /// The name of the microphone "default" opens: the system default, but
    /// the Mac's own microphone in place of a Bluetooth headset's. A headset
    /// microphone opened cold sends silence first (Bose Open Earbuds Ultra,
    /// 16 Dec 2026: 171-939 ms of zeros against about 4 ms for the MacBook's)
    /// and switches the headset to call mode, which also drops its music to
    /// call quality. Picking the headset in the menu still opens it.
    fn default_microphone() -> Option<String> {
        let system_default = cpal::default_host().default_input_device()?.name().ok()?;
        Some(core_audio::built_in_instead_of_bluetooth().unwrap_or(system_default))
    }

    /// Asks the microphone's thread to start capture `capture_id`; the
    /// answer says when it has.
    fn queue_start(
        messages: &Sender<Message>,
        capture_id: u32,
        on_audio: Channel<InvokeResponseBody>,
    ) -> Receiver<()> {
        let (started, heard) = mpsc::channel();
        let _ = messages.send(Message::Start {
            capture_id,
            on_audio,
            started,
        });
        heard
    }

    /// Waits up to 1 s for a queued start. False when the thread ended first
    /// (dropping the start, and with it the answer) or answered too late.
    fn began(heard: Receiver<()>) -> bool {
        heard.recv_timeout(Duration::from_secs(1)).is_ok()
    }

    /// The microphone's thread ignores a stop for a capture not running.
    pub fn stop(capture_id: u32, keep_tail: bool) -> Result<(), String> {
        let messages = OPEN
            .lock()
            .unwrap()
            .as_ref()
            .map(|open| open.messages.clone());
        let Some(messages) = messages else {
            return Ok(());
        };
        let (done, finished) = mpsc::channel();
        let stop = Message::Stop {
            capture_id,
            keep_tail,
            done,
        };
        let _ = messages.send(stop);
        match finished.recv_timeout(Duration::from_secs(1)) {
            Err(RecvTimeoutError::Timeout) => Err(format!(
                "The microphone did not confirm stopping capture {capture_id} within 1 s"
            )),
            // Disconnected: its thread has ended, sending the end message as it did.
            _ => Ok(()),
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
        let system_default = core_audio::system_default_input();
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
        // Unknown if it moved while the microphone opened: the next recording then opens it again.
        let system_default =
            system_default.filter(|&id| core_audio::system_default_input() == Some(id));
        Ok(OpenMicrophone {
            asked_for,
            system_default,
            started,
            messages,
        })
    }

    fn open(
        microphone: &str,
        messages: Sender<Message>,
    ) -> Result<(cpal::Stream, NativeMicrophoneStarted), String> {
        let host = cpal::default_host();
        let named = |name: &str| -> Result<Option<cpal::Device>, String> {
            Ok(host
                .input_devices()
                .map_err(|error| error.to_string())?
                .find(|device| device.name().ok().as_deref() == Some(name)))
        };
        let picked = if microphone == "default" {
            None
        } else {
            named(microphone)?
        };
        let fell_back = microphone != "default" && picked.is_none();
        let device = match picked {
            Some(device) => device,
            // "default", or a picked microphone that is gone: the system
            // default device itself (never the first of two with its name),
            // with the Mac's own microphone in place of a Bluetooth headset's.
            None => match core_audio::built_in_instead_of_bluetooth() {
                Some(name) => named(&name)?,
                None => None,
            }
            .or_else(|| host.default_input_device())
            .ok_or("No microphone found")?,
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
                ROOM_NOISE
                    .lock()
                    .unwrap()
                    .insert(device.to_string(), room_noise);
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
        let closed_because = loop {
            let (wait_until, timed_out) = if recording.is_some() {
                (
                    Some(Instant::now() + GONE_AFTER),
                    "it stopped sending sound",
                )
            } else {
                (close_at(idle_since), "ready time over")
            };
            let message = match wait_until {
                Some(time) => {
                    match inbox.recv_timeout(time.saturating_duration_since(Instant::now())) {
                        Ok(message) => message,
                        Err(RecvTimeoutError::Timeout) => break timed_out.to_string(),
                        Err(RecvTimeoutError::Disconnected) => break "app closing".to_string(),
                    }
                }
                None => match inbox.recv() {
                    Ok(message) => message,
                    Err(_) => break "app closing".to_string(),
                },
            };
            match message {
                Message::Samples(samples) => {
                    if let Some(recording) = recording.as_mut() {
                        recording.push(&samples);
                    }
                }
                Message::Start {
                    capture_id,
                    on_audio,
                    started,
                } => {
                    if let Some(earlier) = recording.take() {
                        earlier.end(false, device);
                    }
                    // The caller gave up waiting, and with it this capture.
                    if started.send(()).is_err() {
                        idle_since = Instant::now();
                        continue;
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
                }
                Message::Stop {
                    capture_id,
                    keep_tail,
                    done,
                } => {
                    if recording
                        .as_ref()
                        .is_some_and(|r| r.capture_id == capture_id)
                    {
                        recording
                            .take()
                            .expect("the recording")
                            .end(keep_tail, device);
                        idle_since = Instant::now();
                    }
                    let _ = done.send(());
                }
                // The loop works out the new closing time.
                Message::ReadyChanged => {}
                Message::Close => {
                    if let Some(replaced) = recording.take() {
                        replaced.end(false, device);
                    }
                    break "another microphone opened".to_string();
                }
                Message::Failed(error) => break format!("stream error={error}"),
            }
        };
        drop(stream);
        if let Some(recording) = recording {
            recording.end(true, device);
        }
        log_line!("microphone", "closed {device}: {closed_because}");
    }

    /// What cpal does not tell: how each microphone connects, and whether
    /// the lid is shut. Plain CoreAudio and IOKit calls.
    mod core_audio {
        use std::ffi::{c_char, c_void, CStr};

        #[repr(C)]
        struct Address {
            selector: u32,
            scope: u32,
            element: u32,
        }

        const fn code(name: &[u8; 4]) -> u32 {
            u32::from_be_bytes(*name)
        }
        const SYSTEM: u32 = 1;
        const GLOBAL: u32 = code(b"glob");
        const INPUT: u32 = code(b"inpt");
        const DEFAULT_INPUT: u32 = code(b"dIn ");
        const DEVICES: u32 = code(b"dev#");
        const STREAMS: u32 = code(b"stm#");
        const TRANSPORT: u32 = code(b"tran");
        /// The name cpal and the menu use.
        const NAME: u32 = code(b"lnam");
        const BUILT_IN: u32 = code(b"bltn");
        const BLUETOOTH: [u32; 2] = [code(b"blue"), code(b"blea")];
        const UTF8: u32 = 0x0800_0100;

        #[link(name = "CoreAudio", kind = "framework")]
        extern "C" {
            fn AudioObjectGetPropertyDataSize(
                object: u32,
                address: *const Address,
                qualifier_size: u32,
                qualifier: *const c_void,
                size: *mut u32,
            ) -> i32;
            fn AudioObjectGetPropertyData(
                object: u32,
                address: *const Address,
                qualifier_size: u32,
                qualifier: *const c_void,
                size: *mut u32,
                data: *mut c_void,
            ) -> i32;
        }
        #[link(name = "CoreFoundation", kind = "framework")]
        extern "C" {
            static kCFBooleanTrue: *const c_void;
            fn CFStringCreateWithCString(
                allocator: *const c_void,
                text: *const c_char,
                encoding: u32,
            ) -> *const c_void;
            fn CFStringGetCString(
                text: *const c_void,
                buffer: *mut c_char,
                size: isize,
                encoding: u32,
            ) -> u8;
            fn CFRelease(object: *const c_void);
        }
        #[link(name = "IOKit", kind = "framework")]
        extern "C" {
            fn IOServiceMatching(name: *const c_char) -> *mut c_void;
            fn IOServiceGetMatchingService(main_port: u32, matching: *mut c_void) -> u32;
            fn IORegistryEntryCreateCFProperty(
                entry: u32,
                key: *const c_void,
                allocator: *const c_void,
                options: u32,
            ) -> *const c_void;
            fn IOObjectRelease(object: u32) -> i32;
        }

        /// The name of the Mac's own microphone when the system default is a
        /// Bluetooth one; None otherwise, or with the lid shut, when the
        /// built-in microphone hears nothing.
        pub fn built_in_instead_of_bluetooth() -> Option<String> {
            let system_default = system_default_input()?;
            if !BLUETOOTH.contains(&transport(system_default)?) || lid_shut() {
                return None;
            }
            values::<u32>(SYSTEM, DEVICES, GLOBAL)
                .into_iter()
                .find(|&device| {
                    transport(device) == Some(BUILT_IN)
                        && !values::<u32>(device, STREAMS, INPUT).is_empty()
                })
                .and_then(name)
        }

        /// The system default input device's id.
        pub fn system_default_input() -> Option<u32> {
            values::<u32>(SYSTEM, DEFAULT_INPUT, GLOBAL).first().copied()
        }

        fn transport(device: u32) -> Option<u32> {
            values::<u32>(device, TRANSPORT, GLOBAL).first().copied()
        }

        fn name(device: u32) -> Option<String> {
            let text = values::<*const c_void>(device, NAME, GLOBAL)
                .first()
                .copied()?;
            let mut buffer = [0 as c_char; 256];
            // SAFETY: `text` is a CFString this call owns; it is released once read.
            let read = unsafe {
                let read =
                    CFStringGetCString(text, buffer.as_mut_ptr(), buffer.len() as isize, UTF8);
                CFRelease(text);
                read
            };
            // SAFETY: CFStringGetCString wrote a NUL-terminated string when it succeeded.
            (read != 0).then(|| {
                unsafe { CStr::from_ptr(buffer.as_ptr()) }
                    .to_string_lossy()
                    .into_owned()
            })
        }

        /// A property's values; empty when the object lacks it.
        fn values<T: Copy>(object: u32, selector: u32, scope: u32) -> Vec<T> {
            let address = Address {
                selector,
                scope,
                element: 0,
            };
            let mut size = 0u32;
            // SAFETY: plain CoreAudio calls; `values` holds `size` bytes for the second.
            unsafe {
                if AudioObjectGetPropertyDataSize(object, &address, 0, std::ptr::null(), &mut size)
                    != 0
                {
                    return Vec::new();
                }
                let mut values = Vec::<T>::with_capacity(size as usize / std::mem::size_of::<T>());
                if AudioObjectGetPropertyData(
                    object,
                    &address,
                    0,
                    std::ptr::null(),
                    &mut size,
                    values.as_mut_ptr().cast(),
                ) != 0
                {
                    return Vec::new();
                }
                values.set_len(size as usize / std::mem::size_of::<T>());
                values
            }
        }

        /// True with a MacBook's lid shut (IOPMrootDomain's AppleClamshellState).
        fn lid_shut() -> bool {
            // SAFETY: plain IOKit and CoreFoundation calls; each object made is released.
            unsafe {
                let root =
                    IOServiceGetMatchingService(0, IOServiceMatching(c"IOPMrootDomain".as_ptr()));
                if root == 0 {
                    return false;
                }
                let key = CFStringCreateWithCString(
                    std::ptr::null(),
                    c"AppleClamshellState".as_ptr(),
                    UTF8,
                );
                let state = IORegistryEntryCreateCFProperty(root, key, std::ptr::null(), 0);
                CFRelease(key);
                IOObjectRelease(root);
                if state.is_null() {
                    return false;
                }
                let shut = state == kCFBooleanTrue;
                CFRelease(state);
                shut
            }
        }

        #[cfg(test)]
        mod tests {
            /// Runs the real calls on this Mac: with a Bluetooth headset as the
            /// system default and the lid open, prints the built-in microphone.
            #[test]
            fn names_the_built_in_microphone_only_for_a_bluetooth_default() {
                let swap = super::built_in_instead_of_bluetooth();
                println!("lid_shut={} swap={swap:?}", super::lid_shut());
                if let Some(name) = swap {
                    assert!(
                        super::super::list().unwrap().contains(&name),
                        "{name} is not a cpal microphone"
                    );
                }
            }
        }
    }
}

#[cfg(not(all(target_os = "macos", feature = "native-microphone")))]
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

    pub fn stop(_: u32, _: bool) -> Result<(), String> {
        Ok(())
    }

    pub fn set_microphone_ready(_: openwhisper_core::settings::MicrophoneReady) {}

    pub fn list() -> Result<Vec<String>, String> {
        Err(MAC_ONLY.into())
    }
}
