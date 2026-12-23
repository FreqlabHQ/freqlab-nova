//! Writing Apple Lossless (ALAC) in a CAF file, at 16, 20, 24 or 32 bits and 1 to 8
//! channels. Not real-time safe.
//!
//! The bitstream follows Apple's open-source ALAC (Apache-2.0). Frames are 4096 samples.
//! Each channel is predicted by Apple's adaptive filter (`pc_block`, mode 0, 4 or 8
//! coefficients carried from frame to frame), and the residuals are coded with its
//! adaptive Golomb code (`dyn_comp`). Stereo pairs try left/right and Apple's mid/side
//! mix (mixBits 2, mixRes 2). 24- and 32-bit audio send their low byte(s) uncompressed,
//! as Apple's encoder does. A prediction that would lean on an edge where decoders
//! disagree (an intermediate sum outside 32 bits, a coefficient outside 16 bits) isn't
//! used; no prediction (order 0) is always possible. An element that wouldn't come out
//! smaller than its PCM, or that would hit the mean clamp right after a run of zeros
//! (where Apple's decoder and others differ), is sent uncompressed ("escape"), except
//! 32-bit pairs, which FFmpeg can't read escaped. Checked bit for bit against Core
//! Audio, FFmpeg and symphonia.

use crate::error::{AudioIoError, InFile};
use std::path::Path;

use crate::caf::{push, push_metadata_chunks};
use crate::wav::{Tpdf, quantize};
use crate::{AudioFile, Metadata};

/// Samples per ALAC frame (Apple's default; one CAF packet each).
const FRAME: usize = 4096;
/// Adaptive Golomb parameters Apple's encoder writes in the magic cookie.
const PB0: u32 = 40;
const MB0: u32 = 10;
const KB0: u32 = 14;
const MAX_RUN: u16 = 255;
/// The predictor's coefficient precision (Apple's `DENSHIFT_DEFAULT`).
const DEN_SHIFT: u32 = 9;
/// `pbFactor` in each channel header: the history multiplier is `PB0 * 4 / 4`.
const PB_FACTOR: u32 = 4;
/// Prediction orders tried per channel, as Apple's encoder does, and 0 (no
/// prediction), which can't overflow and so is always there to fall back on.
const ORDERS: [usize; 3] = [4, 8, 0];
/// Stereo mixes tried: none (left/right) and Apple's mid/side weight.
const MIX_RES: [u32; 2] = [0, 2];
const MIX_BITS: u32 = 2;

const ID_SCE: u32 = 0;
const ID_CPE: u32 = 1;
const ID_END: u32 = 7;

/// The sample depth [`write_alac`] writes. ALAC stores integers: float audio is quantized
/// (clipped at ±1.0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlacDepth {
    /// 16-bit; `dither` adds TPDF dither before rounding, as `WavFormat::Pcm16` does.
    Bits16 {
        /// Add TPDF dither before rounding.
        dither: bool,
    },
    /// 20-bit.
    Bits20,
    /// 24-bit.
    Bits24,
    /// 32-bit.
    Bits32,
}

impl AlacDepth {
    fn bits(self) -> u32 {
        match self {
            Self::Bits16 { .. } => 16,
            Self::Bits20 => 20,
            Self::Bits24 => 24,
            Self::Bits32 => 32,
        }
    }

    /// Low bytes sent uncompressed beside the prediction (Apple's `bytesShifted`).
    fn bytes_shifted(self) -> u32 {
        match self {
            Self::Bits24 => 1,
            Self::Bits32 => 2,
            _ => 0,
        }
    }

    /// CAF `formatFlags` (`kAppleLosslessFormatFlag_*BitSourceData`).
    fn caf_flag(self) -> u32 {
        match self {
            Self::Bits16 { .. } => 1,
            Self::Bits20 => 2,
            Self::Bits24 => 3,
            Self::Bits32 => 4,
        }
    }
}

