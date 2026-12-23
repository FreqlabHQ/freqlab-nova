//! Audio files for plugins that load them: samplers, convolution reverbs, wavetables.
//!
//! [`load()`] decodes a file into one `Vec<f32>` per channel. It reads WAV (RIFF, RF64
//! and BW64), AIFF, FLAC, MP3, Ogg Vorbis, CAF (PCM and Apple Lossless) and MPEG-4 audio
//! (AAC-LC and Apple Lossless) with [symphonia](https://github.com/pdeljanov/Symphonia),
//! and Ogg Opus with [opus-pure](https://crates.io/crates/opus-pure) (the `opus`
//! feature). Lossy files come back as long as their source and lined up with it: the
//! encoder delay and padding are cut, as recorded by an MP3's LAME tag, an M4A's edit
//! list or `iTunSMPB` tag, or an Ogg stream's granule positions.
//! [`AudioFile::resampled`] converts the result to the session's rate (with
//! [rubato](https://github.com/HEnquist/rubato)). Both allocate and take time: call them
//! from `Dsp::prepare_data` or a background task (`Block::spawn_task` → `Dsp::run_task`),
//! never from `process`.
//!
//! [`write_wav`] writes 8/16/24/32-bit integer (16-bit optionally dithered) or 32/64-bit
//! float WAVs, as RF64 past 4 GiB. [`write_aiff`], [`write_caf`], [`write_flac`] and
//! [`write_alac`] (Apple Lossless in CAF) write the other lossless formats; FLAC and ALAC
//! use Nova's own encoders. `write_ogg_vorbis`, `write_opus` and `write_mp3` write the
//! lossy ones at a [`Quality`], each behind an opt-in feature (`vorbis-encoder`, `opus`,
//! `mp3-encoder`). [`read_metadata`] and the writers' `_with` forms carry loops, cues,
//! tags, Broadcast WAV, iXML and the rest ([`Metadata`]). [`Sampler`] plays files loaded
//! into memory across a keyboard. [`FileFormat`] finds a file's format.
//!
//! [`WavWriter`], [`AiffWriter`], [`CafWriter`] and [`FlacWriter`] (and, with their
//! features, `VorbisWriter`, `OpusWriter` and `Mp3Writer`) write a file a block at a
//! time, with `flush` and dither; [`AudioWriter`] is their common trait, which also copies
//! from a stream or source. [`ThreadedWriter`] records from the audio thread through a
//! ring to a writing thread.
//! [`AudioStream`] decodes a long file a chunk at a time; [`StreamingReader`] runs one on
//! its own thread with read-ahead (and looping), for real-time disk streaming;
//! [`SubsectionReader`] reads part of a file as if it were the whole of it, and
//! `MappedReader` (native targets) reads uncompressed WAV and AIFF at random through a
//! memory map. [`AudioStream`] also reads ranges, finds levels
//! ([`AudioStream::read_max_levels`], [`AudioStream::search_for_level`]) and a file's
//! tags. [`Thumbnail`] is a waveform overview for drawing a file at any zoom.

#![cfg_attr(docsrs, feature(doc_cfg))]

mod aiff;
mod alac;
mod bits;
mod caf;
mod comments;
mod error;
mod flac;
mod formats;
mod load;
mod lossy;
#[cfg(not(target_arch = "wasm32"))]
mod mapped;
pub mod metadata;
mod mp4;
#[cfg(feature = "opus")]
mod opus;
mod output;
mod quality;
mod rf64;
mod sampler;
mod stream;
mod streaming;
mod subsection;
mod thumbnail;
mod wav;
mod writer;

