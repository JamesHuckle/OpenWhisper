//! The macOS app's microphone thread. The app (src-tauri/src/native_microphone.rs)
//! opens the microphone and hands its sound here: each recording's samples
//! become gained 24 kHz PCM16 chunks for that recording's sink, the sound
//! between recordings is dropped, and the microphone closes when the
//! "microphone ready" setting says, when it stops sending sound or when it
//! fails. It needs neither cpal nor Tauri, so its tests run on any system.

use crate::log_line;
use crate::microphone_gain::MicrophoneGain;
use crate::pcm_resampler::{Pcm16Chunker, Resampler};
use crate::settings::MicrophoneReady;
use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long `MicrophoneReady::TwoMinutes` keeps the microphone open. Tests use a short one.
const READY_FOR: Duration = if cfg!(test) {
    Duration::from_millis(200)
} else {
    Duration::from_secs(120)
};
/// A recording's microphone that sends nothing for this long has gone: an
/// open one sends sound many times a second, and cpal reports the loss
/// only of a microphone picked by name, not of the system default. Tests
/// use a short one.
const GONE_AFTER: Duration = if cfg!(test) {
    Duration::from_millis(100)
} else {
    Duration::from_secs(3)
};

/// Where a recording's PCM16 chunks go; an empty one follows the last.
pub type AudioSink = Box<dyn Fn(Vec<u8>) + Send>;

pub enum Message {
    /// Mono samples at the microphone's own rate, from the audio thread.
    Samples(Vec<f32>),
    /// Starts sending the sound to `sink`, ending a running capture
    /// without its tail; `started` hears back once it does.
    Start {
        capture_id: u32,
        /// The window's page load that asked for it.
        page: u64,
        sink: AudioSink,
        started: Sender<()>,
    },
    Stop {
        capture_id: u32,
        keep_tail: bool,
        done: Sender<()>,
    },
    /// The window's page load `page` began: a capture an earlier page
    /// started ends without its tail.
    PageReloaded { page: u64 },
    /// The "microphone ready" setting changed.
    ReadyChanged,
    /// Another microphone is opened instead; a capture running ends
    /// without its tail.
    Close,
    /// The microphone failed; it closes.
    Failed(String),
}

static READY: Mutex<MicrophoneReady> = Mutex::new(MicrophoneReady::TwoMinutes);
/// The room noise each microphone's last recording measured, by name.
static ROOM_NOISE: Mutex<BTreeMap<String, f32>> = Mutex::new(BTreeMap::new());

/// Sets how long the microphone stays open after a dictation; an open
/// microphone's thread reads it again on `Message::ReadyChanged`.
pub fn set_ready(ready: MicrophoneReady) {
    *READY.lock().unwrap() = ready;
}

/// One dictation's audio: the microphone's own samples turned into gained
/// 24 kHz PCM16 chunks and sent to its sink.
struct Recording {
    capture_id: u32,
    page: u64,
    sink: AudioSink,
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
        (self.sink)(chunk);
    }
}

/// Until when the thread waits for a message, and why the microphone closes
/// if none comes by then: a recording's microphone has gone, or an open one
/// with nothing to record has stayed as long as the setting says.
fn wait_until(recording_running: bool, idle_since: Instant) -> (Option<Instant>, &'static str) {
    if recording_running {
        return (
            Some(Instant::now() + GONE_AFTER),
            "it stopped sending sound",
        );
    }
    let close_at = match *READY.lock().unwrap() {
        MicrophoneReady::Off => Some(idle_since),
        MicrophoneReady::TwoMinutes => Some(idle_since + READY_FOR),
        MicrophoneReady::Always => None,
    };
    (close_at, "ready time over")
}