/// Element layout per channel count (Apple's channel maps) and, for each position in the
/// stream, which of the file's channels (WAV order: L, R, C, LFE, ...) goes there. The
/// orders are the inverse of what decoders map back (C first, then L/R, ...).
fn layout(channels: usize) -> (&'static [u32], &'static [usize], Option<u32>) {
    match channels {
        1 => (&[ID_SCE], &[0], None),
        2 => (&[ID_CPE], &[0, 1], None),
        3 => (&[ID_SCE, ID_CPE], &[2, 0, 1], Some(0x71_0003)),
        4 => (&[ID_SCE, ID_CPE, ID_SCE], &[2, 0, 1, 3], Some(0x74_0004)),
        5 => (&[ID_SCE, ID_CPE, ID_CPE], &[2, 0, 1, 3, 4], Some(0x78_0005)),
        6 => (
            &[ID_SCE, ID_CPE, ID_CPE, ID_SCE],
            &[2, 0, 1, 4, 5, 3],
            Some(0x7c_0006),
        ),
        7 => (
            &[ID_SCE, ID_CPE, ID_CPE, ID_SCE, ID_SCE],
            &[2, 0, 1, 5, 6, 4, 3],
            Some(0x8e_0007),
        ),
        _ => (
            &[ID_SCE, ID_CPE, ID_CPE, ID_CPE, ID_SCE],
            &[2, 4, 5, 0, 1, 6, 7, 3],
            Some(0x7f_0008),
        ),
    }
}

/// Writes `file` as Apple Lossless in a CAF (`.caf`), the format Logic and Core Audio
/// write it in. Channels of unequal length are cut to the shortest. More than two
/// channels are written in ALAC's order with its channel layout (C L R ... for 3 to 8
/// channels, as decoders expect).
///
/// # Errors
///
/// No channels or more than 8 (ALAC holds 1 to 8), a rate outside
/// [`crate::SAMPLE_RATES`], or an I/O failure.
pub fn write_alac(
    path: impl AsRef<Path>,
    file: &AudioFile,
    depth: AlacDepth,
) -> Result<(), AudioIoError> {
    write_alac_with(path, file, depth, &Metadata::default())
}

/// [`write_alac`] with `metadata`'s text tags, speaker mask, markers, regions and
/// instrument, written as [`crate::write_caf`] writes them.
///
/// # Errors
///
/// As [`write_alac`].
pub fn write_alac_with(
    path: impl AsRef<Path>,
    file: &AudioFile,
    depth: AlacDepth,
    metadata: &Metadata,
) -> Result<(), AudioIoError> {
    let path = path.as_ref();
    let bytes = encode_caf(file, depth, metadata).in_file(path.display())?;
    nova_files::write_atomically(path, &bytes).in_file(path.display())
}

