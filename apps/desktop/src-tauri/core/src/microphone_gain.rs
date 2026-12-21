//! Brings the macOS native microphone's raw sound up to a steady speech level.
//!
//! WebKit's capture used Apple's automatic gain and noise suppression. The raw
//! CoreAudio input (src-tauri/src/native_microphone.rs) is much quieter: on
//! 10 Dec 2026 the same spoken sentence measured -53 dBFS raw against -30 dBFS
//! through Apple's gain (loudest 10% of 50 ms windows), and without a gain
//! James saw a tiny waveform. Its room noise is loud for that level: 5 s of
//! silence on the MacBook's built-in microphone measured 10 ms blocks at
//! p50 -57, p99 -49 dBFS with peaks of -43 dBFS (16-bit 220), already above
//! `silent_pcm_peak` (100, audio_rules.rs).
//!
//! So speech and room noise are told apart against a running noise estimate,
//! not a fixed level: speech is raised toward TARGET_RMS, peaks never pass
//! PEAK_LIMIT, and noise between words and in a silent recording is turned
//! down by NOISE_GAIN, so a silent recording still reads as silent. The
//! output runs LOOKAHEAD_BLOCKS behind, so the gain is already open when a
//! word starts. A word spoken the moment recording starts has no quiet
//! before it to measure, so until SEED_BLOCKS of room have been measured
//! the noise estimate is at most the room noise the last recording measured
//! (or DEFAULT_ROOM_NOISE), and speech heard against it is not measured.

use std::collections::VecDeque;

/// Speech level aimed for: -20 dBFS.
const TARGET_RMS: f32 = 0.1;
/// The most gain ever applied: +30 dB.
const MAX_GAIN: f32 = 31.6;
/// Gain before any speech is heard: +20 dB, about the measured gap, so the
/// first word is already near the target.
pub const START_GAIN: f32 = 10.0;
/// Room noise is turned down 20 dB: the measured -43 dBFS noise peaks end
/// near 16-bit 22, well under `silent_pcm_peak`.
const NOISE_GAIN: f32 = 0.1;
/// Blocks quieter than this (-70 dBFS) are never speech, and do not count
/// as room noise: a closed microphone's first 150-320 ms are zeros, far
/// below its room.
/// After such a block the microphone fades in (-84, -68, -65 dBFS in 10 ms
/// steps against a -57 dBFS room, 10 Dec 2026), so the next 100 ms do not
/// count as room noise either.
const FADE_IN_BLOCKS: u32 = 10;
const NOISE_FLOOR_RMS: f32 = 0.000_316;
/// Sound this far above the noise estimate is speech: 4 times, +12 dB.
const SPEECH_OVER_NOISE: f32 = 4.0;
/// Room noise assumed before any recording has measured it: -57 dBFS, the
/// built-in microphone's level on 10 Dec 2026.
const DEFAULT_ROOM_NOISE: f32 = 0.0014;
/// How long the last recording's room noise counts: until 500 ms of room
/// is measured, so neither a microphone's silent start nor a long first
/// phrase uses it up, but for at most NOISE_WINDOW_BLOCKS of sound, so a
/// room much louder than the last is not taken for speech for ever.
const SEED_BLOCKS: usize = 50;
/// The noise estimate is the quietest smoothed level of the last 3 s.
const NOISE_WINDOW_BLOCKS: usize = 300;
/// How much of each new block's power the smoothed level takes (about 30 ms).
const LEVEL_SMOOTHING: f32 = 0.3;
/// The gain stays open 250 ms after the last speech, for word endings.
const HOLD_BLOCKS: u32 = 25;
/// The gain opens 30 ms before speech is heard, for soft word starts.
const LOOKAHEAD_BLOCKS: usize = 3;
/// No output sample passes this, so speech never clips.
const PEAK_LIMIT: f32 = 0.9;
/// 10 ms at the 24 kHz upload rate.
const BLOCK: usize = 240;
/// The gain rises at most 6 dB per second and falls at most 30 dB per second.
const RISE_PER_BLOCK: f32 = 1.006_932;
const FALL_PER_BLOCK: f32 = 0.966_051;

