//! Binary signal frames and batches.
//!
//! Layout (version 1, all little-endian):
//!
//! ```text
//! batch header   8 bytes : magic "NVSB" | version u16 | frame_count u16
//! frame header  32 bytes : signal_id u32 | kind u8 | reserved [u8; 3] | value_count u32
//!                          | sample_rate f32 | sequence u64 | sample_position u64
//! frame data             : value_count × f32
//! ```
//!
//! Every header is a multiple of 4 bytes, so each frame's data starts 4-byte aligned and
//! the page can view it as a `Float32Array` without copying.

use crate::SignalKind;

/// The four bytes a batch starts with.
pub const BATCH_MAGIC: [u8; 4] = *b"NVSB";
/// The layout version this module writes and reads.
pub const FORMAT_VERSION: u16 = 1;
/// Bytes before a batch's first frame.
pub const BATCH_HEADER_BYTES: usize = 8;
/// Bytes before a frame's values.
pub const FRAME_HEADER_BYTES: usize = 32;

/// Stable 32-bit ID for a string key (FNV-1a). Used for signal IDs on the wire; the same
/// hash as parameter IDs and message tags.
pub use nova_params::fnv1a_32;

/// One analysed frame of one signal.
#[derive(Debug, Clone, PartialEq)]
pub struct SignalFrame {
    /// The signal's key, hashed ([`fnv1a_32`]).
    pub signal_id: u32,
    /// What the values are.
    pub kind: SignalKind,
    /// Counts the signal's frames from 1, so the page can tell a new one.
    pub sequence: u64,
    /// The rate the analysed audio was made at (an `f32` on the wire).
    pub sample_rate: f64,
    /// Tap write position (in samples) at the end of the analysed audio.
    pub sample_position: u64,
    /// The values, laid out as the signal's [`SignalKind`] says.
    pub data: Vec<f32>,
}

impl SignalFrame {
    /// Bytes this frame takes in a batch.
    pub fn encoded_len(&self) -> usize {
        FRAME_HEADER_BYTES + self.data.len() * 4
    }
}

/// Encodes frames into one batch, appending to `out` (which is cleared first). A batch
/// counts its frames in 16 bits: past the first 65 535, frames are left out.
pub fn encode_batch<'a>(frames: impl IntoIterator<Item = &'a SignalFrame>, out: &mut Vec<u8>) {
    out.clear();
    out.extend_from_slice(&BATCH_MAGIC);
    out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    let mut count: u16 = 0;
    for frame in frames.into_iter().take(usize::from(u16::MAX)) {
        out.extend_from_slice(&frame.signal_id.to_le_bytes());
        out.push(frame.kind as u8);
        out.extend_from_slice(&[0; 3]);
        out.extend_from_slice(&(frame.data.len() as u32).to_le_bytes());
        // f32 on the wire: the editor reads it as a Float32.
        out.extend_from_slice(&(frame.sample_rate as f32).to_le_bytes());
        out.extend_from_slice(&frame.sequence.to_le_bytes());
        out.extend_from_slice(&frame.sample_position.to_le_bytes());
        for value in &frame.data {
            out.extend_from_slice(&value.to_le_bytes());
        }
        count += 1;
    }
    out[6..8].copy_from_slice(&count.to_le_bytes());
}