/// The whole CAF file.
pub(crate) fn encode_caf(
    file: &AudioFile,
    depth: AlacDepth,
    metadata: &Metadata,
) -> Result<Vec<u8>, AudioIoError> {
    let channels = file.channels.len();
    if channels == 0 || channels > 8 {
        return Err(AudioIoError::unsupported(format!(
            "ALAC can't hold {channels} channels"
        )));
    }
    crate::wav::check(channels, file.sample_rate)?;
    let frames = file.frames();
    let bits = depth.bits();
    let dither = matches!(depth, AlacDepth::Bits16 { dither: true });

    let (_, order, layout_tag) = layout(channels);
    // Integer samples, in stream order.
    let mut noise = Tpdf::default();
    let mut samples: Vec<Vec<i32>> = vec![Vec::with_capacity(frames); channels];
    for n in 0..frames {
        // Dither in the file's channel order, as the other writers do.
        let mut frame = [0i32; 8];
        for (c, channel) in file.channels.iter().enumerate() {
            frame[c] = quantize(channel[n], bits, dither.then_some(&mut noise));
        }
        for (stream, &source) in order.iter().enumerate() {
            samples[stream].push(frame[source]);
        }
    }

    let mut encoder = Encoder::new(channels, depth);
    let mut data = Vec::new();
    let mut packet_sizes = Vec::new();
    let mut max_packet = 0usize;
    let mut start = 0;
    while start < frames {
        let len = FRAME.min(frames - start);
        let input: Vec<&[i32]> = samples.iter().map(|s| &s[start..start + len]).collect();
        let packet = encoder.frame(&input);
        max_packet = max_packet.max(packet.len());
        packet_sizes.push(packet.len());
        data.extend_from_slice(&packet);
        start += len;
    }

    let avg_bit_rate = if frames == 0 {
        0
    } else {
        (data.len() as f64 * 8.0 * f64::from(file.sample_rate) / frames as f64) as u32
    };
    let mut cookie = Vec::with_capacity(48);
    cookie.extend_from_slice(&(FRAME as u32).to_be_bytes());
    cookie.push(0); // compatible version
    cookie.push(bits as u8);
    cookie.extend_from_slice(&[PB0 as u8, MB0 as u8, KB0 as u8, channels as u8]);
    cookie.extend_from_slice(&MAX_RUN.to_be_bytes());
    cookie.extend_from_slice(&(max_packet as u32).to_be_bytes());
    cookie.extend_from_slice(&avg_bit_rate.to_be_bytes());
    cookie.extend_from_slice(&file.sample_rate.to_be_bytes());
    if let Some(tag) = layout_tag {
        // ALACChannelLayoutInfo.
        cookie.extend_from_slice(&24u32.to_be_bytes());
        cookie.extend_from_slice(b"chan");
        cookie.extend_from_slice(&0u32.to_be_bytes());
        cookie.extend_from_slice(&tag.to_be_bytes());
        cookie.extend_from_slice(&[0; 8]);
    }

    let mut out = Vec::with_capacity(data.len() + 4096);
    out.extend_from_slice(b"caff");
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    let mut desc = Vec::with_capacity(32);
    desc.extend_from_slice(&f64::from(file.sample_rate).to_be_bytes());
    desc.extend_from_slice(b"alac");
    for value in [depth.caf_flag(), 0, FRAME as u32, channels as u32, 0] {
        desc.extend_from_slice(&value.to_be_bytes());
    }
    push(&mut out, b"desc", &desc);
    push(&mut out, b"kuki", &cookie);
    if let Some(tag) = layout_tag {
        // The channels are in ALAC's order, which a speaker bitmap (WAV order) can't
        // describe: name the layout by its tag, as Apple's encoder does.
        let mut chan = Vec::with_capacity(12);
        for value in [tag, 0, 0] {
            chan.extend_from_slice(&value.to_be_bytes());
        }
        push(&mut out, b"chan", &chan);
        let mut rest = metadata.clone();
        rest.channel_mask = None;
        push_metadata_chunks(&mut out, channels, &rest);
    } else {
        push_metadata_chunks(&mut out, channels, metadata);
    }

    // `pakt`: packet count, valid frames, priming and remainder frames, then each
    // packet's size as a big-endian base-128 number.
    let mut pakt = Vec::with_capacity(24 + packet_sizes.len() * 2);
    pakt.extend_from_slice(&(packet_sizes.len() as i64).to_be_bytes());
    pakt.extend_from_slice(&(frames as i64).to_be_bytes());
    pakt.extend_from_slice(&0i32.to_be_bytes());
    let remainder = packet_sizes.len() * FRAME - frames;
    pakt.extend_from_slice(&(remainder as i32).to_be_bytes());
    for &size in &packet_sizes {
        push_varint(&mut pakt, size as u64);
    }
    push(&mut out, b"pakt", &pakt);

    out.extend_from_slice(b"data");
    out.extend_from_slice(&(4 + data.len() as u64).to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes()); // edit count
    out.extend_from_slice(&data);
    Ok(out)
}

