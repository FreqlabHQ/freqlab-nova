//! FLAC frames (RFC 9639): one fixed-size block of every channel at a time.
//!
//! Each channel becomes the smallest of a constant, verbatim, fixed-predictor (orders 0
//! to 4) or LPC subframe (orders up to 12: Levinson-Durbin on a windowed
//! autocorrelation, coefficients quantized with error feedback, as libFLAC does), with
//! its residual Rice-coded in partitions (partition order and parameter searched,
//! escaped to plain binary where that is smaller). Low bits that are zero in every
//! sample ("wasted bits") are dropped first. Stereo frames also try left/side,
//! side/right and mid/side. How hard each search runs is the compression level.
//!
//! What decoders read is kept inside the edges they agree on: every residual and every
//! prediction fits a 32-bit integer (RFC 9639 §9.2.6; symphonia, FFmpeg and libFLAC all
//! assume it), LPC shifts are never negative, and a predictor that would leave those
//! bounds isn't used. Verbatim is always possible, so any block encodes. Predictions
//! and residuals are computed in `i64` and checked, so 32-bit samples need no special
//! case there. 32-bit stereo is coded as left and right only: a side channel needs 33
//! bits, which RFC 9639 allows but symphonia 0.6 (Nova's reader) can't decode.

use symphonia::core::checksum::{Crc8Ccitt, Crc16Ansi};
use symphonia::core::io::Monitor;

use super::lpc::{
    MAX_LPC_ORDER, MAX_PRECISION, MIN_PRECISION, autocorrelation, best_fixed_order,
    default_precision, expected_bits, fixed_residuals, levinson_durbin, lpc_residuals,
    quantize_coefficients, tukey,
};

/// Largest Rice parameter of the 5-bit method (31 is its escape code).
const MAX_RICE: u32 = 30;
/// Largest Rice parameter of the 4-bit method (15 is its escape code).
const MAX_NARROW_RICE: u32 = 14;
/// Bits in a subframe header without wasted bits: padding, type, wasted flag.
const SUBFRAME_HEADER: u64 = 8;

/// How the channels of a stereo frame are tried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stereo {
    /// Left and right as they are.
    Independent,
    /// Pick the pair whose fixed predictors code smallest, then search only those two.
    Estimate,
    /// Search all four channels and keep the smallest pair (libFLAC's `-m`).
    Exhaustive,
}

/// The search behind a compression level, modelled on libFLAC's `-0` to `-8`.
#[derive(Debug, Clone, Copy)]
pub(super) struct Effort {
    max_lpc_order: usize,
    max_partition_order: u32,
    stereo: Stereo,
    /// Every LPC order rather than the one the prediction error points at.
    every_order: bool,
    /// Coefficient precisions around the default rather than the default alone.
    precision_search: bool,
    /// Tukey window ratios tried for the autocorrelation.
    windows: &'static [f64],
}

impl Effort {
    /// Levels above 8 search as 8 does.
    pub(super) fn level(level: u8) -> Self {
        let (max_lpc_order, max_partition_order, stereo) = match level {
            0 => (0, 3, Stereo::Independent),
            1 => (0, 3, Stereo::Estimate),
            2 => (0, 3, Stereo::Exhaustive),
            3 => (6, 4, Stereo::Independent),
            4 => (8, 4, Stereo::Estimate),
            5 => (8, 5, Stereo::Exhaustive),
            6 => (8, 6, Stereo::Exhaustive),
            _ => (12, 6, Stereo::Exhaustive),
        };
        Self {
            max_lpc_order,
            max_partition_order,
            stereo,
            every_order: level >= 8,
            precision_search: level >= 6,
            windows: if level >= 8 { &[0.5, 1.0] } else { &[0.5] },
        }
    }
}

/// The frame header's stereo decorrelation (and how each subframe's depth grows).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Assignment {
    Independent,
    LeftSide,
    SideRight,
    MidSide,
}

/// One frame's channels, encoded at a fixed sample depth and rate.
pub(super) struct FrameEncoder {
    bits: u32,
    sample_rate: u32,
    effort: Effort,
    /// Windows for blocks of `window_len` samples, one per [`Effort::windows`] ratio.
    window_len: usize,
    windows: Vec<Vec<f64>>,
    windowed: Vec<f64>,
    trial: Vec<i32>,
    partitions: Vec<(u64, u32)>,
    /// Tests pin the stereo decorrelation of exhaustive-search levels.
    #[cfg(test)]
    pub(super) forced: Option<Assignment>,
}

