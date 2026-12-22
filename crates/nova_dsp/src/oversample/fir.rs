//! The FIR halfbands: Nova's windowed-sinc design, its polyphase layout and the up- and
//! downsampling stages built from it.

use super::*;

/// Taps of Nova's windowed-sinc halfband (4m + 3). ~90 dB stopband with the
/// Blackman–Harris window.
pub(super) const TAPS: usize = 63;

pub(super) fn halfband() -> Vec<f32> {
    let centre = (TAPS - 1) as f32 / 2.0;
    let mut taps: Vec<f32> = (0..TAPS)
        .map(|n| {
            let x = n as f32 - centre;
            let sinc = if x == 0.0 {
                0.5
            } else {
                (PI * x / 2.0).sin() / (PI * x)
            };
            let t = n as f32 / (TAPS - 1) as f32;
            let window = 0.35875 - 0.48829 * (2.0 * PI * t).cos() + 0.14128 * (4.0 * PI * t).cos()
                - 0.01168 * (6.0 * PI * t).cos();
            sinc * window
        })
        .collect();
    let sum: f32 = taps.iter().sum();
    for tap in &mut taps {
        *tap /= sum;
    }
    taps
}

/// A half-band FIR laid out for the polyphase stages: `4m + 3` taps with the centre on
/// an odd index, so the nonzero taps besides the centre are the even-indexed ones. A
/// `4m + 1` design gets a zero tap at each end (same response, one more sample of delay
/// each side).
fn polyphase_layout(taps: &[f32]) -> Vec<f32> {
    if taps.len() % 4 == 3 {
        taps.to_vec()
    } else {
        let mut padded = Vec::with_capacity(taps.len() + 2);
        padded.push(0.0);
        padded.extend_from_slice(taps);
        padded.push(0.0);
        padded
    }
}

/// The even taps, reversed, so output `m` is `dot(branch, history[m..])`, with zeros
/// in front up to a multiple of 8 (for [`branch_dot`]'s unrolled lengths). Returns the
/// branch and how many zeros were added.
fn branch_of(taps: &[f32]) -> (Vec<f32>, usize) {
    let branch = taps.len().div_ceil(2);
    let padding = branch.next_multiple_of(8) - branch;
    let reversed = (0..padding)
        .map(|_| 0.0)
        .chain((0..branch).map(|i| taps[2 * (branch - 1 - i)]))
        .collect();
    (reversed, padding)
}

/// `branch · window[..N]` for a branch of `N` taps known when compiling (unrolled), or
/// [`dot`] when `N` is 0 (any length). `window` holds at least the branch's length (the
/// histories are sized for it).
#[inline(always)]
fn branch_dot<const N: usize>(branch: Option<&[f32; N]>, dynamic: &[f32], window: &[f32]) -> f32 {
    match branch {
        Some(branch) => crate::simd::dot_prefix(branch, window),
        None => dot(dynamic, window),
    }
}

/// Calls `$run::<N>` with `N` the branch length when it is one of the unrolled ones
/// (up to 128: a 255-tap halfband), `$run::<0>` otherwise.
macro_rules! by_branch_length {
    ($length:expr, $run:ident($($argument:expr),*)) => {
        match $length {
            8 => Self::$run::<8>($($argument),*),
            16 => Self::$run::<16>($($argument),*),
            24 => Self::$run::<24>($($argument),*),
            32 => Self::$run::<32>($($argument),*),
            40 => Self::$run::<40>($($argument),*),
            48 => Self::$run::<48>($($argument),*),
            56 => Self::$run::<56>($($argument),*),
            64 => Self::$run::<64>($($argument),*),
            72 => Self::$run::<72>($($argument),*),
            80 => Self::$run::<80>($($argument),*),
            88 => Self::$run::<88>($($argument),*),
            96 => Self::$run::<96>($($argument),*),
            104 => Self::$run::<104>($($argument),*),
            112 => Self::$run::<112>($($argument),*),
            120 => Self::$run::<120>($($argument),*),
            128 => Self::$run::<128>($($argument),*),
            _ => Self::$run::<0>($($argument),*),
        }
    };
}

/// Polyphase FIR upsampler (zero stuffing with ×2 gain).
#[derive(Debug, Clone)]
pub(super) struct FirUp {
    pub(super) branch: Vec<f32>,
    pub(super) centre: f32,
    /// Where the centre tap reads in `history` for output pair `m` (plus `m`).
    centre_at: usize,
    /// `[branch - 1 previous inputs | block]` at the lower rate.
    pub(super) history: Vec<f32>,
    /// Higher-rate samples of delay.
    pub(super) delay: f64,
}