/// CAF's variable-length integer: 7 bits a byte, most significant first, the high bit
/// set on every byte but the last.
fn push_varint(out: &mut Vec<u8>, value: u64) {
    let mut groups = [0u8; 10];
    let mut count = 0;
    let mut v = value;
    loop {
        groups[count] = (v & 0x7f) as u8;
        count += 1;
        v >>= 7;
        if v == 0 {
            break;
        }
    }
    for i in (0..count).rev() {
        out.push(groups[i] | if i > 0 { 0x80 } else { 0 });
    }
}

/// Big-endian bit writer.
#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    acc: u64,
    count: u32,
}

impl Bits {
    /// Writes the low `n` (≤ 32) bits of `value`, most significant first.
    fn put(&mut self, value: u32, n: u32) {
        if n == 0 {
            return;
        }
        let value = u64::from(value) & ((1u64 << n) - 1);
        self.acc = (self.acc << n) | value;
        self.count += n;
        while self.count >= 8 {
            self.count -= 8;
            self.bytes.push((self.acc >> self.count) as u8);
        }
        self.acc &= (1u64 << self.count) - 1;
    }

    fn len(&self) -> usize {
        self.bytes.len() * 8 + self.count as usize
    }

    fn append(&mut self, other: &Bits) {
        for &byte in &other.bytes {
            self.put(u32::from(byte), 8);
        }
        self.put(other.acc as u32, other.count);
    }

    fn finish(mut self) -> Vec<u8> {
        let pad = (8 - self.count % 8) % 8;
        self.put(0, pad);
        self.bytes
    }
}

/// One channel's best compressed form.
struct Coded {
    order: usize,
    /// The coefficients the frame starts from (written in the header).
    start: [i16; 8],
    /// The coefficients after the frame (carried to the next one).
    end: [i16; 8],
    residual_bits: Bits,
}

struct Encoder {
    depth: AlacDepth,
    elements: &'static [u32],
    /// Per stream channel, per entry of `ORDERS`: the adaptive coefficients.
    coefs: Vec<[[i16; 8]; 2]>,
    residuals: Vec<i32>,
}

impl Encoder {
    fn new(channels: usize, depth: AlacDepth) -> Self {
        // Apple's `init_coefs`: 38/16, -29/16, -2/16 at the coefficient precision.
        let den = 1i32 << DEN_SHIFT;
        let mut initial = [0i16; 8];
        initial[0] = ((38 * den) >> 4) as i16;
        initial[1] = ((-29 * den) >> 4) as i16;
        initial[2] = ((-2 * den) >> 4) as i16;
        Self {
            depth,
            elements: layout(channels).0,
            coefs: vec![[initial; 2]; channels],
            residuals: vec![0; FRAME],
        }
    }

    /// One packet: every element, the end tag, byte-aligned.
    fn frame(&mut self, input: &[&[i32]]) -> Vec<u8> {
        let mut out = Bits::default();
        let mut channel = 0;
        let mut instance = [0u32; 2];
        for &element in self.elements {
            out.put(element, 3);
            out.put(instance[element as usize], 4);
            instance[element as usize] += 1;
            if element == ID_CPE {
                self.pair(&mut out, channel, input[channel], input[channel + 1]);
                channel += 2;
            } else {
                self.single(&mut out, channel, input[channel]);
                channel += 1;
            }
        }
        out.put(ID_END, 3);
        out.finish()
    }

    fn header(&self, out: &mut Bits, frames: usize, shifted: u32, escape: bool) {
        let partial = frames != FRAME;
        out.put(0, 12);
        out.put(
            (u32::from(partial) << 3) | (shifted << 1) | u32::from(escape),
            4,
        );
        if partial {
            out.put(frames as u32, 32);
        }
    }