impl FrameEncoder {
    /// `bits` is 8 to 32.
    pub(super) fn new(bits: u32, sample_rate: u32, effort: Effort) -> Self {
        Self {
            bits,
            sample_rate,
            effort,
            window_len: 0,
            windows: Vec::new(),
            windowed: Vec::new(),
            trial: Vec::new(),
            partitions: Vec::new(),
            #[cfg(test)]
            forced: None,
        }
    }

    /// Appends frame `number` (below 2^31) holding `channels` (1 to 8, each the same
    /// 1 to 65,535 samples) to `out`.
    pub(super) fn encode(&mut self, number: u32, channels: &[&[i32]], out: &mut Vec<u8>) {
        let len = channels[0].len();
        let bits = self.bits;
        let (assignment, subframes) = if channels.len() == 2 {
            self.stereo(channels[0], channels[1])
        } else {
            let subframes = channels
                .iter()
                .map(|samples| self.analyse(samples, bits, true))
                .collect();
            (Assignment::Independent, subframes)
        };

        let start = out.len();
        let mut writer = BitWriter::new(out);
        self.frame_header(&mut writer, number, len, channels.len(), assignment);
        let mut crc8 = Crc8Ccitt::new(0);
        crc8.process_buf_bytes(&writer.bytes[start..]);
        writer.put(u64::from(crc8.crc()), 8);
        for subframe in &subframes {
            write_subframe(&mut writer, subframe);
        }
        writer.align();
        let mut crc16 = Crc16Ansi::new(0);
        crc16.process_buf_bytes(&writer.bytes[start..]);
        writer.put(u64::from(crc16.crc()), 16);
    }

    /// The smallest decorrelation the effort allows, with its two subframes in stream
    /// order (side second, except side/right).
    fn stereo(&mut self, left: &[i32], right: &[i32]) -> (Assignment, Vec<Subframe>) {
        let bits = self.bits;
        if self.effort.stereo == Stereo::Independent || bits >= 32 {
            let l = self.analyse(left, bits, true);
            let r = self.analyse(right, bits, true);
            return (Assignment::Independent, vec![l, r]);
        }
        // Below 32 bits, an `i32` holds the side channel's extra bit.
        let side: Vec<i32> = left.iter().zip(right).map(|(&l, &r)| l - r).collect();
        let mid: Vec<i32> = left
            .iter()
            .zip(right)
            .map(|(&l, &r)| (l + r) >> 1)
            .collect();
        let full = self.effort.stereo == Stereo::Exhaustive;
        let costs = [
            self.analyse(left, bits, full),
            self.analyse(right, bits, full),
            self.analyse(&side, bits + 1, full),
            self.analyse(&mid, bits, full),
        ];
        let [l, r, s, m] = costs.each_ref().map(|subframe| subframe.cost);
        let choices = [
            (Assignment::Independent, l + r),
            (Assignment::LeftSide, l + s),
            (Assignment::SideRight, s + r),
            (Assignment::MidSide, m + s),
        ];
        let (assignment, _) =
            choices.into_iter().fold(
                choices[0],
                |best, choice| if choice.1 < best.1 { choice } else { best },
            );
        #[cfg(test)]
        let assignment = self.forced.unwrap_or(assignment);
        let [l, r, s, m] = costs;
        if full {
            let subframes = match assignment {
                Assignment::Independent => vec![l, r],
                Assignment::LeftSide => vec![l, s],
                Assignment::SideRight => vec![s, r],
                Assignment::MidSide => vec![m, s],
            };
            return (assignment, subframes);
        }
        let inputs = [(left, bits), (right, bits), (&side, bits + 1), (&mid, bits)];
        let pair = match assignment {
            Assignment::Independent => [0, 1],
            Assignment::LeftSide => [0, 2],
            Assignment::SideRight => [2, 1],
            Assignment::MidSide => [3, 2],
        };
        let subframes = pair
            .iter()
            .map(|&i| self.analyse(inputs[i].0, inputs[i].1, true))
            .collect();
        (assignment, subframes)
    }