impl FirUp {
    pub(super) fn new(taps: &[f32], low_block: usize) -> Self {
        let taps = polyphase_layout(taps);
        let (branch, _) = branch_of(&taps);
        let keep = branch.len() - 1;
        let centre = taps.len() / 2;
        Self {
            centre: taps[centre],
            centre_at: keep - centre / 2,
            history: vec![0.0; keep + low_block],
            delay: ((taps.len() - 1) / 2) as f64,
            branch,
        }
    }

    /// `source` at the lower rate → `target` (twice as long): even outputs are the
    /// branch, odd outputs the centre tap.
    pub(super) fn process(&mut self, source: &[f32], target: &mut [f32]) {
        by_branch_length!(self.branch.len(), run(self, source, target));
    }

    /// One function per branch length (not inlined into the dispatch, so each one is
    /// optimized on its own).
    #[inline(never)]
    pub(super) fn run<const N: usize>(&mut self, source: &[f32], target: &mut [f32]) {
        let n = source.len();
        let keep = self.branch.len() - 1;
        self.history[keep..keep + n].copy_from_slice(source);
        let centre = 2.0 * self.centre;
        let fixed = (N > 0).then(|| self.branch.first_chunk::<N>()).flatten();
        for (m, pair) in target[..2 * n].chunks_exact_mut(2).enumerate() {
            pair[0] = 2.0 * branch_dot(fixed, &self.branch, &self.history[m..]);
            pair[1] = centre * self.history[m + self.centre_at];
        }
        self.history.copy_within(n..n + keep, 0);
    }

    /// The steady state for a constant input `value`: every remembered input is `value`.
    pub(super) fn reset(&mut self, value: f32) {
        self.history.fill(value);
    }
}

/// Polyphase FIR downsampler.
#[derive(Debug, Clone)]
pub(super) struct FirDown {
    pub(super) branch: Vec<f32>,
    pub(super) centre: f32,
    /// Even and odd samples of the higher-rate signal, each with its history in front
    /// (`branch - 1` and `odd_keep` samples).
    pub(super) even: Vec<f32>,
    pub(super) odd: Vec<f32>,
    odd_keep: usize,
    pub(super) delay: f64,
}

impl FirDown {
    pub(super) fn new(taps: &[f32], low_block: usize) -> Self {
        let taps = polyphase_layout(taps);
        let (branch, _) = branch_of(&taps);
        let keep = branch.len() - 1;
        let centre = taps.len() / 2;
        let odd_keep = centre / 2 + 1;
        Self {
            centre: taps[centre],
            even: vec![0.0; keep + low_block],
            odd: vec![0.0; odd_keep + low_block],
            odd_keep,
            delay: ((taps.len() - 1) / 2) as f64,
            branch,
        }
    }

    /// `source` at the higher rate → `target` (half as long). Outputs land on the even
    /// samples, so the delay is exactly the filter's with no half-sample offset.
    pub(super) fn process(&mut self, source: &[f32], target: &mut [f32]) {
        by_branch_length!(self.branch.len(), run(self, source, target));
    }

    /// One function per branch length (not inlined into the dispatch, so each one is
    /// optimized on its own).
    #[inline(never)]
    pub(super) fn run<const N: usize>(&mut self, source: &[f32], target: &mut [f32]) {
        let n = target.len();
        let keep = self.branch.len() - 1;
        let even = &mut self.even[keep..keep + n];
        let odd = &mut self.odd[self.odd_keep..self.odd_keep + n];
        for ((pair, even), odd) in source[..2 * n].chunks_exact(2).zip(even).zip(odd) {
            *even = pair[0];
            *odd = pair[1];
        }
        let fixed = (N > 0).then(|| self.branch.first_chunk::<N>()).flatten();
        let centre = self.centre;
        for ((i, out), odd) in target.iter_mut().enumerate().zip(&self.odd[..n]) {
            *out = branch_dot(fixed, &self.branch, &self.even[i..]) + centre * odd;
        }
        self.even.copy_within(n..n + keep, 0);
        self.odd.copy_within(n..n + self.odd_keep, 0);
    }

    /// The steady state for a constant input `value`.
    pub(super) fn reset(&mut self, value: f32) {
        self.even.fill(value);
        self.odd.fill(value);
    }
}