pub use aiff::write_aiff;
pub use alac::{AlacDepth, write_alac, write_alac_with};
pub use caf::write_caf;
pub use error::{AudioIoError, ErrorKind};
pub use flac::{FlacDepth, FlacOptions, FlacWriter, write_flac, write_flac_with};
pub use formats::{FileFormat, detect_format, readable_extensions, wildcard};
pub use load::{load, load_from_memory, load_limited, load_resampled, unguarded};
#[cfg(feature = "mp3-encoder")]
pub use lossy::{Mp3Writer, write_mp3};
#[cfg(all(feature = "vorbis-encoder", not(target_arch = "wasm32")))]
pub use lossy::{VorbisWriter, write_ogg_vorbis};
#[cfg(not(target_arch = "wasm32"))]
pub use mapped::MappedReader;
pub use metadata::{
    BroadcastWav, Cue, Instrument, LoopInfo, LoopKind, Metadata, SampleLoop, read_metadata,
};
#[cfg(feature = "opus")]
pub use opus::{OpusWriter, write_opus};
pub use quality::Quality;
pub use sampler::{Sampler, SamplerSound};
pub use stream::AudioStream;
pub use streaming::StreamingReader;
pub use subsection::SubsectionReader;
pub use thumbnail::Thumbnail;
pub use wav::{WavContainer, WavFormat, write_wav, write_wav_as, write_wav_with};
pub use writer::{AiffWriter, AudioWriter, CafWriter, ThreadedWriter, WavWriter};

/// Sample rates accepted from files and for resampling (anything else is a damaged or
/// hostile file).
pub const SAMPLE_RATES: std::ops::RangeInclusive<u32> = 1_000..=768_000;
/// Most channels a file may have.
pub const MAX_CHANNELS: usize = 64;
/// Most samples (frames × channels) [`load()`] decodes and [`AudioFile::resampled`]
/// produces by default: 256 MiB of `f32` (about 12 minutes of stereo at 44.1 kHz).
/// Decoding stops with an error as soon as a file passes it. A header's declared length
/// isn't trusted, and memory reserved ahead of decoding is bounded by the file's size.
/// [`load_limited`] takes another limit.
pub const MAX_SAMPLES: usize = 1 << 26;

/// Decoded audio: one buffer per channel, all the same length.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioFile {
    /// One buffer of samples per channel, nominally -1..1.
    pub channels: Vec<Vec<f32>>,
    /// Sample rate in Hz.
    pub sample_rate: u32,
}

impl AudioFile {
    /// Frames (samples per channel): the shortest channel's length, if a hand-built
    /// file's channels differ.
    pub fn frames(&self) -> usize {
        self.channels.iter().map(Vec::len).min().unwrap_or(0)
    }

    /// Length in seconds at [`sample_rate`](Self::sample_rate).
    pub fn duration_seconds(&self) -> f64 {
        self.frames() as f64 / self.sample_rate.max(1) as f64
    }

    /// The average of every channel.
    pub fn to_mono(&self) -> Vec<f32> {
        let count = self.channels.len().max(1) as f32;
        (0..self.frames())
            .map(|frame| {
                self.channels
                    .iter()
                    .map(|channel| channel[frame])
                    .sum::<f32>()
                    / count
            })
            .collect()
    }

    /// The same audio at `sample_rate` (band-limited sinc resampling). Returns a copy
    /// when the rate already matches.
    ///
    /// # Errors
    ///
    /// Either rate is outside [`SAMPLE_RATES`], or the result would hold more than
    /// [`MAX_SAMPLES`] ([`resampled_limited`](Self::resampled_limited) takes another
    /// limit).
    pub fn resampled(&self, sample_rate: u32) -> Result<AudioFile, AudioIoError> {
        self.resampled_limited(sample_rate, MAX_SAMPLES)
    }