    fn frame_header(
        &self,
        out: &mut BitWriter,
        number: u32,
        len: usize,
        channels: usize,
        assignment: Assignment,
    ) {
        // Sync code, reserved bit, fixed-blocksize strategy.
        out.put(0xfff8, 16);
        let (size_code, size_extra) = block_size_code(len);
        let (rate_code, rate_extra) = sample_rate_code(self.sample_rate);
        out.put(size_code, 4);
        out.put(rate_code, 4);
        let channel_code = match assignment {
            Assignment::Independent => channels as u64 - 1,
            Assignment::LeftSide => 8,
            Assignment::SideRight => 9,
            Assignment::MidSide => 10,
        };
        out.put(channel_code, 4);
        out.put(sample_size_code(self.bits), 3);
        out.put(0, 1);
        put_utf8(out, number);
        if let Some((value, width)) = size_extra {
            out.put(value, width);
        }
        if let Some((value, width)) = rate_extra {
            out.put(value, width);
        }
    }

    /// The smallest subframe for `samples` at `bits` (the frame's depth, one more for a
    /// side channel). `lpc: false` stops at the fixed predictors (a quick estimate).
    fn analyse(&mut self, samples: &[i32], bits: u32, lpc: bool) -> Subframe {
        let len = samples.len();
        let first = samples[0];
        if samples.iter().all(|&s| s == first) {
            return Subframe {
                kind: Kind::Constant,
                wasted: 0,
                depth: bits,
                samples: vec![first],
                residuals: Vec::new(),
                rice: Rice::default(),
                cost: SUBFRAME_HEADER + u64::from(bits),
            };
        }
        let ones = samples.iter().fold(0, |acc, &s| acc | s);
        let wasted = ones.trailing_zeros().min(bits - 1);
        let shifted: Vec<i32>;
        let x: &[i32] = if wasted > 0 {
            shifted = samples.iter().map(|&s| s >> wasted).collect();
            &shifted
        } else {
            samples
        };
        let depth = bits - wasted;
        let header = SUBFRAME_HEADER + u64::from(wasted);

        let mut best = Subframe {
            kind: Kind::Verbatim,
            wasted,
            depth,
            samples: Vec::new(),
            residuals: Vec::new(),
            rice: Rice::default(),
            cost: header + len as u64 * u64::from(depth),
        };
        let fixed = if self.effort.every_order {
            0..=4.min(len - 1)
        } else {
            let order = best_fixed_order(x);
            order..=order
        };
        for order in fixed {
            if fixed_residuals(x, order, &mut self.trial) {
                let rice = self.plan_rice(order, len);
                let cost = header + order as u64 * u64::from(depth) + rice.cost;
                self.consider(&mut best, Kind::Fixed(order), rice, cost);
            }
        }
        let max_order = self.effort.max_lpc_order.min(len - 1);
        if lpc && max_order > 0 {
            self.search_lpc(x, header, max_order, &mut best);
        }
        let kept = match best.kind {
            Kind::Verbatim => len,
            Kind::Fixed(order) | Kind::Lpc { order, .. } => order,
            Kind::Constant => 0,
        };
        best.samples = x[..kept].to_vec();
        best
    }