struct Block {
    samples: Vec<f32>,
    rms: f32,
    peak: f32,
    speech: bool,
    open: bool,
}

pub struct MicrophoneGain {
    /// The gain speech gets now.
    gain: f32,
    /// The gain applied at the end of the last block, where the next one starts.
    applied: f32,
    /// Samples waiting to fill a block.
    pending: Vec<f32>,
    /// Blocks heard but not yet sent out, oldest first.
    waiting: VecDeque<Block>,
    /// Blocks the gain stays open for after the last speech.
    hold: u32,
    /// Tells this recording's speech from its room noise.
    noise: RoomNoise,
}

/// Tells speech from room noise against a running estimate of the room's noise.
struct RoomNoise {
    /// Smoothed power of the latest blocks.
    smoothed_power: Option<f32>,
    /// Smoothed levels above NOISE_FLOOR_RMS, of up to the last
    /// NOISE_WINDOW_BLOCKS blocks.
    recent_levels: VecDeque<f32>,
    /// The room noise known before this recording.
    seed_noise: f32,
    /// Blocks heard so far.
    blocks_heard: usize,
    /// Blocks since the last one under NOISE_FLOOR_RMS.
    blocks_live: u32,
    /// Blocks heard past a fade-in, which could be measured as room noise.
    blocks_measurable: usize,
    /// The quietest level taken for speech against the seed and so not
    /// measured: the room's level if the seed runs out first.
    seeded_speech_quietest: f32,
    /// The quietest smoothed level of this whole recording.
    quietest: f32,
}

impl Default for MicrophoneGain {
    fn default() -> Self {
        Self::new(None)
    }
}

impl MicrophoneGain {
    /// `room_noise` is what [`Self::room_noise`] gave for the last recording
    /// from the same microphone.
    pub fn new(room_noise: Option<f32>) -> Self {
        Self {
            gain: START_GAIN,
            applied: NOISE_GAIN,
            pending: Vec::with_capacity(BLOCK),
            waiting: VecDeque::new(),
            hold: 0,
            noise: RoomNoise::new(room_noise),
        }
    }

    /// The room noise this recording measured, once it has heard 1 s.
    pub fn room_noise(&self) -> Option<f32> {
        self.noise.room_noise()
    }

    /// The gain speech gets now, in dB.
    pub fn gain_db(&self) -> f32 {
        20.0 * self.gain.log10()
    }

    /// Adds samples and appends every gained sample whose block is decided.
    pub fn push(&mut self, input: &[f32], output: &mut Vec<f32>) {
        for &sample in input {
            self.pending.push(sample);
            if self.pending.len() == BLOCK {
                self.hear_block(output);
            }
        }
    }

    /// Appends every sample still held back.
    pub fn finish(&mut self, output: &mut Vec<f32>) {
        if !self.pending.is_empty() {
            self.hear_block(output);
        }
        while let Some(block) = self.waiting.pop_front() {
            self.send_block(block, output);
        }
    }

    fn hear_block(&mut self, output: &mut Vec<f32>) {
        let samples = std::mem::replace(&mut self.pending, Vec::with_capacity(BLOCK));
        let power = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
        let speech = self.noise.hear(power);
        if speech {
            self.hold = HOLD_BLOCKS;
            for earlier in &mut self.waiting {
                earlier.open = true;
            }
        } else {
            self.hold = self.hold.saturating_sub(1);
        }
        self.waiting.push_back(Block {
            rms: power.sqrt(),
            peak: samples.iter().fold(0.0_f32, |most, s| most.max(s.abs())),
            samples,
            speech,
            open: speech || self.hold > 0,
        });
        if self.waiting.len() > LOOKAHEAD_BLOCKS {
            let block = self.waiting.pop_front().expect("a waiting block");
            self.send_block(block, output);
        }
    }

