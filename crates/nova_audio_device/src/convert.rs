//! Device sample formats to and from the callback's `f32`, for the backends that hand Nova
//! raw buffers: WASAPI and ALSA (interleaved frames) and ASIO (one buffer per channel).
//! Little-endian only, as every device these backends run on is.
//!
//! Integers are scaled by their full range (an `i16` by 32768), and written back with
//! Rust's saturating float-to-int casts, so a sample past ±1.0 clips instead of wrapping.

/// A sample as a device stores it.
#[cfg_attr(
    not(all(windows, feature = "asio")),
    allow(
        dead_code,
        reason = "F64 is ASIO's alone, and the low-justified integers ASIO's and ALSA's"
    )
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SampleFormat {
    F32,
    F64,
    I16,
    /// Three bytes, packed.
    I24,
    /// 32 bits, the sample in the top bits: a full 32-bit sample, and WASAPI's 24 valid bits
    /// in a 32-bit container.
    I32,
    /// 32 bits holding a sample of this many bits in the low ones, sign-extended (ASIO's
    /// `Int32LSB16`, `18`, `20` and `24`, ALSA's `S24_LE`).
    I32Low(u8),
}

impl SampleFormat {
    pub(crate) fn bytes(self) -> usize {
        match self {
            SampleFormat::I16 => 2,
            SampleFormat::I24 => 3,
            SampleFormat::F32 | SampleFormat::I32 | SampleFormat::I32Low(_) => 4,
            SampleFormat::F64 => 8,
        }
    }
}

const I32_SCALE: f64 = 2_147_483_648.0;

fn to_i32(sample: f32) -> i32 {
    (f64::from(sample) * I32_SCALE) as i32
}

// `decode` and `encode` are inlined into loops over one format, so the optimiser can hoist
// the match on it out of the loop.

/// One sample's bytes as `f32`.
#[inline(always)]
fn decode(format: SampleFormat, bytes: &[u8]) -> f32 {
    match format {
        SampleFormat::F32 => f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        SampleFormat::F64 => f64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]) as f32,
        SampleFormat::I16 => f32::from(i16::from_le_bytes([bytes[0], bytes[1]])) / 32_768.0,
        SampleFormat::I24 => {
            let value = i32::from_le_bytes([0, bytes[0], bytes[1], bytes[2]]);
            (f64::from(value) / I32_SCALE) as f32
        }
        SampleFormat::I32 => {
            let value = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            (f64::from(value) / I32_SCALE) as f32
        }
        SampleFormat::I32Low(bits) => {
            let shift = 32 - u32::from(bits);
            let value = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) << shift;
            (f64::from(value) / I32_SCALE) as f32
        }
    }
}

/// `sample` into one sample's bytes.
#[inline(always)]
fn encode(format: SampleFormat, sample: f32, bytes: &mut [u8]) {
    match format {
        SampleFormat::F32 => bytes[..4].copy_from_slice(&sample.to_le_bytes()),
        SampleFormat::F64 => bytes[..8].copy_from_slice(&f64::from(sample).to_le_bytes()),
        SampleFormat::I16 => {
            bytes[..2].copy_from_slice(&((sample * 32_768.0) as i16).to_le_bytes());
        }
        SampleFormat::I24 => bytes[..3].copy_from_slice(&to_i32(sample).to_le_bytes()[1..]),
        SampleFormat::I32 => bytes[..4].copy_from_slice(&to_i32(sample).to_le_bytes()),
        SampleFormat::I32Low(bits) => {
            let value = to_i32(sample) >> (32 - u32::from(bits));
            bytes[..4].copy_from_slice(&value.to_le_bytes());
        }
    }
}

/// Reads channel `channel` of interleaved frames of `frame_channels` channels from `source`
/// into `target`, one frame per sample of `target`.
pub(crate) fn read_interleaved(
    format: SampleFormat,
    source: &[u8],
    frame_channels: usize,
    channel: usize,
    target: &mut [f32],
) {
    let width = format.bytes();
    let frame_bytes = width * frame_channels;
    for (frame, sample) in target.iter_mut().enumerate() {
        let at = frame * frame_bytes + channel * width;
        *sample = decode(format, &source[at..at + width]);
    }
}

/// Writes `frames` frames of `channels` into interleaved frames of `frame_channels`
/// channels; the frame's channels past `channels` are silent.
pub(crate) fn write_interleaved(
    format: SampleFormat,
    channels: &[Vec<f32>],
    frames: usize,
    target: &mut [u8],
    frame_channels: usize,
) {
    let width = format.bytes();
    let frame_bytes = width * frame_channels;
    target[..frames * frame_bytes].fill(0);
    for (index, channel) in channels.iter().enumerate().take(frame_channels) {
        for (frame, &sample) in channel[..frames].iter().enumerate() {
            let at = frame * frame_bytes + index * width;
            encode(format, sample, &mut target[at..at + width]);
        }
    }
}