    /// LPC at the orders and windows the effort allows with the default precision, then
    /// the other precisions for the best of them.
    fn search_lpc(&mut self, x: &[i32], header: u64, max_order: usize, best: &mut Subframe) {
        let len = x.len();
        let depth = best.depth;
        if self.window_len != len {
            self.windows = self
                .effort
                .windows
                .iter()
                .map(|&ratio| tukey(len, ratio))
                .collect();
            self.window_len = len;
        }
        let default_precision = default_precision(depth, len);
        // The best predictor so far, before quantizing.
        let mut chosen: Option<[f64; MAX_LPC_ORDER]> = None;
        for w in 0..self.windows.len() {
            self.windowed.clear();
            self.windowed.extend(
                x.iter()
                    .zip(&self.windows[w])
                    .map(|(&s, &g)| f64::from(s) * g),
            );
            let mut autoc = [0.0; MAX_LPC_ORDER + 1];
            autocorrelation(&self.windowed, &mut autoc[..=max_order]);
            let mut lp = [[0.0; MAX_LPC_ORDER]; MAX_LPC_ORDER];
            let mut errors = [0.0; MAX_LPC_ORDER];
            let orders = levinson_durbin(&autoc[..=max_order], &mut lp, &mut errors);
            if orders == 0 {
                continue;
            }
            let estimate = |order: usize| {
                expected_bits(errors[order - 1], len) * (len - order) as f64
                    + f64::from(order as u32 * (default_precision + depth))
            };
            let tried = if self.effort.every_order {
                1..=orders
            } else {
                let order = (2..=orders).fold(1, |best, order| {
                    if estimate(order) < estimate(best) {
                        order
                    } else {
                        best
                    }
                });
                order..=order
            };
            for order in tried {
                if self.try_lpc(x, &lp[order - 1][..order], default_precision, header, best) {
                    chosen = Some(lp[order - 1]);
                }
            }
        }
        if let (true, Some(lp), Kind::Lpc { order, .. }) =
            (self.effort.precision_search, chosen, best.kind)
        {
            let low = default_precision.saturating_sub(2).max(MIN_PRECISION);
            let high = (default_precision + 2).min(MAX_PRECISION);
            for precision in (low..=high).filter(|&p| p != default_precision) {
                self.try_lpc(x, &lp[..order], precision, header, best);
            }
        }
    }

    /// Codes `x` with predictor `lp` quantized to `precision` bits; true if that beat
    /// `best` (and replaced it).
    fn try_lpc(
        &mut self,
        x: &[i32],
        lp: &[f64],
        precision: u32,
        header: u64,
        best: &mut Subframe,
    ) -> bool {
        let order = lp.len();
        let mut coefs = [0i32; MAX_LPC_ORDER];
        let Some(shift) = quantize_coefficients(lp, precision, &mut coefs) else {
            return false;
        };
        if !lpc_residuals(x, &coefs[..order], shift, &mut self.trial) {
            return false;
        }
        let rice = self.plan_rice(order, x.len());
        let cost = header + order as u64 * u64::from(best.depth + precision) + 4 + 5 + rice.cost;
        let kind = Kind::Lpc {
            order,
            precision,
            shift,
            coefs,
        };
        self.consider(best, kind, rice, cost)
    }

    /// Makes the residuals just computed in `trial` the best coding if they cost less;
    /// true if they did.
    fn consider(&mut self, best: &mut Subframe, kind: Kind, rice: Rice, cost: u64) -> bool {
        if cost >= best.cost {
            return false;
        }
        best.kind = kind;
        best.rice = rice;
        best.cost = cost;
        std::mem::swap(&mut best.residuals, &mut self.trial);
        true
    }