    fn single(&mut self, out: &mut Bits, channel: usize, x: &[i32]) {
        let shifted = self.depth.bytes_shifted();
        let shift = shifted * 8;
        let chan_bits = self.depth.bits() - shift;
        let u: Vec<i32> = x.iter().map(|&s| s >> shift).collect();
        let coded = self.best(channel, &u, chan_bits);
        let compressed = coded.as_ref().map(|c| {
            16 + 16 + 16 + 16 * c.order + x.len() * shift as usize + c.residual_bits.len()
        });
        let escape = x.len() * self.depth.bits() as usize;
        match (coded, compressed) {
            (Some(c), Some(size)) if size < escape => {
                self.header(out, x.len(), shifted, false);
                out.put(0, 16); // mixBits, mixRes
                write_channel_header(out, &c);
                for &s in x {
                    out.put(s as u32, shift);
                }
                out.append(&c.residual_bits);
                self.keep(channel, &c);
            }
            _ => {
                self.header(out, x.len(), 0, true);
                for &s in x {
                    out.put(s as u32, self.depth.bits());
                }
            }
        }
    }

    fn pair(&mut self, out: &mut Bits, channel: usize, l: &[i32], r: &[i32]) {
        let shifted = self.depth.bytes_shifted();
        let shift = shifted * 8;
        let chan_bits = self.depth.bits() - shift + 1;
        let (ls, rs): (Vec<i32>, Vec<i32>) = (
            l.iter().map(|&s| s >> shift).collect(),
            r.iter().map(|&s| s >> shift).collect(),
        );
        let mut best: Option<(u32, Coded, Coded, usize)> = None;
        for mix_res in MIX_RES {
            let (u, v): (Vec<i32>, Vec<i32>) = if mix_res == 0 {
                (ls.clone(), rs.clone())
            } else {
                let m2 = (1i32 << MIX_BITS) - mix_res as i32;
                ls.iter()
                    .zip(&rs)
                    .map(|(&a, &b)| ((mix_res as i32 * a + m2 * b) >> MIX_BITS, a - b))
                    .unzip()
            };
            let (Some(cu), Some(cv)) = (
                self.best(channel, &u, chan_bits),
                self.best(channel + 1, &v, chan_bits),
            ) else {
                continue;
            };
            let size = cu.residual_bits.len() + cv.residual_bits.len() + 16 * (cu.order + cv.order);
            if best.as_ref().is_none_or(|b| size < b.3) {
                best = Some((mix_res, cu, cv, size));
            }
        }
        let escape = 2 * l.len() * self.depth.bits() as usize;
        match best {
            // 32-bit pairs stay compressed even when that's no smaller: FFmpeg refuses
            // an escaped 32-bit pair (it checks the predictor width, 33 bits, before
            // seeing that the samples are uncompressed).
            Some((mix_res, cu, cv, size))
                if self.depth == AlacDepth::Bits32
                    || 16 + 16 + 32 + size + 2 * l.len() * (shift as usize) < escape =>
            {
                self.header(out, l.len(), shifted, false);
                if mix_res == 0 {
                    out.put(0, 16);
                } else {
                    out.put(MIX_BITS, 8);
                    out.put(mix_res, 8);
                }
                write_channel_header(out, &cu);
                write_channel_header(out, &cv);
                for (&a, &b) in l.iter().zip(r) {
                    out.put(a as u32, shift);
                    out.put(b as u32, shift);
                }
                out.append(&cu.residual_bits);
                out.append(&cv.residual_bits);
                self.keep(channel, &cu);
                self.keep(channel + 1, &cv);
            }
            _ => {
                self.header(out, l.len(), 0, true);
                for (&a, &b) in l.iter().zip(r) {
                    out.put(a as u32, self.depth.bits());
                    out.put(b as u32, self.depth.bits());
                }
            }
        }
    }

    /// Carries the adapted coefficients of the order used to the next frame.
    fn keep(&mut self, channel: usize, coded: &Coded) {
        if coded.order > 0 {
            self.coefs[channel][order_index(coded.order)] = coded.end;
        }
    }