/// One channel's buffer (ASIO's layout) into `target`.
#[cfg(any(all(windows, feature = "asio"), test))]
pub(crate) fn read_channel(format: SampleFormat, source: &[u8], target: &mut [f32]) {
    let width = format.bytes();
    for (sample, bytes) in target.iter_mut().zip(source.chunks_exact(width)) {
        *sample = decode(format, bytes);
    }
}

/// `source` into one channel's buffer.
#[cfg(any(all(windows, feature = "asio"), test))]
pub(crate) fn write_channel(format: SampleFormat, source: &[f32], target: &mut [u8]) {
    let width = format.bytes();
    for (&sample, bytes) in source.iter().zip(target.chunks_exact_mut(width)) {
        encode(format, sample, bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORMATS: [SampleFormat; 9] = [
        SampleFormat::F32,
        SampleFormat::F64,
        SampleFormat::I16,
        SampleFormat::I24,
        SampleFormat::I32,
        SampleFormat::I32Low(16),
        SampleFormat::I32Low(18),
        SampleFormat::I32Low(20),
        SampleFormat::I32Low(24),
    ];

    fn resolution(format: SampleFormat) -> f32 {
        match format {
            SampleFormat::F32 | SampleFormat::F64 | SampleFormat::I32 => 1e-7,
            SampleFormat::I16 | SampleFormat::I32Low(16) => 1.0 / 32_768.0,
            SampleFormat::I24 | SampleFormat::I32Low(24) => 1.0 / 8_388_608.0,
            SampleFormat::I32Low(bits) => 1.0 / (1u32 << (bits - 1)) as f32,
        }
    }

    #[test]
    fn every_format_round_trips_within_its_resolution() {
        let samples = [0.0f32, 0.5, -0.5, 0.123_456, -0.999, 0.999];
        for format in FORMATS {
            let mut bytes = vec![0u8; samples.len() * format.bytes()];
            write_channel(format, &samples, &mut bytes);
            let mut back = [0.0f32; 6];
            read_channel(format, &bytes, &mut back);
            for (sent, got) in samples.iter().zip(back) {
                assert!(
                    (sent - got).abs() <= resolution(format),
                    "{format:?}: {sent} came back as {got}"
                );
            }
        }
    }

    #[test]
    fn integers_have_the_layout_devices_expect() {
        let mut bytes = [0u8; 4];
        write_channel(SampleFormat::I16, &[0.5, -1.0], &mut bytes);
        assert_eq!(bytes, [0x00, 0x40, 0x00, 0x80]);

        let mut bytes = [0u8; 3];
        write_channel(SampleFormat::I24, &[0.5], &mut bytes);
        assert_eq!(bytes, [0x00, 0x00, 0x40]);

        // 24 bits in the low three bytes, sign-extended into the fourth.
        let mut bytes = [0u8; 4];
        write_channel(SampleFormat::I32Low(24), &[-0.5], &mut bytes);
        assert_eq!(bytes, [0x00, 0x00, 0xC0, 0xFF]);

        let mut bytes = [0u8; 4];
        write_channel(SampleFormat::I32, &[0.5], &mut bytes);
        assert_eq!(bytes, [0x00, 0x00, 0x00, 0x40]);
    }

    #[test]
    fn out_of_range_samples_clip_instead_of_wrapping() {
        for format in [
            SampleFormat::I16,
            SampleFormat::I24,
            SampleFormat::I32,
            SampleFormat::I32Low(24),
        ] {
            let mut bytes = vec![0u8; 2 * format.bytes()];
            write_channel(format, &[1.5, -3.0], &mut bytes);
            let mut back = [0.0f32; 2];
            read_channel(format, &bytes, &mut back);
            assert!(back[0] > 0.99 && back[0] <= 1.0, "{format:?}: {}", back[0]);
            assert_eq!(back[1], -1.0, "{format:?}");
        }
    }

    #[test]
    fn interleaved_frames_split_into_channels_and_back() {
        // Three device channels, two used: the third is written silent.
        let channels = vec![vec![0.25f32, 0.5], vec![-0.25, -0.5]];
        let mut frames = vec![0xAAu8; 2 * 3 * 4];
        write_interleaved(SampleFormat::F32, &channels, 2, &mut frames, 3);
        let floats: Vec<f32> = frames
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&b| f32::from_le_bytes(b))
            .collect();
        assert_eq!(floats, [0.25, -0.25, 0.0, 0.5, -0.5, 0.0]);

        let mut back = [9.0f32; 3];
        read_interleaved(SampleFormat::F32, &frames, 3, 1, &mut back[1..]);
        assert_eq!(back, [9.0, -0.25, -0.5]);
    }
}
