//! Makes the copy of a microphone recording part that is uploaded for
//! transcription. FLAC is lossless: the service hears exactly the saved WAV,
//! in roughly half the bytes for speech, so the wait between stopping and the
//! text appearing is shorter, most of all on slow networks.
//!
//! The WAV stays the saved recording. The transcriber reads it in the same
//! fixed parts whether a part goes as FLAC or as WAV (src/transcriber.rs),
//! and encodes each part it sends in memory, just before sending it.

use crate::recording_store::WAV_HEADER_BYTES;
use crate::wav_file::WavFormat;
use flacenc::bitsink::ByteSink;
use flacenc::component::BitRepr;
use flacenc::error::{SourceError, Verify};
use flacenc::source::{Fill, Source};
use std::io;

pub const MIME_TYPE: &str = "audio/flac";

/// Samples per channel in each FLAC frame (the reference encoder's default).
const BLOCK_SIZE: usize = 4096;
const BITS_PER_SAMPLE: usize = 16;

/// Encodes `wav`, a 16-bit PCM WAV part as `read_wav_part` makes it (its
/// 44-byte header, then the audio of `format`), as one whole FLAC file.
pub fn encode_pcm16(wav: &[u8], format: &WavFormat) -> io::Result<Vec<u8>> {
    if format.sample_width != 2 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Not a 16-bit PCM WAV file",
        ));
    }
    let source = PcmSource {
        pcm: wav.get(WAV_HEADER_BYTES as usize..).unwrap_or_default(),
        format,
        frames_read: 0,
    };
    let config = flacenc::config::Encoder::default()
        .into_verified()
        .map_err(|(_, error)| encode_error(error))?;
    let stream =
        flacenc::encode_with_fixed_block_size(&config, source, BLOCK_SIZE).map_err(encode_error)?;
    let mut sink = ByteSink::new();
    stream.write(&mut sink).map_err(encode_error)?;
    Ok(sink.into_inner())
}

/// Gives the encoder the 16-bit audio one FLAC block at a time, so a part is
/// never held in memory a second time as the encoder's wider samples.
struct PcmSource<'a> {
    pcm: &'a [u8],
    format: &'a WavFormat,
    frames_read: usize,
}

impl PcmSource<'_> {
    fn frame_count(&self) -> usize {
        self.pcm.len() / self.format.frame_bytes() as usize
    }
}

impl Source for PcmSource<'_> {
    fn channels(&self) -> usize {
        usize::from(self.format.channels)
    }

    fn bits_per_sample(&self) -> usize {
        BITS_PER_SAMPLE
    }

    fn sample_rate(&self) -> usize {
        self.format.sample_rate as usize
    }

    fn read_samples<F: Fill>(
        &mut self,
        block_size: usize,
        dest: &mut F,
    ) -> Result<usize, SourceError> {
        let frame_bytes = self.format.frame_bytes() as usize;
        let frames = block_size.min(self.frame_count() - self.frames_read);
        let block = &self.pcm[self.frames_read * frame_bytes..][..frames * frame_bytes];
        dest.fill_le_bytes(block, usize::from(self.format.sample_width))?;
        self.frames_read += frames;
        Ok(frames)
    }

    fn len_hint(&self) -> Option<usize> {
        Some(self.frame_count())
    }
}

