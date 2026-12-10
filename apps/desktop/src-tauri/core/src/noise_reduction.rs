//! Removes steady background noise from the macOS native microphone before
//! its gain (src-tauri/src/native_microphone.rs).
//!
//! On 10 Dec 2026 a small fan by the MacBook reached its microphone at
//! -14 dBFS, about as loud as the voice, and most fan-on dictations came back
//! "No audio found". RNNoise (the nnnoiseless crate, its model built in) took
//! the fan in 9 saved fan dictations down by 30 to 65 dB while the words fell
//! 0 to 8 dB, and a local Whisper still read them.
//!
//! RNNoise hears 10 ms frames of 48 kHz audio, so other rates pass through
//! unchanged. The output runs one frame behind the input and every sample
//! comes back: [`NoiseReduction::finish`] sends the rest.

use nnnoiseless::DenoiseState;

/// The only rate RNNoise hears.
pub const NOISE_REDUCTION_RATE: u32 = 48_000;
const FRAME: usize = DenoiseState::FRAME_SIZE;
/// RNNoise works on 16-bit sample values.
const SCALE: f32 = 32_768.0;

pub struct NoiseReduction {
    state: Box<DenoiseState<'static>>,
    /// Samples waiting to fill a frame.
    pending: Vec<f32>,
    frame_in: Vec<f32>,
    frame_out: Vec<f32>,
    /// Frames heard so far: the first one RNNoise gives back is not yet
    /// settled, so it goes out unchanged.
    frames: usize,
}

impl NoiseReduction {
    /// A reduction for a microphone at `sample_rate`, or None when RNNoise
    /// cannot hear that rate.
    pub fn for_rate(sample_rate: u32) -> Option<Self> {
        (sample_rate == NOISE_REDUCTION_RATE).then(|| Self {
            state: DenoiseState::new(),
            pending: Vec::with_capacity(FRAME),
            frame_in: vec![0.0; FRAME],
            frame_out: vec![0.0; FRAME],
            frames: 0,
        })
    }

    /// Adds samples (-1..1) and appends every finished frame's samples.
    pub fn push(&mut self, input: &[f32], output: &mut Vec<f32>) {
        for &sample in input {
            self.pending.push(sample);
            if self.pending.len() == FRAME {
                self.hear_frame(FRAME, output);
            }
        }
    }

    /// Appends the samples still held, so as many come out as went in.
    pub fn finish(&mut self, output: &mut Vec<f32>) {
        let held = self.pending.len();
        if held > 0 {
            self.pending.resize(FRAME, 0.0);
            self.hear_frame(held, output);
        }
    }

    fn hear_frame(&mut self, keep: usize, output: &mut Vec<f32>) {
        for (scaled, sample) in self.frame_in.iter_mut().zip(&self.pending) {
            *scaled = sample * SCALE;
        }
        self.state.process_frame(&mut self.frame_out, &self.frame_in);
        if self.frames == 0 {
            output.extend_from_slice(&self.pending[..keep]);
        } else {
            output.extend(self.frame_out[..keep].iter().map(|sample| sample / SCALE));
        }
        self.frames += 1;
        self.pending.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f32 = NOISE_REDUCTION_RATE as f32;

    /// Steady random noise with the given RMS level.
    fn noise(rms: f32, seconds: f32) -> Vec<f32> {
        let mut state: u32 = 12345;
        (0..(RATE * seconds) as usize)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                rms * 3.0_f32.sqrt() * ((state >> 8) as f32 / (1 << 23) as f32 - 1.0)
            })
            .collect()
    }

    fn rms_db(samples: &[f32]) -> f32 {
        20.0 * (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32)
            .sqrt()
            .log10()
    }

    fn reduced(input: &[f32], piece: usize) -> Vec<f32> {
        let mut reduction = NoiseReduction::for_rate(NOISE_REDUCTION_RATE).unwrap();
        let mut output = Vec::new();
        for part in input.chunks(piece) {
            reduction.push(part, &mut output);
        }
        reduction.finish(&mut output);
        output
    }

    #[test]
    fn turns_fan_level_noise_down_at_least_20_db() {
        // The fan measured -14 dBFS on 10 Dec 2026.
        let input = noise(0.2, 3.0);
        let output = reduced(&input, 512);
        let from = (RATE * 1.0) as usize;
        let drop = rms_db(&input[from..]) - rms_db(&output[from..]);
        assert!(drop >= 20.0, "noise down {drop} dB");
    }

    #[test]
    fn keeps_every_sample_whatever_the_size_of_the_pieces() {
        let input = noise(0.01, 1.013);
        let whole = reduced(&input, input.len());
        assert_eq!(whole.len(), input.len());
        assert_eq!(whole, reduced(&input, 333));
    }

    /// Not a check: runs REPLAY_IN (24 kHz 16-bit WAV) times REPLAY_SCALE,
    /// times REPLAY_PRE before the reduction and divided by it after,
    /// through the reduction at 48 kHz and writes REPLAY_OUT.
    #[test]
    #[ignore]
    fn replay_a_recording() {
        let read = |name: &str| std::env::var(name).unwrap();
        let bytes = std::fs::read(read("REPLAY_IN")).unwrap();
        let scale: f32 = read("REPLAY_SCALE").parse().unwrap();
        let pre: f32 = read("REPLAY_PRE").parse().unwrap();
        let at_24k: Vec<f32> = bytes[44..]
            .chunks(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / SCALE * scale)
            .collect();
        let input: Vec<f32> = at_24k
            .iter()
            .zip(at_24k.iter().skip(1).chain([0.0].iter()))
            .flat_map(|(a, b)| [*a * pre, (a + b) / 2.0 * pre])
            .collect();
        let output: Vec<f32> = reduced(&input, 4800).iter().map(|s| s / pre).collect();
        let input: Vec<f32> = input.iter().map(|s| s / pre).collect();
        let levels = |x: &[f32]| {
            let mut db: Vec<f32> = x.chunks(480).map(rms_db).collect();
            db.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let q = |p: f32| db[(p * (db.len() - 1) as f32) as usize];
            format!("p10 {:6.1} p50 {:6.1} p90 {:6.1}", q(0.1), q(0.5), q(0.9))
        };
        println!("REPLAY before {} | after {}", levels(&input), levels(&output));
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + output.len() as u32 * 2).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&[16, 0, 0, 0, 1, 0, 1, 0]);
        wav.extend_from_slice(&48_000u32.to_le_bytes());
        wav.extend_from_slice(&96_000u32.to_le_bytes());
        wav.extend_from_slice(&[2, 0, 16, 0]);
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(output.len() as u32 * 2).to_le_bytes());
        for s in output {
            wav.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
        }
        std::fs::write(read("REPLAY_OUT"), wav).unwrap();
    }

    #[test]
    fn hears_only_48_khz() {
        assert!(NoiseReduction::for_rate(44_100).is_none());
        assert!(NoiseReduction::for_rate(48_000).is_some());
    }
}