    /// [`resampled`](Self::resampled) with a limit of `max_samples` (frames × channels)
    /// on the result instead of [`MAX_SAMPLES`], for a file [`load_limited`] let in.
    ///
    /// # Errors
    ///
    /// As [`resampled`](Self::resampled), with `max_samples` as the limit.
    pub fn resampled_limited(
        &self,
        sample_rate: u32,
        max_samples: usize,
    ) -> Result<AudioFile, AudioIoError> {
        use rubato::{
            Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType,
            WindowFunction,
        };
        if !SAMPLE_RATES.contains(&sample_rate) || !SAMPLE_RATES.contains(&self.sample_rate) {
            return Err(AudioIoError::unsupported(format!(
                "can't resample {} Hz to {sample_rate} Hz (rates must be {}..={} Hz)",
                self.sample_rate,
                SAMPLE_RATES.start(),
                SAMPLE_RATES.end()
            )));
        }
        if sample_rate == self.sample_rate || self.frames() == 0 {
            return Ok(AudioFile {
                channels: self.channels.clone(),
                sample_rate,
            });
        }
        let ratio = sample_rate as f64 / self.sample_rate as f64;
        let frames = self.frames();
        let expected = (frames as f64 * ratio).round() as usize;
        if expected.saturating_mul(self.channels.len()) > max_samples {
            return Err(AudioIoError::unsupported(format!(
                "resampling to {sample_rate} Hz would make more than {max_samples} samples"
            )));
        }
        let parameters = SincInterpolationParameters {
            sinc_len: 256,
            f_cutoff: 0.95,
            interpolation: SincInterpolationType::Linear,
            oversampling_factor: 256,
            window: WindowFunction::BlackmanHarris2,
        };
        let chunk = 1024;
        let channels = self.channels.len();
        let mut resampler = SincFixedIn::<f32>::new(ratio, 1.0, parameters, chunk, channels)
            .map_err(|error| AudioIoError::unsupported(error.to_string()))?;
        let mut output: Vec<Vec<f32>> = vec![Vec::with_capacity(expected + chunk); channels];
        let mut input = vec![vec![0.0_f32; chunk]; channels];
        let mut position = 0;
        while position < frames {
            let end = (position + chunk).min(frames);
            let len = end - position;
            for (block, channel) in input.iter_mut().zip(&self.channels) {
                block[..len].copy_from_slice(&channel[position..end]);
                block[len..].fill(0.0);
            }
            let processed = if len == chunk {
                resampler.process(&input, None)
            } else {
                resampler.process_partial(Some(&input), None)
            }
            .map_err(|error| AudioIoError::unsupported(error.to_string()))?;
            for (target, block) in output.iter_mut().zip(processed) {
                target.extend(block);
            }
            position = end;
        }
        // Flush the filter, then trim to the expected length. The resampler starts
        // aligned (sample 0 lines up with the original's), so nothing is cut from the front.
        let flushed = resampler
            .process_partial::<Vec<f32>>(None, None)
            .map_err(|error| AudioIoError::unsupported(error.to_string()))?;
        for (target, block) in output.iter_mut().zip(flushed) {
            target.extend(block);
        }
        for channel in &mut output {
            channel.truncate(expected);
            channel.resize(expected, 0.0);
        }
        Ok(AudioFile {
            channels: output,
            sample_rate,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(frames: usize, rate: u32, hz: f32) -> Vec<f32> {
        (0..frames)
            .map(|n| (std::f32::consts::TAU * hz * n as f32 / rate as f32).sin() * 0.5)
            .collect()
    }

    #[test]
    fn a_decoder_panic_comes_back_as_an_error() {
        let error =
            load::guard_decoder::<()>("tone.caf", || panic!("index out of bounds")).unwrap_err();
        assert!(matches!(error.kind(), ErrorKind::Malformed(_)));
        assert_eq!(
            error.to_string(),
            "tone.caf: damaged file (the decoder failed on it)"
        );
    }

    #[test]
    fn a_file_over_the_limit_is_refused() {
        let dir = std::env::temp_dir().join(format!("nova-audio-io-limit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("long.wav");
        let long = AudioFile {
            channels: vec![vec![0.1; 10_000]],
            sample_rate: 48_000,
        };
        write_wav(&path, &long, WavFormat::Float32).unwrap();
        assert!(load_limited(&path, 20_000).is_ok());
        let error = load_limited(&path, 5_000).unwrap_err();
        assert!(matches!(
            error.kind(),
            ErrorKind::TooLong { max_samples: 5_000 }
        ));
        assert!(error.to_string().ends_with(": longer than 5000 samples"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A second of stereo at 48 kHz: 440 Hz on the left, 220 Hz on the right.
    fn tone() -> AudioFile {
        AudioFile {
            channels: vec![sine(48_000, 48_000, 440.0), sine(48_000, 48_000, 220.0)],
            sample_rate: 48_000,
        }
    }

    #[test]
    fn a_written_wav_decodes_to_the_same_audio() {
        let dir = std::env::temp_dir().join(format!("nova-audio-io-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tone.wav");
        let tone = tone();
        write_wav(&path, &tone, WavFormat::Float32).unwrap();

        let file = load(&path).unwrap();
        assert_eq!(file, tone);
        assert_eq!(file.frames(), 48_000);
        assert!((file.duration_seconds() - 1.0).abs() < 1e-9);
        assert_eq!(file.to_mono().len(), 48_000);
        assert!(load(dir.join("missing.wav")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resampling_keeps_pitch_length_and_timing() {
        let resampled = tone().resampled(44_100).unwrap();
        assert_eq!(resampled.sample_rate, 44_100);
        assert_eq!(resampled.frames(), 44_100);
        // Still a 440 Hz sine at the new rate, lined up with the original.
        let expected = sine(44_100, 44_100, 440.0);
        let error = (2_000..40_000)
            .map(|n| (resampled.channels[0][n] - expected[n]).abs())
            .fold(0.0_f32, f32::max);
        assert!(error < 0.01, "resampling error {error}");

        // An impulse lands at the same time after resampling (no added delay).
        let mut click = vec![0.0; 20_000];
        click[9_600] = 1.0;
        let clicked = AudioFile {
            channels: vec![click],
            sample_rate: 48_000,
        }
        .resampled(44_100)
        .unwrap();
        let peak = (0..clicked.frames())
            .max_by(|a, b| clicked.channels[0][*a].total_cmp(&clicked.channels[0][*b]))
            .unwrap();
        assert!((peak as i64 - 8_820).abs() <= 1, "peak at {peak}");
    }

    #[test]
    fn resampling_refuses_bad_rates_and_results_over_the_limit() {
        let tone = tone();
        assert!(tone.resampled(10).is_err());
        assert!(tone.resampled(u32::MAX).is_err());
        // 2 × 96,000 samples at twice the rate.
        assert_eq!(
            tone.resampled_limited(96_000, 192_000).unwrap().frames(),
            96_000
        );
        let error = tone.resampled_limited(96_000, 191_999).unwrap_err();
        assert_eq!(
            error.to_string(),
            "resampling to 96000 Hz would make more than 191999 samples"
        );
    }

    #[test]
    fn garbage_is_an_error_and_a_cut_file_decodes_as_far_as_it_goes() {
        let dir = std::env::temp_dir().join(format!("nova-audio-io-cut-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let garbage = dir.join("garbage.wav");
        std::fs::write(&garbage, b"RIFF\xff\xff\xff\xffWAVEfmt junk").unwrap();
        assert!(load(&garbage).is_err());

        let path = dir.join("tone.wav");
        let tone = tone();
        write_wav(&path, &tone, WavFormat::Float32).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let truncated = dir.join("truncated.wav");
        std::fs::write(&truncated, &bytes[..1000]).unwrap();
        // The header, then 944 bytes of 8-byte frames.
        let cut = load(&truncated).unwrap();
        assert_eq!(cut.frames(), 118);
        assert_eq!(cut.channels[0], tone.channels[0][..118]);
        assert_eq!(cut.channels[1], tone.channels[1][..118]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