/// Why bytes weren't read as a batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecodeError {
    /// The bytes end before the batch or one of its frames does.
    TooShort,
    /// The bytes don't start with [`BATCH_MAGIC`].
    BadMagic,
    /// A format version other than [`FORMAT_VERSION`].
    UnsupportedVersion(u16),
    /// A frame of a signal kind this build doesn't know.
    UnknownKind(u8),
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooShort => f.write_str("the batch is cut short"),
            Self::BadMagic => f.write_str("no batch header"),
            Self::UnsupportedVersion(version) => write!(f, "batch format version {version}"),
            Self::UnknownKind(kind) => write!(f, "unknown signal kind {kind}"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Decodes a batch. Used by tests and tools; the page has its own decoder in nova-core.
///
/// # Errors
///
/// [`DecodeError::TooShort`] for bytes that end inside the header or a frame,
/// [`DecodeError::BadMagic`] and [`DecodeError::UnsupportedVersion`] for a header that
/// isn't this format's, and [`DecodeError::UnknownKind`] for a frame of a kind this
/// build doesn't know.
pub fn decode_batch(bytes: &[u8]) -> Result<Vec<SignalFrame>, DecodeError> {
    if bytes.len() < BATCH_HEADER_BYTES {
        return Err(DecodeError::TooShort);
    }
    if bytes[0..4] != BATCH_MAGIC {
        return Err(DecodeError::BadMagic);
    }
    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if version != FORMAT_VERSION {
        return Err(DecodeError::UnsupportedVersion(version));
    }
    let count = u16::from_le_bytes([bytes[6], bytes[7]]) as usize;
    let mut offset = BATCH_HEADER_BYTES;
    let mut frames = Vec::with_capacity(count);
    // Only called below a length check, so a short read is the same error as that check's.
    let u32_at = |at: usize| {
        let word = bytes.get(at..).and_then(<[u8]>::first_chunk::<4>);
        word.map(|word| u32::from_le_bytes(*word))
            .ok_or(DecodeError::TooShort)
    };
    let u64_at = |at: usize| {
        let word = bytes.get(at..).and_then(<[u8]>::first_chunk::<8>);
        word.map(|word| u64::from_le_bytes(*word))
            .ok_or(DecodeError::TooShort)
    };
    for _ in 0..count {
        if bytes.len() < offset + FRAME_HEADER_BYTES {
            return Err(DecodeError::TooShort);
        }
        let signal_id = u32_at(offset)?;
        let kind = SignalKind::from_u8(bytes[offset + 4])
            .ok_or(DecodeError::UnknownKind(bytes[offset + 4]))?;
        let value_count = u32_at(offset + 8)? as usize;
        let sample_rate = f64::from(f32::from_bits(u32_at(offset + 12)?));
        let sequence = u64_at(offset + 16)?;
        let sample_position = u64_at(offset + 24)?;
        offset += FRAME_HEADER_BYTES;
        if bytes.len() < offset + value_count * 4 {
            return Err(DecodeError::TooShort);
        }
        let data = (0..value_count)
            .map(|index| u32_at(offset + index * 4).map(f32::from_bits))
            .collect::<Result<_, _>>()?;
        offset += value_count * 4;
        frames.push(SignalFrame {
            signal_id,
            kind,
            sequence,
            sample_rate,
            sample_position,
            data,
        });
    }
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(id: &str, kind: SignalKind, data: Vec<f32>) -> SignalFrame {
        SignalFrame {
            signal_id: fnv1a_32(id),
            kind,
            sequence: 7,
            sample_rate: 48_000.0,
            sample_position: 123_456_789_012,
            data,
        }
    }

    #[test]
    fn fnv1a_matches_reference_values() {
        assert_eq!(fnv1a_32(""), 0x811c_9dc5);
        assert_eq!(fnv1a_32("a"), 0xe40c_292c);
        assert_eq!(fnv1a_32("foobar"), 0xbf9c_f968);
    }

    #[test]
    fn batch_round_trips() {
        let frames = vec![
            frame("output.spectrum", SignalKind::Fft, vec![0.0, 0.5, 1.0]),
            frame("output.peak", SignalKind::Peak, vec![0.25, 0.75]),
            frame("empty", SignalKind::Waveform, vec![]),
        ];
        let mut bytes = Vec::new();
        encode_batch(&frames, &mut bytes);
        assert_eq!(
            bytes.len(),
            BATCH_HEADER_BYTES + frames.iter().map(SignalFrame::encoded_len).sum::<usize>()
        );
        assert_eq!(decode_batch(&bytes).unwrap(), frames);
    }

    #[test]
    fn a_batch_holds_as_many_frames_as_its_count_says() {
        let frames = vec![frame("a", SignalKind::Peak, vec![]); usize::from(u16::MAX) + 1];
        let mut bytes = Vec::new();
        encode_batch(&frames, &mut bytes);
        assert_eq!(
            bytes.len(),
            BATCH_HEADER_BYTES + usize::from(u16::MAX) * FRAME_HEADER_BYTES
        );
        assert_eq!(decode_batch(&bytes).unwrap().len(), usize::from(u16::MAX));
    }

    #[test]
    fn frame_data_is_four_byte_aligned() {
        let frames = vec![
            frame("a", SignalKind::Fft, vec![1.0; 3]),
            frame("b", SignalKind::Rms, vec![1.0; 5]),
        ];
        let mut bytes = Vec::new();
        encode_batch(&frames, &mut bytes);
        let first_data = BATCH_HEADER_BYTES + FRAME_HEADER_BYTES;
        let second_data = first_data + 3 * 4 + FRAME_HEADER_BYTES;
        assert_eq!(first_data % 4, 0);
        assert_eq!(second_data % 4, 0);
    }

    #[test]
    fn rejects_bad_input() {
        assert_eq!(decode_batch(b"NV"), Err(DecodeError::TooShort));
        assert_eq!(
            decode_batch(b"XXXX\x01\x00\x00\x00"),
            Err(DecodeError::BadMagic)
        );
        assert_eq!(
            decode_batch(b"NVSB\x02\x00\x00\x00"),
            Err(DecodeError::UnsupportedVersion(2))
        );
    }
}
