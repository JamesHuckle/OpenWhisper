//! Turns a microphone's own sample rate (48 kHz built in, 16 or 24 kHz for
//! Bluetooth headsets) into the 24 kHz mono 16-bit PCM the app records and
//! uploads, in the 4 KB chunks the page's audio worklet also sends
//! (`apps/desktop/src/pcm-capture.ts`). The macOS app captures the microphone
//! natively (`src-tauri/src/native_microphone.rs`) and converts it here.

/// The rate every recording is saved and uploaded at.
pub const UPLOAD_SAMPLE_RATE: u32 = 24_000;
/// Frames per chunk sent to the page: 4 KB, about 85 ms, as the worklet sends.
pub const PCM_CHUNK_FRAMES: usize = 2048;

/// Input samples on each side of an output sample that its filter reads.
const HALF_TAPS: usize = 16;

/// A windowed-sinc resampler that keeps its state between calls, so audio
/// pushed in pieces of any size comes out the same as in one piece.
pub struct Resampler {
    /// Input samples per output sample.
    step: f64,
    /// The low-pass cut-off, as a fraction of the input rate.
    cutoff: f64,
    /// Input samples still needed; starts with HALF_TAPS zeros of silence.
    history: Vec<f32>,
    /// Where the next output sample falls, in input samples into `history`.
    position: f64,
}

impl Resampler {
    pub fn new(input_rate: u32) -> Self {
        let ratio = UPLOAD_SAMPLE_RATE as f64 / input_rate as f64;
        Self {
            step: 1.0 / ratio,
            // Below the lower Nyquist rate, with a margin for the filter's slope.
            cutoff: 0.5 * ratio.min(1.0) * 0.92,
            history: vec![0.0; HALF_TAPS],
            position: HALF_TAPS as f64,
        }
    }

    /// Adds input samples and appends every output sample they complete.
    pub fn push(&mut self, input: &[f32], output: &mut Vec<f32>) {
        self.history.extend_from_slice(input);
        while (self.position.floor() as usize) + HALF_TAPS < self.history.len() {
            output.push(self.sample_at(self.position));
            self.position += self.step;
        }
        let consumed = (self.position.floor() as usize).saturating_sub(HALF_TAPS);
        self.history.drain(..consumed);
        self.position -= consumed as f64;
    }

    /// Appends the last output samples, which waited for input that will not come.
    pub fn finish(&mut self, output: &mut Vec<f32>) {
        self.push(&[0.0; HALF_TAPS], output);
    }

    fn sample_at(&self, position: f64) -> f32 {
        let centre = position.floor() as usize;
        let mut sum = 0.0;
        for index in centre + 1 - HALF_TAPS..=centre + HALF_TAPS {
            let distance = position - index as f64;
            sum += self.history[index] as f64 * self.kernel(distance);
        }
        sum as f32
    }

    // A sinc low-pass shaped by a Hann window HALF_TAPS samples wide.
    fn kernel(&self, distance: f64) -> f64 {
        let reach = HALF_TAPS as f64;
        if distance.abs() >= reach {
            return 0.0;
        }
        let x = 2.0 * self.cutoff * distance;
        let sinc = if x == 0.0 {
            1.0
        } else {
            (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
        };
        let window = 0.5 * (1.0 + (std::f64::consts::PI * distance / reach).cos());
        2.0 * self.cutoff * sinc * window
    }
}

/// Collects 24 kHz samples into 4 KB chunks of 16-bit little-endian PCM.
#[derive(Default)]
pub struct Pcm16Chunker {
    pending: Vec<u8>,
}

impl Pcm16Chunker {
    /// Adds samples and returns every chunk that is now full.
    pub fn push(&mut self, samples: &[f32]) -> Vec<Vec<u8>> {
        let mut chunks = Vec::new();
        for sample in samples {
            let clamped = sample.clamp(-1.0, 1.0);
            let value = if clamped < 0.0 {
                clamped * 32768.0
            } else {
                clamped * 32767.0
            } as i16;
            self.pending.extend_from_slice(&value.to_le_bytes());
            if self.pending.len() == PCM_CHUNK_FRAMES * 2 {
                chunks.push(std::mem::take(&mut self.pending));
            }
        }
        chunks
    }

    /// Returns the samples held back from the last partial chunk, if any.
    pub fn flush(&mut self) -> Option<Vec<u8>> {
        (!self.pending.is_empty()).then(|| std::mem::take(&mut self.pending))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, frequency: f64, seconds: f64) -> Vec<f32> {
        let count = (rate as f64 * seconds) as usize;
        (0..count)
            .map(|i| (2.0 * std::f64::consts::PI * frequency * i as f64 / rate as f64).sin() as f32)
            .collect()
    }

    fn resample_in_pieces(rate: u32, input: &[f32], piece: usize) -> Vec<f32> {
        let mut resampler = Resampler::new(rate);
        let mut output = Vec::new();
        for part in input.chunks(piece) {
            resampler.push(part, &mut output);
        }
        resampler.finish(&mut output);
        output
    }

    fn peak(samples: &[f32]) -> f32 {
        samples.iter().fold(0.0, |most, s| most.max(s.abs()))
    }

    #[test]
    fn keeps_the_length_of_the_sound_at_each_microphone_rate() {
        for rate in [16_000, 24_000, 44_100, 48_000] {
            let output = resample_in_pieces(rate, &tone(rate, 440.0, 1.0), 512);
            let expected = UPLOAD_SAMPLE_RATE as usize;
            assert!(
                output.len().abs_diff(expected) <= 1,
                "rate {rate}: {} samples",
                output.len()
            );
        }
    }

    #[test]
    fn gives_the_same_sound_whatever_the_size_of_the_pieces() {
        let input = tone(48_000, 300.0, 0.5);
        let whole = resample_in_pieces(48_000, &input, input.len());
        let pieces = resample_in_pieces(48_000, &input, 441);
        assert_eq!(whole.len(), pieces.len());
        assert!(whole.iter().zip(&pieces).all(|(a, b)| (a - b).abs() < 1e-6));
    }

    #[test]
    fn keeps_speech_frequencies_at_full_level() {
        let output = resample_in_pieces(48_000, &tone(48_000, 1_000.0, 1.0), 480);
        // Past the filter's start-up.
        let level = peak(&output[1_000..]);
        assert!((0.97..=1.03).contains(&level), "level {level}");
    }

    #[test]
    fn removes_sound_too_high_for_24_khz_instead_of_folding_it_down() {
        let output = resample_in_pieces(48_000, &tone(48_000, 18_000.0, 1.0), 480);
        let level = peak(&output[1_000..]);
        assert!(level < 0.05, "level {level}");
    }

    #[test]
    fn packs_full_chunks_and_flushes_the_rest() {
        let mut chunker = Pcm16Chunker::default();
        let chunks = chunker.push(&vec![0.5; PCM_CHUNK_FRAMES + 10]);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].len(), PCM_CHUNK_FRAMES * 2);
        assert_eq!(i16::from_le_bytes([chunks[0][0], chunks[0][1]]), 16383);
        assert_eq!(chunker.flush().map(|tail| tail.len()), Some(20));
        assert_eq!(chunker.flush(), None);
    }
}