    /// The smallest coding of one channel's (already shifted and mixed) samples, or
    /// `None` when every order hits an edge decoders disagree on.
    fn best(&mut self, channel: usize, u: &[i32], chan_bits: u32) -> Option<Coded> {
        let mut best: Option<Coded> = None;
        for order in ORDERS {
            // A frame no longer than the order has nothing to predict (and some decoders
            // index past it).
            if order > 0 && u.len() <= order {
                continue;
            }
            let start = if order == 0 {
                [0; 8]
            } else {
                self.coefs[channel][order_index(order)]
            };
            let mut end = start;
            let residuals = &mut self.residuals[..u.len()];
            if !predict(u, residuals, &mut end[..order], chan_bits) {
                continue;
            }
            let mut bits = Bits::default();
            if !encode_residuals(residuals, chan_bits, &mut bits) {
                continue;
            }
            if best
                .as_ref()
                .is_none_or(|b| bits.len() + 16 * order < b.residual_bits.len() + 16 * b.order)
            {
                best = Some(Coded {
                    order,
                    start,
                    end,
                    residual_bits: bits,
                });
            }
        }
        best
    }
}

/// Where an order's coefficients are kept (order 0 has none).
fn order_index(order: usize) -> usize {
    usize::from(order == 8)
}

fn write_channel_header(out: &mut Bits, coded: &Coded) {
    out.put(DEN_SHIFT, 8); // mode 0 in the high nibble
    out.put((PB_FACTOR << 5) | coded.order as u32, 8);
    for &c in &coded.start[..coded.order] {
        out.put(c as u16 as u32, 16);
    }
}

/// Sign-extends the low `bits` bits.
fn clip(value: i64, bits: u32) -> i32 {
    let shift = 32 - bits;
    ((value as i32) << shift) >> shift
}

fn fits_i32(value: i64) -> bool {
    i32::try_from(value).is_ok()
}

/// Apple's `pc_block`: residuals of the adaptive predictor, adapting `coefs` (its
/// length is the order) as the decoder will. False when a sum would leave 32 bits or a
/// coefficient 16 bits, where decoders' arithmetic differs.
fn predict(input: &[i32], residuals: &mut [i32], coefs: &mut [i16], chan_bits: u32) -> bool {
    let order = coefs.len();
    let n = input.len();
    if n == 0 {
        return true;
    }
    residuals[0] = input[0];
    let warm_up = if order == 0 { n } else { (order + 1).min(n) };
    for j in 1..warm_up {
        residuals[j] = if order == 0 {
            input[j]
        } else {
            clip(i64::from(input[j]) - i64::from(input[j - 1]), chan_bits)
        };
    }
    if order == 0 {
        return true;
    }
    let half = 1i64 << (DEN_SHIFT - 1);
    for j in order + 1..n {
        let top = input[j - order - 1];
        let mut sum = 0i64;
        for k in 0..order {
            let product = i64::from(coefs[k]) * (i64::from(input[j - 1 - k]) - i64::from(top));
            sum += product;
            if !fits_i32(product) || !fits_i32(sum) {
                return false;
            }
        }
        if !fits_i32(sum + half) {
            return false;
        }
        let prediction = (sum + half) >> DEN_SHIFT;
        let del = clip(i64::from(input[j]) - i64::from(top) - prediction, chan_bits);
        residuals[j] = del;

        let mut del0 = del;
        if del != 0 {
            let positive = del > 0;
            for k in (0..order).rev() {
                let dd = top - input[j - 1 - k];
                let sgn = dd.signum();
                let adjusted = if positive {
                    i32::from(coefs[k]) - sgn
                } else {
                    i32::from(coefs[k]) + sgn
                };
                let Ok(adjusted) = i16::try_from(adjusted) else {
                    return false;
                };
                coefs[k] = adjusted;
                let weight = (order - k) as i32;
                if positive {
                    del0 -= weight * ((sgn * dd) >> DEN_SHIFT);
                    if del0 <= 0 {
                        break;
                    }
                } else {
                    del0 -= weight * ((-sgn * dd) >> DEN_SHIFT);
                    if del0 >= 0 {
                        break;
                    }
                }
            }
        }
    }
    true
}