    fn send_block(&mut self, block: Block, output: &mut Vec<f32>) {
        if block.speech {
            let wanted = (TARGET_RMS / block.rms).clamp(1.0, MAX_GAIN);
            self.gain = if wanted > self.gain {
                (self.gain * RISE_PER_BLOCK).min(wanted)
            } else {
                (self.gain * FALL_PER_BLOCK).max(wanted)
            };
        }
        let target = if block.open {
            if block.peak * self.gain > PEAK_LIMIT {
                self.gain = PEAK_LIMIT / block.peak;
            }
            self.gain
        } else {
            NOISE_GAIN
        };
        // Glides from the last block's gain so a change never clicks; a block
        // that would clip starts at its own, lower gain.
        let start = if block.peak * self.applied > PEAK_LIMIT {
            target
        } else {
            self.applied
        };
        let count = block.samples.len() as f32;
        output.extend(block.samples.iter().enumerate().map(|(index, sample)| {
            let gain = start + (target - start) * (index as f32 + 1.0) / count;
            sample * gain
        }));
        self.applied = target;
    }
}

impl RoomNoise {
    fn new(room_noise: Option<f32>) -> Self {
        Self {
            smoothed_power: None,
            recent_levels: VecDeque::with_capacity(NOISE_WINDOW_BLOCKS),
            seed_noise: room_noise.unwrap_or(DEFAULT_ROOM_NOISE),
            blocks_heard: 0,
            blocks_live: 0,
            blocks_measurable: 0,
            seeded_speech_quietest: f32::MAX,
            quietest: f32::MAX,
        }
    }

    fn room_noise(&self) -> Option<f32> {
        (self.blocks_heard >= 100 && self.quietest < f32::MAX).then_some(self.quietest)
    }

    /// Hears a block of this mean power and says whether it is speech.
    fn hear(&mut self, power: f32) -> bool {
        let level = self.smoothed_level(power);
        let measurable = self.count_block(power);
        let seeded = self.seeded();
        let noise = self.noise_estimate(seeded);
        let speech = level > NOISE_FLOOR_RMS && level > noise * SPEECH_OVER_NOISE;
        if measurable && seeded && speech {
            self.seeded_speech_quietest = self.seeded_speech_quietest.min(level);
        } else if measurable {
            self.measure(level);
        }
        speech
    }

    /// Runs before `count_block`: it reads `blocks_live` from before this block.
    fn smoothed_level(&mut self, power: f32) -> f32 {
        // Smoothing starts afresh after a dead block, so it does not fade in.
        let smoothed = match self.smoothed_power {
            Some(last) if self.blocks_live > 0 => last + LEVEL_SMOOTHING * (power - last),
            _ => power,
        };
        self.smoothed_power = Some(smoothed);
        smoothed.sqrt()
    }

    /// Counts the block and says whether it could be measured as room noise.
    fn count_block(&mut self, power: f32) -> bool {
        self.blocks_live = if power.sqrt() < NOISE_FLOOR_RMS {
            0
        } else {
            self.blocks_live + 1
        };
        let measurable = self.blocks_live > FADE_IN_BLOCKS;
        self.blocks_heard += 1;
        self.blocks_measurable += measurable as usize;
        measurable
    }

    /// Whether the last recording's room noise still caps the estimate.
    fn seeded(&self) -> bool {
        self.recent_levels.len() < SEED_BLOCKS && self.blocks_measurable <= NOISE_WINDOW_BLOCKS
    }

    fn noise_estimate(&mut self, seeded: bool) -> f32 {
        // A room louder than the last one counts from the seed's end with the
        // quietest level heard meanwhile, not with what is heard at its end,
        // which may be speech.
        if !seeded && self.seeded_speech_quietest < f32::MAX {
            self.measure(self.seeded_speech_quietest);
            self.seeded_speech_quietest = f32::MAX;
        }
        let noise = self.recent_levels.iter().copied().fold(f32::MAX, f32::min);
        if seeded {
            noise.min(self.seed_noise)
        } else {
            noise
        }
    }

