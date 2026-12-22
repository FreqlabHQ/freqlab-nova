//! Float samples to and from integer PCM and 32-bit float, little- or big-endian, as packed
//! bytes or as integer slices.
//!
//! An `n`-bit integer `i` is `i / 2^(n-1)` as a float, so the most negative integer is
//! exactly -1.0 and full-scale positive is one step short of 1.0. Floats to integers
//! multiply by `2^(n-1)`, round to the nearest and saturate, so +1.0 becomes the largest
//! integer and nothing wraps; NaN becomes 0. Nothing here allocates.

pub use crate::buffer::{deinterleave, interleave};

/// A packed PCM sample encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PcmFormat {
    /// 8-bit unsigned, 128 is silence (WAV's 8-bit).
    U8,
    /// 8-bit signed (AIFF's 8-bit).
    I8,
    /// 16-bit signed integers.
    I16,
    /// 24-bit packed in 3 bytes.
    I24,
    /// 32-bit signed integers.
    I32,
    /// IEEE 754 float, copied as is (NaN and infinities pass through).
    F32,
}

/// Byte order of multi-byte samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endian {
    /// WAV, CAF in little-endian mode, most hardware.
    Little,
    /// AIFF, network order.
    Big,
}

impl PcmFormat {
    /// Bytes per sample.
    pub const fn bytes(self) -> usize {
        match self {
            PcmFormat::U8 | PcmFormat::I8 => 1,
            PcmFormat::I16 => 2,
            PcmFormat::I24 => 3,
            PcmFormat::I32 | PcmFormat::F32 => 4,
        }
    }
}

/// `x × scale`, rounded and saturated to `low..=high`; NaN is 0.
#[inline]
fn quantize(x: f32, scale: f64, low: f64, high: f64) -> i64 {
    let value = (f64::from(x) * scale).round();
    if value.is_nan() {
        0
    } else {
        value.clamp(low, high) as i64
    }
}

/// A float to an `bits`-bit signed integer (saturating, NaN → 0).
#[inline]
fn to_int(x: f32, bits: u32) -> i64 {
    let full = (1_i64 << (bits - 1)) as f64;
    quantize(x, full, -full, full - 1.0)
}

/// Floats to packed PCM: `out` holds `samples.len() × format.bytes()` bytes; returns the
/// samples written (fewer if `out` is short).
pub fn to_bytes(samples: &[f32], out: &mut [u8], format: PcmFormat, endian: Endian) -> usize {
    let size = format.bytes();
    let count = samples.len().min(out.len() / size);
    for (x, bytes) in samples.iter().zip(out.chunks_exact_mut(size)) {
        let word: [u8; 4] = match format {
            PcmFormat::F32 => x.to_bits().to_le_bytes(),
            PcmFormat::U8 => [(to_int(*x, 8) + 128) as u8, 0, 0, 0],
            PcmFormat::I8 => [to_int(*x, 8) as i8 as u8, 0, 0, 0],
            PcmFormat::I16 => (to_int(*x, 16) as i32).to_le_bytes(),
            PcmFormat::I24 => (to_int(*x, 24) as i32).to_le_bytes(),
            PcmFormat::I32 => (to_int(*x, 32) as i32).to_le_bytes(),
        };
        // `word` is little-endian; take the low `size` bytes in the requested order.
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = match endian {
                Endian::Little => word[index],
                Endian::Big => word[size - 1 - index],
            };
        }
    }
    count
}

/// Packed PCM to floats: reads `out.len()` samples (fewer if `bytes` is short); returns
/// the samples written.
pub fn from_bytes(bytes: &[u8], out: &mut [f32], format: PcmFormat, endian: Endian) -> usize {
    let size = format.bytes();
    let count = out.len().min(bytes.len() / size);
    for (x, bytes) in out.iter_mut().zip(bytes.chunks_exact(size)) {
        let mut word = [0_u8; 4];
        for (index, byte) in bytes.iter().enumerate() {
            let at = match endian {
                Endian::Little => index,
                Endian::Big => size - 1 - index,
            };
            word[at] = *byte;
        }
        *x = match format {
            PcmFormat::F32 => f32::from_bits(u32::from_le_bytes(word)),
            PcmFormat::U8 => (f32::from(word[0]) - 128.0) / 128.0,
            PcmFormat::I8 => f32::from(word[0] as i8) / 128.0,
            PcmFormat::I16 => f32::from(i16::from_le_bytes([word[0], word[1]])) / 32_768.0,
            // Sign-extend the 24 bits by shifting them to the top of an i32.
            PcmFormat::I24 => {
                (i32::from_le_bytes([0, word[0], word[1], word[2]]) >> 8) as f32 / 8_388_608.0
            }
            PcmFormat::I32 => (f64::from(i32::from_le_bytes(word)) / 2_147_483_648.0) as f32,
        };
    }
    count
}

/// Floats to `i16` (saturating; NaN → 0).
pub fn to_i16(samples: &[f32], out: &mut [i16]) {
    for (x, y) in samples.iter().zip(out) {
        *y = to_int(*x, 16) as i16;
    }
}