    /// The cheapest partitioning of the residuals in `trial` (a block of `len` samples
    /// whose first `order` are warm-up samples).
    fn plan_rice(&mut self, order: usize, len: usize) -> Rice {
        let residuals = &self.trial;
        let top = (0..=self.effort.max_partition_order)
            .rev()
            .find(|&p| len.is_multiple_of(1 << p) && (p == 0 || len >> p > order))
            .unwrap_or(0);
        // Sum and largest zigzag value of each partition at the top order.
        let size = len >> top;
        self.partitions.clear();
        let mut at = 0;
        for p in 0..1usize << top {
            let count = if p == 0 { size - order } else { size };
            let (sum, max) =
                residuals[at..at + count]
                    .iter()
                    .fold((0u64, 0u32), |(sum, max), &r| {
                        let u = zigzag(r);
                        (sum + u64::from(u), max.max(u))
                    });
            self.partitions.push((sum, max));
            at += count;
        }
        let mut best = Rice {
            cost: u64::MAX,
            ..Rice::default()
        };
        let mut partition_order = top;
        loop {
            let size = len >> partition_order;
            let mut params = Vec::with_capacity(self.partitions.len());
            let mut cost = 0u64;
            for (p, &(sum, max)) in self.partitions.iter().enumerate() {
                let count = if p == 0 { size - order } else { size } as u64;
                let (param, bits) = partition_code(count, sum, max);
                params.push(param);
                cost += bits;
            }
            let wide = params.iter().any(|param| match param {
                Param::Rice(k) => *k > MAX_NARROW_RICE,
                Param::Escape(_) => false,
            });
            let param_bits = if wide { 5 } else { 4 };
            cost += 2 + 4 + params.len() as u64 * param_bits;
            if cost < best.cost {
                best = Rice {
                    partition_order,
                    wide,
                    params,
                    cost,
                };
            }
            if partition_order == 0 {
                break;
            }
            partition_order -= 1;
            let merged = self.partitions.len() / 2;
            for p in 0..merged {
                let (a, b) = (self.partitions[2 * p], self.partitions[2 * p + 1]);
                self.partitions[p] = (a.0 + b.0, a.1.max(b.1));
            }
            self.partitions.truncate(merged);
        }
        best
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Constant,
    Verbatim,
    Fixed(usize),
    Lpc {
        order: usize,
        precision: u32,
        shift: u32,
        coefs: [i32; MAX_LPC_ORDER],
    },
}

/// One channel's chosen coding, with its size in bits.
#[derive(Debug)]
struct Subframe {
    kind: Kind,
    /// Low zero bits dropped from every sample.
    wasted: u32,
    /// Bits per sample after dropping them.
    depth: u32,
    /// The samples written as they are (shifted by `wasted`): one for a constant, all for
    /// verbatim, the warm-up samples of a predictor.
    samples: Vec<i32>,
    residuals: Vec<i32>,
    rice: Rice,
    cost: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Param {
    Rice(u32),
    /// Plain signed integers of this many bits (1 to 31).
    Escape(u32),
}

#[derive(Debug, Default)]
struct Rice {
    partition_order: u32,
    /// The 5-bit parameter method (some parameter is above 14).
    wide: bool,
    params: Vec<Param>,
    /// Estimated bits of the whole residual section (see [`partition_code`]).
    cost: u64,
}

fn zigzag(r: i32) -> u32 {
    (r.wrapping_shl(1) ^ (r >> 31)) as u32
}

/// The cheaper of Rice coding and escaping for a partition of `count` residuals whose
/// zigzag values add up to `sum` and peak at `max`, and its estimated bits after the
/// parameter. Rice with parameter `k` takes `count * (k + 1)` bits plus the quotients,
/// estimated as libFLAC does: `sum >> k`, less the half a bit per value that each
/// quotient's rounding down saves on average. The best `k` is within one of
/// `log2(sum / count)`.
fn partition_code(count: u64, sum: u64, max: u32) -> (Param, u64) {
    if count == 0 {
        return (Param::Rice(0), 0);
    }
    let mean = sum / count;
    let estimate = if mean == 0 {
        0
    } else {
        63 - mean.leading_zeros()
    };
    let (mut param, mut bits) = (Param::Rice(0), u64::MAX);
    for k in estimate.saturating_sub(1)..=(estimate + 1).min(MAX_RICE) {
        let rounding = if k > 0 { count / 2 } else { 0 };
        let size = count * u64::from(k + 1) + (sum >> k) - rounding;
        if size < bits {
            (param, bits) = (Param::Rice(k), size);
        }
    }
    // Signed width of the largest magnitude: zigzag >> 1 is |r| or |r| - 1.
    let width = 33 - (max >> 1).leading_zeros();
    if width <= 31 {
        let size = 5 + count * u64::from(width);
        if size < bits {
            (param, bits) = (Param::Escape(width), size);
        }
    }
    (param, bits)
}
/// The frame header's block size code and the value that follows it, if any.
fn block_size_code(len: usize) -> (u64, Option<(u64, u32)>) {
    match len {
        192 => (1, None),
        576 | 1152 | 2304 | 4608 => (2 + (len / 576).trailing_zeros() as u64, None),
        256 | 512 | 1024 | 2048 | 4096 | 8192 | 16384 | 32768 => {
            (8 + (len / 256).trailing_zeros() as u64, None)
        }
        1..=256 => (6, Some((len as u64 - 1, 8))),
        _ => (7, Some((len as u64 - 1, 16))),
    }
}

/// The frame header's sample rate code and the value that follows it, if any; 0 (see
/// STREAMINFO) for rates no code holds.
fn sample_rate_code(rate: u32) -> (u64, Option<(u64, u32)>) {
    let table = [
        88_200, 176_400, 192_000, 8_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000, 96_000,
    ];
    if let Some(i) = table.iter().position(|&r| r == rate) {
        return (i as u64 + 1, None);
    }
    let rate = u64::from(rate);
    if rate % 1000 == 0 && rate / 1000 <= 255 {
        (12, Some((rate / 1000, 8)))
    } else if rate <= 65_535 {
        (13, Some((rate, 16)))
    } else if rate % 10 == 0 && rate / 10 <= 65_535 {
        (14, Some((rate / 10, 16)))
    } else {
        (0, None)
    }
}

fn sample_size_code(bits: u32) -> u64 {
    match bits {
        8 => 1,
        12 => 2,
        16 => 4,
        20 => 5,
        24 => 6,
        32 => 7,
        _ => 0,
    }
}

/// The frame number in FLAC's UTF-8-like coding (below 2^31: one to six bytes).
fn put_utf8(out: &mut BitWriter, value: u32) {
    let value = u64::from(value);
    if value < 0x80 {
        out.put(value, 8);
        return;
    }
    let continuation = match value {
        0x80..0x800 => 1,
        0x800..0x1_0000 => 2,
        0x1_0000..0x20_0000 => 3,
        0x20_0000..0x400_0000 => 4,
        _ => 5,
    };
    let lead_marker = (0xff00u64 >> (continuation + 1)) & 0xff;
    out.put(lead_marker | (value >> (6 * continuation)), 8);
    for i in (0..continuation).rev() {
        out.put(0x80 | ((value >> (6 * i)) & 0x3f), 8);
    }
}

fn write_subframe(out: &mut BitWriter, subframe: &Subframe) {
    let depth = subframe.depth;
    let kind = match subframe.kind {
        Kind::Constant => 0,
        Kind::Verbatim => 1,
        Kind::Fixed(order) => 8 | order as u64,
        Kind::Lpc { order, .. } => 0x20 | (order as u64 - 1),
    };
    // A zero padding bit, then the 6-bit type.
    out.put(kind, 7);
    if subframe.wasted > 0 {
        out.put(1, 1);
        out.zeros(u64::from(subframe.wasted) - 1);
        out.put(1, 1);
    } else {
        out.put(0, 1);
    }
    for &s in &subframe.samples {
        out.put_signed(s, depth);
    }
    match subframe.kind {
        Kind::Constant | Kind::Verbatim => return,
        Kind::Fixed(_) => {}
        Kind::Lpc {
            order,
            precision,
            shift,
            coefs,
        } => {
            out.put(u64::from(precision - 1), 4);
            out.put(u64::from(shift), 5);
            for &c in &coefs[..order] {
                out.put_signed(c, precision);
            }
        }
    }
    write_residuals(out, subframe);
}

fn write_residuals(out: &mut BitWriter, subframe: &Subframe) {
    let rice = &subframe.rice;
    let (param_bits, escape) = if rice.wide { (5, 31) } else { (4, 15) };
    out.put(u64::from(rice.wide), 2);
    out.put(u64::from(rice.partition_order), 4);
    let len = subframe.samples.len() + subframe.residuals.len();
    let size = len >> rice.partition_order;
    let mut residuals = subframe.residuals.as_slice();
    for (p, &param) in rice.params.iter().enumerate() {
        let count = if p == 0 {
            size - subframe.samples.len()
        } else {
            size
        };
        let (part, rest) = residuals.split_at(count);
        residuals = rest;
        match param {
            Param::Escape(width) => {
                out.put(escape, param_bits);
                out.put(u64::from(width), 5);
                for &r in part {
                    out.put_signed(r, width);
                }
            }
            Param::Rice(k) => {
                out.put(u64::from(k), param_bits);
                for &r in part {
                    let u = zigzag(r);
                    out.zeros(u64::from(u >> k));
                    // The stop bit, then the low k bits.
                    out.put((1 << k) | (u64::from(u) & ((1 << k) - 1)), k + 1);
                }
            }
        }
    }
}

/// Big-endian bit writer appending to a byte vector.
struct BitWriter<'a> {
    bytes: &'a mut Vec<u8>,
    acc: u64,
    count: u32,
}

impl<'a> BitWriter<'a> {
    fn new(bytes: &'a mut Vec<u8>) -> Self {
        Self {
            bytes,
            acc: 0,
            count: 0,
        }
    }