fn encode_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("Could not encode FLAC: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_rules::max_upload_bytes;
    use crate::wav_file::wav_bytes;

    /// Speech-like test audio: a few tones that rise and fall, plus noise.
    fn samples(count: usize) -> Vec<i16> {
        let mut noise = 12_345_u32;
        (0..count)
            .map(|n| {
                let t = n as f64 / 24_000.0;
                let envelope = 0.5 + 0.5 * (t * 3.0).sin();
                let voice = (t * 220.0 * std::f64::consts::TAU).sin() * 6_000.0
                    + (t * 660.0 * std::f64::consts::TAU).sin() * 2_000.0;
                noise = noise.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                let hiss = f64::from((noise >> 16) as i16 % 200);
                (voice * envelope + hiss) as i16
            })
            .collect()
    }

    fn wav(samples: &[i16], channels: u16) -> (Vec<u8>, WavFormat) {
        let pcm: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let format = WavFormat {
            channels,
            sample_width: 2,
            sample_rate: 24_000,
            data_offset: WAV_HEADER_BYTES,
            data_bytes: pcm.len() as u64,
        };
        (wav_bytes(&pcm, channels, 2, 24_000), format)
    }

    fn decode(flac: &[u8]) -> (claxon::metadata::StreamInfo, Vec<i16>) {
        let mut reader = claxon::FlacReader::new(flac).unwrap();
        let info = reader.streaminfo();
        let decoded = reader.samples().map(|s| s.unwrap() as i16).collect();
        (info, decoded)
    }

    #[test]
    fn a_part_is_one_flac_file_holding_exactly_its_audio_in_fewer_bytes() {
        // Not a whole number of FLAC frames, so the short last frame is covered.
        let original = samples(24_000 * 3 + 1_234);
        let (wav, format) = wav(&original, 1);

        let flac = encode_pcm16(&wav, &format).unwrap();

        assert!(flac.starts_with(b"fLaC"));
        let (info, decoded) = decode(&flac);
        assert_eq!((info.sample_rate, info.channels), (24_000, 1));
        assert_eq!(info.samples, Some(original.len() as u64));
        assert_eq!(decoded, original);
        assert!(flac.len() < wav.len() * 3 / 4);
    }

    #[test]
    fn stereo_audio_keeps_its_channels() {
        let original = samples(2 * 5_000);
        let (wav, format) = wav(&original, 2);

        let (info, decoded) = decode(&encode_pcm16(&wav, &format).unwrap());

        assert_eq!(info.channels, 2);
        assert_eq!(decoded, original);
    }

    /// The FLAC of `samples` held in memory whole, with the app's settings.
    fn encode_all_samples_at_once(samples: &[i16], channels: u16) -> Vec<u8> {
        let samples: Vec<i32> = samples.iter().copied().map(i32::from).collect();
        let source =
            flacenc::source::MemSource::from_samples(&samples, channels.into(), 16, 24_000);
        let config = flacenc::config::Encoder::default().into_verified().unwrap();
        let stream = flacenc::encode_with_fixed_block_size(&config, source, 4096).unwrap();
        let mut sink = ByteSink::new();
        stream.write(&mut sink).unwrap();
        sink.into_inner()
    }

    #[test]
    fn the_flac_is_the_same_bytes_as_encoding_all_samples_at_once() {
        for channels in [1, 2, 6] {
            // No audio, one frame, around one FLAC block, whole blocks and a
            // short last block.
            for frames in [0, 1, 4_095, 4_096, 4_097, 3 * 4_096, 24_000] {
                let mut original = samples(usize::from(channels) * frames);
                for (sample, extreme) in original.iter_mut().zip([i16::MIN, i16::MAX, -1]) {
                    *sample = extreme;
                }
                let (wav, format) = wav(&original, channels);

                assert!(
                    encode_pcm16(&wav, &format).unwrap()
                        == encode_all_samples_at_once(&original, channels),
                    "{channels} channels of {frames} frames"
                );
            }
        }
    }

    #[test]
    fn only_16_bit_audio_is_encoded() {
        let (wav, format) = wav(&samples(1_000), 1);
        let error = encode_pcm16(
            &wav,
            &WavFormat {
                sample_width: 3,
                ..format
            },
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    /// How long the upload copy of a long dictation takes to make. Run it in
    /// release mode, as the app is built, from apps/desktop/src-tauri:
    /// cargo test --release -p openwhisper_core -- --ignored --nocapture five_minutes
    #[test]
    #[ignore]
    fn five_minutes_of_speech_encode_time() {
        let minutes = 5;
        let (wav, format) = wav(&samples(24_000 * 60 * minutes), 1);

        let started = std::time::Instant::now();
        let flac = encode_pcm16(&wav, &format).unwrap();
        let elapsed = started.elapsed();

        println!(
            "encoded {minutes} min in {} ms ({} ms per minute): wav {} bytes, flac {} bytes",
            elapsed.as_millis(),
            elapsed.as_millis() / minutes as u128,
            wav.len(),
            flac.len()
        );
    }

    #[test]
    fn upload_limit_comes_from_the_shared_audio_rules() {
        assert!(max_upload_bytes() > 1_000_000);
    }
}