    fn measure(&mut self, level: f32) {
        if self.recent_levels.len() == NOISE_WINDOW_BLOCKS {
            self.recent_levels.pop_front();
        }
        self.recent_levels.push_back(level);
        self.quietest = self.quietest.min(level);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f32 = 24_000.0;
    /// About the room noise measured on 10 Dec 2026: -57 dBFS.
    const ROOM_NOISE: f32 = 0.0014;

    fn tone(peak: f32, seconds: f32) -> Vec<f32> {
        (0..(RATE * seconds) as usize)
            .map(|i| peak * (2.0 * std::f32::consts::PI * 300.0 * i as f32 / RATE).sin())
            .collect()
    }

    /// Steady random room noise with the given RMS level.
    fn noise(rms: f32, seconds: f32) -> Vec<f32> {
        let mut state: u32 = 12345;
        (0..(RATE * seconds) as usize)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                // Uniform noise in -1..1 has an RMS of 1/sqrt(3).
                rms * 3.0_f32.sqrt() * ((state >> 8) as f32 / (1 << 23) as f32 - 1.0)
            })
            .collect()
    }

    /// Words of `peak` loudness: 300 ms of tone, then 100 ms of room noise.
    fn speech(peak: f32, seconds: f32) -> Vec<f32> {
        let words = (seconds / 0.4) as usize;
        let mut samples = Vec::new();
        for _ in 0..words {
            samples.extend(add(&tone(peak, 0.3), &noise(ROOM_NOISE, 0.3)));
            samples.extend(noise(ROOM_NOISE, 0.1));
        }
        samples
    }

    fn add(one: &[f32], other: &[f32]) -> Vec<f32> {
        one.iter().zip(other).map(|(a, b)| a + b).collect()
    }

    fn gained(input: &[f32], piece: usize) -> Vec<f32> {
        let mut gain = MicrophoneGain::default();
        let mut output = Vec::new();
        for part in input.chunks(piece) {
            gain.push(part, &mut output);
        }
        gain.finish(&mut output);
        output
    }

    fn peak(samples: &[f32]) -> f32 {
        samples.iter().fold(0.0, |most, s| most.max(s.abs()))
    }

    fn rms_db(samples: &[f32]) -> f32 {
        20.0 * (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32)
            .sqrt()
            .log10()
    }

    fn seconds(samples: &[f32], from: f32, to: f32) -> &[f32] {
        &samples[(from * RATE) as usize..(to * RATE) as usize]
    }

    #[test]
    fn raises_quiet_speech_to_the_target_level() {
        // About the raw speech level measured on 10 Dec 2026, after 1 s of room.
        let input = [noise(ROOM_NOISE, 1.0), speech(0.02, 4.0)].concat();
        let output = gained(&input, 512);
        // The middle of the last word.
        let level = rms_db(seconds(&output, 4.65, 4.95));
        assert!((-21.0..=-19.0).contains(&level), "level {level} dB");
    }

    #[test]
    fn gives_the_first_word_the_start_gain_from_its_first_sample() {
        let input = [noise(ROOM_NOISE, 1.0), speech(0.01, 0.4)].concat();
        let output = gained(&input, 512);
        // The first 10 ms of the word, which the look-ahead opens for.
        let gain = rms_db(seconds(&output, 1.0, 1.01)) - rms_db(seconds(&input, 1.0, 1.01));
        assert!((19.0..=21.0).contains(&gain), "gain {gain} dB");
    }

    #[test]
    fn hears_a_long_phrase_spoken_the_moment_recording_starts() {
        // Also once a slow microphone's zeros end, 600 ms in.
        for zeros in [0.0, 0.6] {
            let phrase = add(&tone(0.01, 1.5), &noise(ROOM_NOISE, 1.5));
            let input = [vec![0.0; (RATE * zeros) as usize], phrase].concat();
            let output = gained(&input, 512);
            for (from, to) in [(0.05, 0.25), (1.0, 1.4)] {
                let part = |samples| rms_db(seconds(samples, zeros + from, zeros + to));
                let gain = part(&output) - part(&input);
                assert!(
                    gain > 15.0,
                    "{zeros} s of zeros, at {from} s: gain {gain} dB"
                );
            }
        }
    }

    #[test]
    fn ignores_the_microphones_silent_start_and_fade_in() {
        // As measured: a blip, zeros, then a fade-in to the room.
        let fade_in: Vec<f32> = [0.000_06, 0.000_4, 0.000_56]
            .iter()
            .flat_map(|&level| noise(level, 0.01))
            .collect();
        let input = [
            noise(ROOM_NOISE, 0.02),
            vec![0.0; 4800],
            fade_in,
            noise(ROOM_NOISE, 3.0),
        ]
        .concat();
        let mut gain = MicrophoneGain::default();
        let mut output = Vec::new();
        gain.push(&input, &mut output);
        gain.finish(&mut output);
        let peak_16_bit = peak(&output) * 32768.0;
        assert!(peak_16_bit < 100.0, "16-bit peak {peak_16_bit}");
        let room_db = 20.0 * gain.room_noise().unwrap().log10();
        assert!(room_db > -62.0, "room noise {room_db} dBFS");
    }

    #[test]
    fn hears_a_sound_straight_after_the_microphones_zeros_at_its_own_level() {
        // Smoothing starts afresh after a dead block, so a 20 ms sound about 5
        // times the assumed room is speech from its first block, not faded in.
        let input = [vec![0.0; 4800], tone(0.0105, 0.02), vec![0.0; 2400]].concat();
        let output = gained(&input, 512);
        let part = |samples| rms_db(seconds(samples, 0.2, 0.22));
        let gain = part(&output) - part(&input);
        assert!(gain > 15.0, "gain {gain} dB");
    }

    #[test]
    fn never_clips_loud_speech() {
        for loudness in [0.1, 0.5, 1.0] {
            let output = gained(&speech(loudness, 2.0), 300);
            assert!(
                peak(&output) <= PEAK_LIMIT + 1e-4,
                "loudness {loudness}: peak {}",
                peak(&output)
            );
        }
    }

    #[test]
    fn turns_room_noise_down_so_silence_stays_silent() {
        // Noisier than the loudest room measured: -47 dBFS RMS.
        let output = gained(&noise(0.0045, 5.0), 512);
        // The silence check: 16-bit peak below 100.
        let peak_16_bit = peak(&output) * 32768.0;
        assert!(peak_16_bit < 100.0, "16-bit peak {peak_16_bit}");
    }

    #[test]
    fn learns_a_room_much_louder_than_the_last_one() {
        // -42 dBFS, 15 dB over the assumed room, so taken for speech at first.
        let mut gain = MicrophoneGain::default();
        let mut output = Vec::new();
        gain.push(&noise(0.008, 5.0), &mut output);
        gain.finish(&mut output);
        let peak_16_bit = peak(seconds(&output, 4.0, 5.0)) * 32768.0;
        assert!(peak_16_bit < 100.0, "16-bit peak {peak_16_bit}");
        assert!(gain.room_noise().unwrap() > 0.007);
    }

    #[test]
    fn hears_a_phrase_begun_as_the_seed_for_a_louder_room_runs_out() {
        // -42 dBFS room, then a phrase at -28 settling to -29 dBFS from 3.0 s,
        // just before the seed runs out at 3.11 s.
        let room = 0.008;
        let rms_peak = std::f32::consts::SQRT_2;
        let phrase = [tone(0.040 * rms_peak, 0.2), tone(0.034 * rms_peak, 1.5)].concat();
        let input = [noise(room, 3.0), add(&phrase, &noise(room, 1.7))].concat();
        let output = gained(&input, 512);
        let part = |samples| rms_db(seconds(samples, 4.0, 4.6));
        let gain = part(&output) - part(&input);
        assert!(gain > 0.0, "gain {gain} dB");
    }

    #[test]
    fn turns_room_noise_down_between_sentences() {
        let input = [speech(0.02, 2.0), noise(ROOM_NOISE, 2.0)].concat();
        let output = gained(&input, 512);
        let pause = rms_db(seconds(&output, 3.0, 4.0)) - rms_db(seconds(&input, 3.0, 4.0));
        assert!((pause + 20.0).abs() < 0.5, "pause gain {pause} dB");
    }

    #[test]
    fn gives_the_same_sound_whatever_the_size_of_the_pieces() {
        let input = speech(0.03, 1.6);
        assert_eq!(gained(&input, input.len()), gained(&input, 333));
    }

    #[test]
    fn keeps_every_sample() {
        let input = [speech(0.03, 1.2), tone(0.03, 0.034)].concat();
        assert_eq!(gained(&input, 512).len(), input.len());
    }
}