/// `31 - clz((x >> 9) + 3)` (Apple's `lg3a` of the mean).
fn lg3a(mean: u32) -> u32 {
    31 - ((mean >> 9) + 3).leading_zeros()
}

/// One Golomb-coded value with parameter `k`, escaped to `escape_bits` raw bits past a
/// prefix of 9.
fn put_scalar(out: &mut Bits, value: u32, k: u32, escape_bits: u32) {
    let divisor = (1u32 << k) - 1;
    let quotient = value / divisor;
    if quotient < 9 {
        out.put((1 << quotient) - 1, quotient);
        let remainder = value - quotient * divisor;
        if remainder == 0 {
            out.put(0, k); // the prefix's 0, then k - 1 zero bits
        } else {
            out.put(remainder + 1, k + 1); // the prefix's 0, then k bits
        }
    } else {
        out.put(0x1ff, 9);
        out.put(value, escape_bits);
    }
}

/// Apple's `dyn_comp`: the adaptive Golomb code with runs of zeros. False at the one
/// point where Apple's decoder and others clamp the mean differently.
fn encode_residuals(residuals: &[i32], chan_bits: u32, out: &mut Bits) -> bool {
    let multiplier = PB0 * PB_FACTOR / 4;
    let mut mean = MB0;
    let mut zero_mode = 0u32;
    let n = residuals.len();
    let mut c = 0;
    while c < n {
        let k = lg3a(mean).min(KB0);
        let del = residuals[c];
        let folded = if del < 0 {
            del.unsigned_abs() * 2 - 1
        } else {
            del as u32 * 2
        };
        let value = folded - zero_mode;
        if value == 0xffff && zero_mode == 1 {
            return false;
        }
        put_scalar(out, value, k, chan_bits);
        c += 1;
        if folded > 0xffff {
            mean = 0xffff;
        } else {
            mean -= (multiplier * mean) >> 9;
            mean += multiplier * folded;
        }
        zero_mode = 0;
        if mean < 128 && c < n {
            let mut zeros = 0u32;
            while c < n && residuals[c] == 0 {
                zeros += 1;
                c += 1;
            }
            let k = (mean.leading_zeros() - 24 + ((mean + 16) >> 6)).min(KB0);
            put_scalar(out, zeros, k, 16);
            // Frames are 4096 samples, so a run is always shorter than 0xffff.
            zero_mode = 1;
            mean = 0;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caf_varints_are_base_128_most_significant_first() {
        let mut out = Vec::new();
        for value in [0, 127, 128, 4096, 0x3fff, 0x4000] {
            push_varint(&mut out, value);
        }
        assert_eq!(
            out,
            [
                0, 0x7f, 0x81, 0x00, 0xa0, 0x00, 0xff, 0x7f, 0x81, 0x80, 0x00
            ]
        );
    }

    #[test]
    fn the_bit_writer_packs_most_significant_bits_first() {
        let mut bits = Bits::default();
        bits.put(0b101, 3);
        bits.put(0xffff_ffff, 32);
        bits.put(0, 5);
        assert_eq!(bits.len(), 40);
        let mut other = Bits::default();
        other.put(1, 1);
        bits.append(&other);
        assert_eq!(
            bits.finish(),
            [0b1011_1111, 0xff, 0xff, 0xff, 0b1110_0000, 0x80]
        );
    }

    #[test]
    fn golomb_codes_take_the_lengths_apples_decoder_reads() {
        // k = 3: divisor 7. 0 → "0" + "00"; 8 → "1" "0" + 3 bits of 2.
        let mut bits = Bits::default();
        put_scalar(&mut bits, 0, 3, 16);
        assert_eq!(bits.len(), 3);
        let mut bits = Bits::default();
        put_scalar(&mut bits, 8, 3, 16);
        assert_eq!(bits.len(), 1 + 1 + 3);
        // A quotient of 9 or more escapes: nine 1s and the raw value.
        let mut bits = Bits::default();
        put_scalar(&mut bits, 63, 3, 16);
        assert_eq!(bits.len(), 9 + 16);
    }
}
