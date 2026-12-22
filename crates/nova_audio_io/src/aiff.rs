//! Writing AIFF files (AIFF-C for floats), with loops, markers and the other metadata.
//! Not real-time safe: call it from a task or the UI side.

use std::io::Write;
use std::path::Path;

use crate::error::{AudioIoError, InFile};
use crate::output::replace_file;
use crate::{AudioFile, Metadata, WavFormat};

/// Writes `file` as AIFF (8/16/24/32-bit integers, big-endian) or AIFF-C (`Float32` as
/// `fl32`, `Float64` as `fl64`). `metadata`'s cues become markers (their notes `COMT`
/// comments), its root key, tuning and [`crate::Instrument`] the `INST` chunk, its first
/// loop the sustain loop and its second the release loop (AIFF has those two; further
/// loops are left out), its loop info `basc`, and its `INAM`, `IART`, `ICOP` and `ICMT`
/// tags the `NAME`, `AUTH`, `(c) ` and `ANNO` chunks.
///
/// # Errors
///
/// As [`crate::write_wav`] (no channels, more than [`crate::MAX_CHANNELS`], a rate outside
/// [`crate::SAMPLE_RATES`], an I/O failure), and audio past the 4 GiB an AIFF can hold.
pub fn write_aiff(
    path: impl AsRef<Path>,
    file: &AudioFile,
    format: WavFormat,
    metadata: &Metadata,
) -> Result<(), AudioIoError> {
    let path = path.as_ref();
    let channels = file.channels.len();
    crate::wav::check(channels, file.sample_rate).in_file(path.display())?;
    let frames = file.frames();
    let chunks = crate::metadata::aiff_chunks(metadata);
    let header = aiff_header(channels, file.sample_rate, format, frames as u64, &chunks)
        .in_file(path.display())?;
    let ssnd_size = 8 + frames as u64 * channels as u64 * format.bytes() as u64;
    replace_file(path, |out| {
        out.write_all(&header)?;
        crate::wav::write_samples(
            out,
            &file.channels,
            frames,
            format,
            true,
            &mut crate::wav::Tpdf::default(),
            false,
        )?;
        if ssnd_size % 2 == 1 {
            out.write_all(&[0])?;
        }
        Ok(())
    })
    .in_file(path.display())
}

/// Everything an AIFF holds before its samples, for `frames` frames, with the metadata
/// `chunks` (from `metadata::aiff_chunks`): its length doesn't depend on `frames`, so a
/// writer can rewrite it when it finishes. Errors past the 4 GiB an AIFF can hold.
pub(crate) fn aiff_header(
    channels: usize,
    sample_rate: u32,
    format: WavFormat,
    frames: u64,
    chunks: &[u8],
) -> Result<Vec<u8>, AudioIoError> {
    let float = format.is_float();
    let data_size = frames.saturating_mul((channels * format.bytes()) as u64);
    // COMM: channels, frames, bits, rate as an 80-bit float (+ compression for AIFF-C).
    let mut comm = Vec::new();
    comm.extend_from_slice(&(channels as u16).to_be_bytes());
    comm.extend_from_slice(&(frames.min(u64::from(u32::MAX)) as u32).to_be_bytes());
    comm.extend_from_slice(&((format.bytes() * 8) as u16).to_be_bytes());
    comm.extend_from_slice(&extended(f64::from(sample_rate)));
    if float {
        let (tag, name): (&[u8; 4], &[u8]) = if format == WavFormat::Float64 {
            (b"fl64", b"64-bit floating point")
        } else {
            (b"fl32", b"32-bit floating point")
        };
        comm.extend_from_slice(tag);
        comm.push(name.len() as u8);
        comm.extend_from_slice(name);
        if (name.len() + 1) % 2 == 1 {
            comm.push(0);
        }
    }
    let mut header = Vec::new();
    header.extend_from_slice(b"FORM");
    header.extend_from_slice(&[0; 4]); // the form's size, once the header's is known
    header.extend_from_slice(if float { b"AIFC" } else { b"AIFF" });
    if float {
        // AIFF-C version 1.
        header.extend_from_slice(b"FVER");
        header.extend_from_slice(&4u32.to_be_bytes());
        header.extend_from_slice(&0xa280_5140u32.to_be_bytes());
    }
    crate::metadata::push_chunk(&mut header, b"COMM", &comm, true);
    header.extend_from_slice(chunks);
    // SSND's id and size, then its offset and block size.
    let form_size = form_size(header.len() + SSND_HEADER, data_size)?;
    header[4..8].copy_from_slice(&form_size.to_be_bytes());
    header.extend_from_slice(b"SSND");
    // Within 32 bits, as the form that holds it is.
    header.extend_from_slice(&(8 + data_size as u32).to_be_bytes());
    header.extend_from_slice(&[0; 8]);
    Ok(header)
}

/// Bytes of the `SSND` chunk in front of its samples.
const SSND_HEADER: usize = 16;

/// The `FORM` chunk's size for a header of `header_len` bytes in front of `data_size`
/// bytes of samples: everything after the 8 bytes of `FORM` and the size itself, the
/// samples padded to an even length. Errors past the 4 GiB a 32-bit size can say.
pub(crate) fn form_size(header_len: usize, data_size: u64) -> Result<u32, AudioIoError> {
    (header_len as u64 - 8)
        .checked_add(data_size)
        .and_then(|size| size.checked_add(data_size % 2))
        .and_then(|size| u32::try_from(size).ok())
        .ok_or_else(|| AudioIoError::unsupported("longer than an AIFF file can hold (4 GiB)"))
}

/// `value` as an IEEE 754 80-bit extended float, big-endian (AIFF's sample rate).
pub(crate) fn extended(value: f64) -> [u8; 10] {
    let mut out = [0u8; 10];
    if value <= 0.0 || !value.is_finite() {
        return out;
    }
    let exponent = value.log2().floor() as i32;
    let mantissa = (value / 2f64.powi(exponent) * 2f64.powi(63)) as u64;
    out[..2].copy_from_slice(&((exponent + 16_383) as u16).to_be_bytes());
    out[2..].copy_from_slice(&mantissa.to_be_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_rates_encode_as_80_bit_floats() {
        // 44 100 Hz is the classic AIFF value 400E AC44 0000 0000 0000.
        assert_eq!(
            extended(44_100.0),
            [0x40, 0x0e, 0xac, 0x44, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(extended(48_000.0)[..4], [0x40, 0x0e, 0xbb, 0x80]);
    }

    #[test]
    fn the_form_size_counts_everything_after_its_own_field_and_stops_at_4_gib() {
        let header = aiff_header(2, 48_000, WavFormat::Pcm24, 5, &[]).unwrap();
        // 5 frames of 6 bytes, an even length: no padding.
        let form = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
        assert_eq!(u64::from(form), header.len() as u64 - 8 + 30);
        let mono = aiff_header(1, 48_000, WavFormat::Pcm8, 5, &[]).unwrap();
        let form = u32::from_be_bytes([mono[4], mono[5], mono[6], mono[7]]);
        assert_eq!(u64::from(form), mono.len() as u64 - 8 + 5 + 1, "padded");

        // The most samples that fit, padding included, is even.
        let room = u64::from(u32::MAX) - (header.len() as u64 - 8);
        let most = room - room % 2;
        assert!(form_size(header.len(), most).is_ok());
        assert!(form_size(header.len(), most + 1).is_err());
        assert!(form_size(header.len(), u64::MAX).is_err());
        assert!(aiff_header(2, 48_000, WavFormat::Pcm24, u64::MAX, &[]).is_err());
    }
}
