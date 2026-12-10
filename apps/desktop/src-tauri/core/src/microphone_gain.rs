//! Brings the macOS native microphone's raw sound up to a steady speech level.
//!
//! WebKit's capture used Apple's automatic gain. The raw CoreAudio input
//! (src-tauri/src/native_microphone.rs) is much quieter: on 10 Dec 2026 the
//! same spoken sentence measured -53 dBFS raw against -30 dBFS through
//! Apple's gain (loudest 10% of 50 ms windows), and without a gain James saw
//! a tiny waveform. Speech is raised toward TARGET_RMS, peaks never pass
//! PEAK_LIMIT, and room noise between words is left as it is, so a silent
//! recording still reads as silent (`silent_pcm_peak` in audio_rules.rs).

/// Speech level aimed for: -20 dBFS.
const TARGET_RMS: f32 = 0.1;
/// The most gain ever applied: +30 dB.
const MAX_GAIN: f32 = 31.6;
/// Gain before any speech is heard: +20 dB, about the measured gap, so the
/// first word is already near the target.
pub const START_GAIN: f32 = 10.0;
/// Blocks quieter than this (-70 dBFS) are room noise: left ungained, and
/// they do not move the gain.
const NOISE_FLOOR_RMS: f32 = 0.000_316;
/// No output sample passes this, so speech never clips.
const PEAK_LIMIT: f32 = 0.9;
/// 10 ms at the 24 kHz upload rate.
const BLOCK: usize = 240;
/// The gain rises at most 6 dB per second and falls at most 30 dB per second.
const RISE_PER_BLOCK: f32 = 1.006_932;
const FALL_PER_BLOCK: f32 = 0.966_051;

pub struct MicrophoneGain {
    /// The gain speech gets now.
    gain: f32,
    /// The gain applied at the end of the last block, where the next one starts.
    applied: f32,
    /// Samples waiting to fill a block.
    pending: Vec<f32>,
}

impl Default for MicrophoneGain {
    fn default() -> Self {
        Self {
            gain: START_GAIN,
            applied: 1.0,
            pending: Vec::with_capacity(BLOCK),
        }
    }
}

impl MicrophoneGain {
    /// The gain speech gets now, in dB.
    pub fn gain_db(&self) -> f32 {
        20.0 * self.gain.log10()
    }

    /// Adds samples and appends every gained sample whose block is complete.
    pub fn push(&mut self, input: &[f32], output: &mut Vec<f32>) {
        for &sample in input {
            self.pending.push(sample);
            if self.pending.len() == BLOCK {
                self.gain_block(output);
            }
        }
    }

    /// Appends the samples still waiting for a full block.
    pub fn finish(&mut self, output: &mut Vec<f32>) {
        if !self.pending.is_empty() {
            self.gain_block(output);
        }
    }

    fn gain_block(&mut self, output: &mut Vec<f32>) {
        let block = std::mem::take(&mut self.pending);
        let rms = (block.iter().map(|s| s * s).sum::<f32>() / block.len() as f32).sqrt();
        let peak = block.iter().fold(0.0_f32, |most, s| most.max(s.abs()));
        let target = if rms < NOISE_FLOOR_RMS {
            1.0
        } else {
            let wanted = (TARGET_RMS / rms).clamp(1.0, MAX_GAIN);
            self.gain = if wanted > self.gain {
                (self.gain * RISE_PER_BLOCK).min(wanted)
            } else {
                (self.gain * FALL_PER_BLOCK).max(wanted)
            };
            if peak * self.gain > PEAK_LIMIT {
                self.gain = PEAK_LIMIT / peak;
            }
            self.gain
        };
        // Glides from the last block's gain so a change never clicks; a block
        // that would clip starts at its own, lower gain.
        let start = if peak * self.applied > PEAK_LIMIT {
            target
        } else {
            self.applied
        };
        let count = block.len() as f32;
        output.extend(block.iter().enumerate().map(|(index, sample)| {
            let gain = start + (target - start) * (index as f32 + 1.0) / count;
            sample * gain
        }));
        self.applied = target;
        self.pending = block;
        self.pending.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f32 = 24_000.0;

    fn tone(peak: f32, seconds: f32) -> Vec<f32> {
        (0..(RATE * seconds) as usize)
            .map(|i| peak * (2.0 * std::f32::consts::PI * 300.0 * i as f32 / RATE).sin())
            .collect()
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

    #[test]
    fn raises_quiet_speech_to_the_target_level() {
        // About the raw level measured on 10 Dec 2026.
        let output = gained(&tone(0.02, 4.0), 512);
        let last_second = &output[output.len() - RATE as usize..];
        let level = rms_db(last_second);
        assert!((-21.0..=-19.0).contains(&level), "level {level} dB");
    }

    #[test]
    fn gives_the_first_word_the_start_gain_at_once() {
        let output = gained(&tone(0.01, 0.1), 512);
        let first = &output[BLOCK..];
        let level = rms_db(first) - rms_db(&tone(0.01, 0.1)[BLOCK..]);
        assert!((19.0..=21.0).contains(&level), "gain {level} dB");
    }

    #[test]
    fn never_clips_loud_speech() {
        for loudness in [0.1, 0.5, 1.0] {
            let output = gained(&tone(loudness, 2.0), 300);
            assert!(
                peak(&output) <= PEAK_LIMIT + 1e-4,
                "loudness {loudness}: peak {}",
                peak(&output)
            );
        }
    }

    #[test]
    fn leaves_room_noise_as_it_is_so_silence_stays_silent() {
        let noise: Vec<f32> = (0..(RATE * 3.0) as usize)
            .map(|i| if i % 2 == 0 { 0.0002 } else { -0.0002 })
            .collect();
        let output = gained(&noise, 512);
        assert!(peak(&output) <= 0.0002 + 1e-7);
        // The silence check: 16-bit peak below 100.
        assert!(peak(&output) * 32768.0 < 100.0);
    }

    #[test]
    fn gives_the_same_sound_whatever_the_size_of_the_pieces() {
        let input = tone(0.03, 1.5);
        assert_eq!(gained(&input, input.len()), gained(&input, 333));
    }

    #[test]
    fn keeps_every_sample() {
        let input = tone(0.03, 1.234);
        assert_eq!(gained(&input, 512).len(), input.len());
    }
}