    /// Writes the low `n` (at most 32) bits of `value`, most significant first.
    fn put(&mut self, value: u64, n: u32) {
        if n == 0 {
            return;
        }
        self.acc = (self.acc << n) | (value & ((1u64 << n) - 1));
        self.count += n;
        while self.count >= 8 {
            self.count -= 8;
            self.bytes.push((self.acc >> self.count) as u8);
        }
        self.acc &= (1u64 << self.count) - 1;
    }

    fn put_signed(&mut self, value: i32, n: u32) {
        self.put(i64::from(value) as u64, n);
    }

    fn zeros(&mut self, mut n: u64) {
        while n >= 32 {
            self.put(0, 32);
            n -= 32;
        }
        self.put(0, n as u32);
    }

    /// Pads with zeros to a whole byte.
    fn align(&mut self) {
        self.put(0, (8 - self.count % 8) % 8);
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_numbers_take_the_utf8_coding() {
        let coded = |value: u32| {
            let mut bytes = Vec::new();
            let mut out = BitWriter::new(&mut bytes);
            put_utf8(&mut out, value);
            bytes
        };
        assert_eq!(coded(0x7f), [0x7f]);
        assert_eq!(coded(0x80), [0xc2, 0x80]);
        assert_eq!(coded(0x7ff), [0xdf, 0xbf]);
        assert_eq!(coded(0x800), [0xe0, 0xa0, 0x80]);
        assert_eq!(coded(0x1_0000), [0xf0, 0x90, 0x80, 0x80]);
        assert_eq!(coded(0x7fff_ffff), [0xfd, 0xbf, 0xbf, 0xbf, 0xbf, 0xbf]);
    }

    #[test]
    fn block_sizes_and_rates_use_the_shortest_header_code() {
        assert_eq!(block_size_code(192), (1, None));
        assert_eq!(block_size_code(1152), (3, None));
        assert_eq!(block_size_code(4608), (5, None));
        assert_eq!(block_size_code(4096), (12, None));
        assert_eq!(block_size_code(32768), (15, None));
        assert_eq!(block_size_code(1), (6, Some((0, 8))));
        assert_eq!(block_size_code(256), (8, None));
        assert_eq!(block_size_code(257), (7, Some((256, 16))));
        assert_eq!(block_size_code(65_535), (7, Some((65_534, 16))));
        assert_eq!(sample_rate_code(44_100), (9, None));
        assert_eq!(sample_rate_code(11_000), (12, Some((11, 8))));
        assert_eq!(sample_rate_code(11_025), (13, Some((11_025, 16))));
        assert_eq!(sample_rate_code(352_800), (14, Some((35_280, 16))));
        assert_eq!(sample_rate_code(655_350), (14, Some((65_535, 16))));
        assert_eq!(sample_rate_code(100_001), (0, None));
    }

    #[test]
    fn partitions_pick_the_cheaper_of_rice_and_escape() {
        // Small values: Rice with a small parameter.
        assert_eq!(partition_code(4, 8, 3), (Param::Rice(1), 8 + 4 - 2));
        // Residuals of 0 and -1: one bit each escaped, one or two as Rice.
        assert_eq!(partition_code(64, 32, 1), (Param::Escape(1), 5 + 64));
        // Residuals needing 32 bits can't be escaped (31 at most): Rice with a parameter
        // that keeps the quotients short.
        assert_eq!(
            partition_code(4, u64::from(u32::MAX), u32::MAX),
            (Param::Rice(29), 4 * 30 + 7 - 2)
        );
        assert_eq!(partition_code(0, 0, 0), (Param::Rice(0), 0));
    }

    #[test]
    fn zigzag_maps_signed_residuals_to_rice_values() {
        assert_eq!(
            [0, -1, 1, -2, 2].map(zigzag),
            [0, 1, 2, 3, 4],
            "0, -1, 1, -2, 2"
        );
        assert_eq!(zigzag(i32::MAX), u32::MAX - 1);
        assert_eq!(zigzag(i32::MIN + 1), u32::MAX - 2);
    }
}