/// Sends each recording's audio while the microphone is open, and drops the
/// sound between recordings; closes the microphone (drops `stream`) when the
/// setting says or it fails, and returns why it closed.
pub fn send_audio<Stream>(
    stream: Stream,
    sample_rate: u32,
    device: &str,
    inbox: Receiver<Message>,
) -> String {
    let mut recording: Option<Recording> = None;
    let mut idle_since = Instant::now();
    let closed_because = loop {
        let (deadline, timed_out) = wait_until(recording.is_some(), idle_since);
        let received = match deadline {
            Some(time) => inbox.recv_timeout(time.saturating_duration_since(Instant::now())),
            None => inbox.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let message = match received {
            Ok(message) => message,
            Err(RecvTimeoutError::Timeout) => break timed_out.to_string(),
            Err(RecvTimeoutError::Disconnected) => break "app closing".to_string(),
        };
        match message {
            Message::Samples(samples) => {
                if let Some(recording) = recording.as_mut() {
                    recording.push(&samples);
                }
            }
            Message::Start {
                capture_id,
                page,
                sink,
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
                    page,
                    sink,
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
                if let Some(stopped) = recording.take_if(|r| r.capture_id == capture_id) {
                    stopped.end(keep_tail, device);
                    idle_since = Instant::now();
                }
                let _ = done.send(());
            }
            Message::PageReloaded { page } => {
                if let Some(left_open) = recording.take_if(|r| r.page < page) {
                    left_open.end(false, device);
                    idle_since = Instant::now();
                }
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
    closed_because
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pcm_resampler::PCM_CHUNK_FRAMES;
    use std::sync::mpsc;

    /// Queues capture `capture_id`'s start, from the page load of that number:
    /// gives what its sink gets and the start's answer.
    fn start(messages: &Sender<Message>, capture_id: u32) -> (Receiver<Vec<u8>>, Receiver<()>) {
        let (chunks, received) = mpsc::channel();
        let (started, heard) = mpsc::channel();
        let sink: AudioSink = Box::new(move |chunk| {
            let _ = chunks.send(chunk);
        });
        messages
            .send(Message::Start {
                capture_id,
                page: capture_id.into(),
                sink,
                started,
            })
            .unwrap();
        (received, heard)
    }

    fn stop(messages: &Sender<Message>, capture_id: u32, keep_tail: bool) -> Receiver<()> {
        let (done, finished) = mpsc::channel();
        let stop = Message::Stop {
            capture_id,
            keep_tail,
            done,
        };
        messages.send(stop).unwrap();
        finished
    }

    /// Half a second of a tone at 48 kHz: 24,000 bytes at 24 kHz.
    fn sound(messages: &Sender<Message>) {
        let tone = (0..24_000).map(|i| (i as f32 * 0.05).sin() * 0.1);
        messages.send(Message::Samples(tone.collect())).unwrap();
    }

    /// Runs the thread on the queued messages, as the app closes after them.
    fn run(messages: Sender<Message>, inbox: Receiver<Message>) -> String {
        drop(messages);
        send_audio((), 48_000, "test microphone", inbox)
    }

    /// The PCM bytes a sink got, when one empty end message came after them.
    fn recorded(chunks: Receiver<Vec<u8>>) -> Option<usize> {
        let chunks: Vec<_> = chunks.try_iter().collect();
        let (end, sound) = chunks.split_last()?;
        (end.is_empty() && sound.iter().all(|chunk| !chunk.is_empty()))
            .then(|| sound.iter().map(Vec::len).sum())
    }

    /// Whether `bytes` of sound ended without its tail: only whole chunks were sent.
    fn without_tail(bytes: usize) -> bool {
        bytes > 0 && bytes % (PCM_CHUNK_FRAMES * 2) == 0
    }

    #[test]
    fn a_stop_with_its_tail_sends_all_the_sound_then_the_end() {
        let (messages, inbox) = mpsc::channel();
        let (chunks, started) = start(&messages, 1);
        sound(&messages);
        let done = stop(&messages, 1, true);
        assert_eq!(run(messages, inbox), "app closing");
        assert!(started.try_recv().is_ok() && done.try_recv().is_ok());
        assert!(recorded(chunks).unwrap().abs_diff(24_000) < 100);
    }

    #[test]
    fn a_stop_for_another_capture_is_answered_and_recording_goes_on() {
        let (messages, inbox) = mpsc::channel();
        let (chunks, _started) = start(&messages, 1);
        let done = stop(&messages, 2, true);
        sound(&messages);
        run(messages, inbox);
        assert!(done.try_recv().is_ok());
        // Ended as the app closes, with its tail.
        assert!(recorded(chunks).unwrap().abs_diff(24_000) < 100);
    }

    #[test]
    fn a_second_start_ends_the_first_capture_without_its_tail() {
        let (messages, inbox) = mpsc::channel();
        let (first, _started) = start(&messages, 1);
        sound(&messages);
        let (second, _started) = start(&messages, 2);
        sound(&messages);
        run(messages, inbox);
        assert!(without_tail(recorded(first).unwrap()));
        assert!(recorded(second).unwrap().abs_diff(24_000) < 100);
    }

    #[test]
    fn a_microphone_that_stops_sending_sound_ends_the_recording() {
        let (messages, inbox) = mpsc::channel();
        let (chunks, _started) = start(&messages, 1);
        sound(&messages);
        let began = Instant::now();
        let closed = send_audio((), 48_000, "test microphone", inbox);
        assert_eq!(closed, "it stopped sending sound");
        assert!(began.elapsed() >= GONE_AFTER);
        assert!(recorded(chunks).unwrap().abs_diff(24_000) < 100);
        drop(messages);
    }

    #[test]
    fn a_close_or_a_stop_without_its_tail_drops_the_tail_and_a_failure_keeps_it() {
        // What capture 1's sink got, and why the thread closed, when `end` follows its sound.
        let ended_by = |end: Message| {
            let (messages, inbox) = mpsc::channel();
            let (chunks, _started) = start(&messages, 1);
            sound(&messages);
            messages.send(end).unwrap();
            let closed = run(messages, inbox);
            (recorded(chunks).unwrap(), closed)
        };
        let done = mpsc::channel().0;
        let (bytes, closed) = ended_by(Message::Stop {
            capture_id: 1,
            keep_tail: false,
            done,
        });
        assert!(without_tail(bytes) && closed == "app closing");
        let (bytes, closed) = ended_by(Message::Close);
        assert!(without_tail(bytes) && closed == "another microphone opened");
        let (bytes, closed) = ended_by(Message::Failed("x".into()));
        assert!(bytes.abs_diff(24_000) < 100 && closed == "stream error=x");
    }

    #[test]
    fn an_idle_microphone_closes_as_the_ready_setting_says() {
        // The only test that changes the setting; the others never wait idle.
        let open = |inbox: Receiver<Message>| {
            std::thread::spawn(|| {
                (
                    send_audio((), 48_000, "test microphone", inbox),
                    Instant::now(),
                )
            })
        };
        // Two minutes, the default: READY_FOR after the last recording stopped.
        let (messages, inbox) = mpsc::channel();
        let thread = open(inbox);
        std::thread::sleep(READY_FOR / 4);
        let (_chunks, _started) = start(&messages, 1);
        let stopped = Instant::now();
        stop(&messages, 1, true);
        std::thread::sleep(READY_FOR * 2);
        assert!(thread.is_finished());
        let (closed, at) = thread.join().unwrap();
        assert!(closed == "ready time over" && at - stopped >= READY_FOR);

        set_ready(MicrophoneReady::Off);
        let (_messages, inbox) = mpsc::channel();
        let began = Instant::now();
        assert_eq!(
            send_audio((), 48_000, "test microphone", inbox),
            "ready time over"
        );
        assert!(began.elapsed() < READY_FOR);

        // A reload ends the old page's recording, so the setting closes the microphone.
        let (messages, inbox) = mpsc::channel();
        let (chunks, _started) = start(&messages, 1);
        sound(&messages);
        messages.send(Message::PageReloaded { page: 2 }).unwrap();
        assert_eq!(
            send_audio((), 48_000, "test microphone", inbox),
            "ready time over"
        );
        assert!(without_tail(recorded(chunks).unwrap()));

        // Always, until the setting changes, after a reload too.
        set_ready(MicrophoneReady::Always);
        let (messages, inbox) = mpsc::channel();
        let (_chunks, _started) = start(&messages, 1);
        messages.send(Message::PageReloaded { page: 2 }).unwrap();
        let thread = open(inbox);
        std::thread::sleep(READY_FOR * 2);
        assert!(!thread.is_finished());
        set_ready(MicrophoneReady::Off);
        messages.send(Message::ReadyChanged).unwrap();
        std::thread::sleep(READY_FOR);
        assert!(thread.is_finished() && thread.join().unwrap().0 == "ready time over");
        set_ready(MicrophoneReady::TwoMinutes);
    }

    #[test]
    fn a_late_reload_message_leaves_the_new_pages_recording_running() {
        let (messages, inbox) = mpsc::channel();
        let (chunks, _started) = start(&messages, 2);
        messages.send(Message::PageReloaded { page: 2 }).unwrap();
        sound(&messages);
        run(messages, inbox);
        assert!(recorded(chunks).unwrap().abs_diff(24_000) < 100);
    }

    #[test]
    fn a_start_its_caller_gave_up_on_records_nothing() {
        let (messages, inbox) = mpsc::channel();
        let (chunks, started) = start(&messages, 1);
        drop(started);
        sound(&messages);
        run(messages, inbox);
        assert_eq!(chunks.try_iter().count(), 0);
    }
}
