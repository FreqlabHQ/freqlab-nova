//! Where the integration tests find their fixtures and put the files they write. Each
//! test file is its own binary (several install a global allocator of their own), so this
//! module is compiled into each.

#![allow(
    clippy::unwrap_used,
    clippy::print_stderr,
    reason = "test helpers fail by panicking and report by printing, as the tests calling \
              them do (clippy.toml exempts only the tests)"
)]
#![allow(dead_code, reason = "each test binary uses only some of these helpers")]

use std::path::{Path, PathBuf};
use std::process::Command;

use nova_audio_io::AudioFile;

/// `name` in this test process's own folder under the temporary directory. Characters
/// other than letters, digits, `.`, `-` and `_` become `_`, so names built from a value's
/// `Debug` text (`Pcm16 { dither: false }`) are valid on Windows.
pub(crate) fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nova-audio-io-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let name: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    dir.join(name)
}

/// A checked-in file from `tests/fixtures`.
pub(crate) fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// Sines of a different pitch on each channel, at 48 kHz.
pub(crate) fn music(channels: usize, frames: usize) -> AudioFile {
    AudioFile {
        channels: (0..channels)
            .map(|c| {
                (0..frames)
                    .map(|n| (n as f32 * 0.013 * (c + 1) as f32).sin() * 0.9)
                    .collect()
            })
            .collect(),
        sample_rate: 48_000,
    }
}

/// Sines of a different pitch on each channel, at 44.1 kHz, starting with full scale
/// either way.
pub(crate) fn test_file(channels: usize, frames: usize) -> AudioFile {
    AudioFile {
        channels: (0..channels)
            .map(|c| {
                let mut channel: Vec<f32> = (0..frames)
                    .map(|n| (n as f32 * 0.01 * (c + 1) as f32).sin() * 0.8)
                    .collect();
                channel[0] = 1.0;
                channel[1] = -1.0;
                channel
            })
            .collect(),
        sample_rate: 44_100,
    }
}

/// Frequency from upward zero crossings over the middle of the signal.
pub(crate) fn pitch(samples: &[f32], rate: u32) -> f64 {
    let middle = &samples[samples.len() / 4..samples.len() * 3 / 4];
    let crossings = middle
        .windows(2)
        .filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0)
        .count();
    crossings as f64 * rate as f64 / middle.len() as f64
}

/// The integer the writer stores for `sample` (the writers' rounding, no dither).
pub(crate) fn quantize(sample: f32, bits: u32) -> i32 {
    let full = (1_i64 << (bits - 1)) as f64;
    (f64::from(sample) * full).round().clamp(-full, full - 1.0) as i32
}

/// xorshift64*: seeded noise, sample values and lengths.
pub(crate) struct Rng(pub(crate) u64);

impl Rng {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    pub(crate) fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    pub(crate) fn unit(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0
    }
}

/// Something like music, with what stresses an encoder, one 4096-sample block each:
/// silence, full-scale square waves, noise, clipping, a DC step, and a short last block.
pub(crate) fn test_signal(channels: usize, frames: usize) -> AudioFile {
    let mut rng = Rng(0x1234_5678_9abc_def1);
    AudioFile {
        channels: (0..channels)
            .map(|c| {
                (0..frames)
                    .map(|n| {
                        let t = n as f32 / 48_000.0;
                        let tone = 0.5 * (t * 220.0 * (c + 1) as f32 * std::f32::consts::TAU).sin()
                            + 0.2 * (t * 1_375.0 * std::f32::consts::TAU).sin();
                        match n / 4_096 {
                            1 => 0.0,
                            3 if c % 2 == 0 => {
                                if (n / 37) % 2 == 0 {
                                    1.0
                                } else {
                                    -1.0
                                }
                            }
                            3 => -1.0,
                            4 => rng.unit(),
                            5 => (tone * 3.0).clamp(-1.0, 1.0),
                            6 if n % 4_096 < 2_000 => 0.0,
                            6 => 0.25,
                            _ => tone,
                        }
                    })
                    .collect()
            })
            .collect(),
        sample_rate: 48_000,
    }
}

pub(crate) fn assert_bit_exact(decoded: &AudioFile, original: &AudioFile, bits: u32, what: &str) {
    let full = (1_i64 << (bits - 1)) as f64;
    assert_eq!(decoded.channels.len(), original.channels.len(), "{what}");
    assert_eq!(decoded.frames(), original.frames(), "{what}");
    for (c, (a, b)) in original.channels.iter().zip(&decoded.channels).enumerate() {
        for (n, (&x, &y)) in a.iter().zip(b).enumerate() {
            let expected = (f64::from(quantize(x, bits)) / full) as f32;
            assert_eq!(y, expected, "{what}: channel {c}, frame {n}");
        }
    }
}

/// The 32-bit little-endian integers in a WAV's `data` chunk.
pub(crate) fn wav_i32(path: &Path) -> Vec<i32> {
    let bytes = std::fs::read(path).unwrap();
    let mut at = 12;
    while at + 8 <= bytes.len() {
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        if &bytes[at..at + 4] == b"data" {
            return bytes[at + 8..at + 8 + size]
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&b| i32::from_le_bytes(b))
                .collect();
        }
        at += 8 + size + (size & 1);
    }
    panic!("no data chunk in {}", path.display());
}

/// FFmpeg (where it is installed) decodes `path` to `file` at `bits` bit for bit, in WAV
/// channel order. Returns its samples (32-bit, interleaved), or `None` without ffmpeg.
pub(crate) fn ffmpeg_decodes_it(path: &Path, file: &AudioFile, bits: u32) -> Option<Vec<i32>> {
    let raw = path.with_extension("ffmpeg.raw");
    let Ok(output) = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(path)
        .args(["-f", "s32le", "-c:a", "pcm_s32le"])
        .arg(&raw)
        .output()
    else {
        eprintln!("no ffmpeg: skipped");
        return None;
    };
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "ffmpeg refused {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    let channels = file.channels.len();
    let samples: Vec<i32> = std::fs::read(&raw)
        .unwrap()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&b| i32::from_le_bytes(b))
        .collect();
    assert_eq!(
        samples.len(),
        file.frames() * channels,
        "{}",
        path.display()
    );
    for (i, &got) in samples.iter().enumerate() {
        let (n, c) = (i / channels, i % channels);
        let expected = quantize(file.channels[c][n], bits) << (32 - bits);
        assert_eq!(
            got,
            expected,
            "ffmpeg, {}: channel {c}, frame {n}",
            path.display()
        );
    }
    Some(samples)
}