/// `i16` to floats (`i / 32768`).
pub fn from_i16(samples: &[i16], out: &mut [f32]) {
    for (x, y) in samples.iter().zip(out) {
        *y = f32::from(*x) / 32_768.0;
    }
}

/// Floats to `i8`.
pub fn to_i8(samples: &[f32], out: &mut [i8]) {
    for (x, y) in samples.iter().zip(out) {
        *y = to_int(*x, 8) as i8;
    }
}

/// `i8` to floats (`i / 128`).
pub fn from_i8(samples: &[i8], out: &mut [f32]) {
    for (x, y) in samples.iter().zip(out) {
        *y = f32::from(*x) / 128.0;
    }
}

/// Floats to 24-bit integers held in `i32` (range ±2^23).
pub fn to_i24(samples: &[f32], out: &mut [i32]) {
    for (x, y) in samples.iter().zip(out) {
        *y = to_int(*x, 24) as i32;
    }
}

/// 24-bit integers held in `i32` to floats (`i / 2^23`; out-of-range values aren't
/// clamped).
pub fn from_i24(samples: &[i32], out: &mut [f32]) {
    for (x, y) in samples.iter().zip(out) {
        *y = *x as f32 / 8_388_608.0;
    }
}

/// Floats to `i32` (full 32-bit scale).
pub fn to_i32(samples: &[f32], out: &mut [i32]) {
    for (x, y) in samples.iter().zip(out) {
        *y = to_int(*x, 32) as i32;
    }
}

/// `i32` to floats (`i / 2^31`).
pub fn from_i32(samples: &[i32], out: &mut [f32]) {
    for (x, y) in samples.iter().zip(out) {
        *y = (f64::from(*x) / 2_147_483_648.0) as f32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers_round_trip_at_power_of_two_scaling() {
        let input = [0.0_f32, 0.5, -0.5, 1.0, -1.0, 2.0, f32::NAN, 0.25];
        let mut i16s = [0_i16; 8];
        to_i16(&input, &mut i16s);
        assert_eq!(
            i16s,
            [0, 16_384, -16_384, 32_767, -32_768, 32_767, 0, 8_192]
        );
        let mut back = [0.0_f32; 8];
        from_i16(&i16s, &mut back);
        assert_eq!(back[..3], [0.0, 0.5, -0.5]);
        assert_eq!(back[4], -1.0);
        let mut i8s = [0_i8; 8];
        to_i8(&input, &mut i8s);
        assert_eq!(i8s, [0, 64, -64, 127, -128, 127, 0, 32]);
        from_i8(&i8s, &mut back);
        assert_eq!(back[1], 0.5);
        let mut i24s = [0_i32; 8];
        to_i24(&input, &mut i24s);
        assert_eq!(i24s[..5], [0, 4_194_304, -4_194_304, 8_388_607, -8_388_608]);
        from_i24(&i24s, &mut back);
        assert_eq!(back[2], -0.5);
        let mut i32s = [0_i32; 8];
        to_i32(&input, &mut i32s);
        assert_eq!(i32s[..5], [0, 1 << 30, -(1 << 30), i32::MAX, i32::MIN]);
        from_i32(&i32s, &mut back);
        assert_eq!(back[..5], [0.0, 0.5, -0.5, 1.0, -1.0]);
    }

    #[test]
    fn packed_bytes_in_both_byte_orders() {
        let input = [0.5_f32, -1.0];
        let mut bytes = [0_u8; 8];
        let cases: [(PcmFormat, Endian, &[u8]); 8] = [
            (PcmFormat::U8, Endian::Little, &[192, 0]),
            (PcmFormat::I8, Endian::Big, &[64, 128]),
            (PcmFormat::I16, Endian::Little, &[0x00, 0x40, 0x00, 0x80]),
            (PcmFormat::I16, Endian::Big, &[0x40, 0x00, 0x80, 0x00]),
            (
                PcmFormat::I24,
                Endian::Little,
                &[0x00, 0x00, 0x40, 0x00, 0x00, 0x80],
            ),
            (
                PcmFormat::I24,
                Endian::Big,
                &[0x40, 0x00, 0x00, 0x80, 0x00, 0x00],
            ),
            (PcmFormat::I32, Endian::Big, &[0x40, 0, 0, 0, 0x80, 0, 0, 0]),
            (
                PcmFormat::F32,
                Endian::Big,
                &[0x3f, 0, 0, 0, 0xbf, 0x80, 0, 0],
            ),
        ];
        for (format, endian, expected) in cases {
            let written = to_bytes(&input, &mut bytes, format, endian);
            assert_eq!(written, 2);
            assert_eq!(&bytes[..expected.len()], expected, "{format:?} {endian:?}");
            let mut back = [0.0_f32; 2];
            assert_eq!(from_bytes(expected, &mut back, format, endian), 2);
            assert_eq!(back, input, "{format:?} {endian:?}");
        }
        // A short output writes whole samples only.
        assert_eq!(
            to_bytes(&input, &mut bytes[..5], PcmFormat::I24, Endian::Little),
            1
        );
        let mut out = [9.0_f32; 3];
        assert_eq!(
            from_bytes(&[0, 0x40, 0], &mut out, PcmFormat::I16, Endian::Little),
            1
        );
        assert_eq!(out, [0.5, 9.0, 9.0]);
    }
}
