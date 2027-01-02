//! A feedback delay network reverb: eight damped delay lines mixed through a Hadamard matrix.

use crate::smooth::LinearRamp;

/// The delay lines' lengths at size 1, in milliseconds: spread out and mutually far from
/// small ratios, so their echoes don't line up.
const LINES_MS: [f32; 8] = [29.7, 37.1, 41.1, 43.7, 53.3, 59.9, 67.7, 73.1];
/// The input diffusers' lengths, in milliseconds.
const DIFFUSERS_MS: [f32; 4] = [4.7, 3.6, 12.7, 9.3];
const DIFFUSION: f32 = 0.6;
/// The largest size, which the delay lines are allocated for.
const MAX_SIZE: f32 = 2.0;
/// The longest pre-delay, in seconds.
const MAX_PREDELAY: f32 = 0.5;
/// Each line's delay sways by up to this many milliseconds, at slightly different rates.
const MODULATION_MS: f32 = 0.6;

/// A ring buffer read at fractional delays.
#[derive(Debug, Clone)]
struct Line {
    buffer: Vec<f32>,
    write: usize,
}

impl Line {
    fn new(length: usize) -> Self {
        Self {
            buffer: vec![0.0; length.max(4)],
            write: 0,
        }
    }

    fn push(&mut self, sample: f32) {
        self.buffer[self.write] = sample;
        self.write = (self.write + 1) % self.buffer.len();
    }

    /// The sample `delay` samples before the next write, linearly interpolated.
    fn read(&self, delay: f32) -> f32 {
        let length = self.buffer.len();
        let delay = delay.clamp(1.0, (length - 2) as f32);
        let whole = delay.floor();
        let fraction = delay - whole;
        let index = |back: usize| (self.write + length * 2 - back) % length;
        let near = self.buffer[index(whole as usize)];
        let far = self.buffer[index(whole as usize + 1)];
        near + (far - near) * fraction
    }

    fn clear(&mut self) {
        self.buffer.fill(0.0);
    }
}

/// A feedback delay network reverb (Jot's design): eight delay lines whose outputs are mixed
/// through a Hadamard matrix back into their inputs, each through a damping low-pass and a
/// gain set from the decay time, so the tail falls by 60 dB in [`set_decay`](Self::set_decay)
/// seconds at any size. The lines' delays sway slightly, so the tail stays smooth rather than
/// ringing; the input is diffused first, so the onset is dense. Denser and more even than
/// [`Reverb`](super::Reverb), for halls, plates and long ambient tails. Stereo; allocates in
/// `new` only.
#[derive(Debug, Clone)]
pub struct FdnReverb {
    sample_rate: f32,
    lines: [Line; 8],
    /// Each line's delay at the current size, in samples, and the feedback gain it takes.
    delays: [f32; 8],
    gains: [f32; 8],
    /// Each line's damping low-pass state.
    damped: [f32; 8],
    diffusers: [Line; 4],
    diffuser_delays: [f32; 4],
    predelay: Line,
    predelay_samples: f32,
    phases: [f32; 8],
    rates: [f32; 8],
    size: f32,
    decay: f32,
    damping: f32,
    frozen: bool,
    wet: LinearRamp,
    dry: LinearRamp,
    ramp: usize,
}

impl FdnReverb {
    /// Defaults: decay 2 s, size 1, damping 0.4, no pre-delay, wet 0.35, dry 1, not frozen.
    /// An unusable sample rate (0, NaN, before activation) is taken as 48 kHz.
    pub fn new(sample_rate: f64) -> Self {
        let rate = crate::limits::usable_rate_or_default(sample_rate) as f32;
        let samples = |ms: f32| ms * 0.001 * rate;
        let modulation = samples(MODULATION_MS);
        let mut reverb = Self {
            sample_rate: rate,
            lines: LINES_MS.map(|ms| Line::new((samples(ms) * MAX_SIZE + modulation) as usize + 4)),
            delays: [0.0; 8],
            gains: [0.0; 8],
            damped: [0.0; 8],
            diffusers: DIFFUSERS_MS.map(|ms| Line::new(samples(ms) as usize + 4)),
            diffuser_delays: DIFFUSERS_MS.map(samples),
            predelay: Line::new((MAX_PREDELAY * rate) as usize + 4),
            predelay_samples: 1.0,
            phases: std::array::from_fn(|line| line as f32 / 8.0),
            rates: std::array::from_fn(|line| (0.07 + 0.013 * line as f32) / rate),
            size: 1.0,
            decay: 2.0,
            damping: 0.4,
            frozen: false,
            wet: LinearRamp::new(0.35),
            dry: LinearRamp::new(1.0),
            ramp: (0.01 * rate) as usize,
        };
        reverb.update();
        reverb
    }

    /// How long the tail takes to fall by 60 dB, in seconds (0.1 to 30).
    pub fn set_decay(&mut self, seconds: f32) {
        if seconds.is_finite() {
            self.decay = seconds.clamp(0.1, 30.0);
            self.update();
        }
    }

    /// The room's size, 0.25 (a small room) to 2 (a large hall): the delay lines' lengths,
    /// and so the echoes' spacing. The decay time holds.
    pub fn set_size(&mut self, size: f32) {
        if size.is_finite() {
            self.size = size.clamp(0.25, MAX_SIZE);
            self.update();
        }
    }

    /// How much faster high frequencies die away, 0 (as fast as the rest) to 1 (much
    /// faster: a dark, soft room).
    pub fn set_damping(&mut self, damping: f32) {
        if damping.is_finite() {
            self.damping = damping.clamp(0.0, 1.0);
        }
    }

    /// The gap before the reverb starts, in seconds (0 to 0.5).
    pub fn set_predelay(&mut self, seconds: f32) {
        if seconds.is_finite() {
            self.predelay_samples = (seconds.clamp(0.0, MAX_PREDELAY) * self.sample_rate).max(1.0);
        }
    }

    /// The reverb's level, linear. Smoothed.
    pub fn set_wet(&mut self, wet: f32) {
        if wet.is_finite() {
            self.wet.retarget(wet.max(0.0), self.ramp);
        }
    }

    /// The input's level in the output, linear. Smoothed.
    pub fn set_dry(&mut self, dry: f32) {
        if dry.is_finite() {
            self.dry.retarget(dry.max(0.0), self.ramp);
        }
    }

    /// Freeze: the tail sustains without decaying, and new input is ignored.
    pub fn set_freeze(&mut self, frozen: bool) {
        self.frozen = frozen;
        self.update();
    }

    /// Processes a stereo pair in place (the shorter length is used). For mono, pass the same
    /// samples' copy as both and use either.
    pub fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        let frames = left.len().min(right.len());
        let damping = 0.85 * self.damping;
        let modulation = MODULATION_MS * 0.001 * self.sample_rate;
        for frame in 0..frames {
            let (l, r) = (finite(left[frame]), finite(right[frame]));
            // Mono into the network, delayed and diffused.
            let input = if self.frozen { 0.0 } else { 0.5 * (l + r) };
            self.predelay.push(input);
            let mut diffused = self.predelay.read(self.predelay_samples);
            for (diffuser, delay) in self.diffusers.iter_mut().zip(self.diffuser_delays) {
                let delayed = diffuser.read(delay);
                let fed = diffused + DIFFUSION * delayed;
                diffuser.push(fed);
                diffused = delayed - DIFFUSION * fed;
            }
            // Each line's output, damped and scaled for the decay.
            let mut outputs = [0.0f32; 8];
            for line in 0..8 {
                self.phases[line] = (self.phases[line] + self.rates[line]).fract();
                let sway = (self.phases[line] * std::f32::consts::TAU).sin() * modulation;
                let out = self.lines[line].read(self.delays[line] + sway);
                self.damped[line] = out + damping * (self.damped[line] - out);
                outputs[line] = self.damped[line] * self.gains[line];
            }
            // Two decorrelated taps for left and right.
            let mut wet_l = 0.0;
            let mut wet_r = 0.0;
            for (line, out) in outputs.iter().enumerate() {
                wet_l += if line % 2 == 0 { *out } else { -*out };
                wet_r += if line < 4 { *out } else { -*out };
            }
            hadamard(&mut outputs);
            for (line, feedback) in outputs.iter().enumerate() {
                // Signs vary the input's pattern into each line.
                let fed = if line % 3 == 0 { -diffused } else { diffused };
                self.lines[line].push(crate::limits::snap(feedback + fed));
            }
            let (wet, dry) = (self.wet.next(), self.dry.next());
            let scale = 0.35 * wet;
            left[frame] = crate::limits::snap(l * dry + wet_l * scale);
            right[frame] = crate::limits::snap(r * dry + wet_r * scale);
        }
    }

    /// Clears the tail.
    pub fn reset(&mut self) {
        for line in self.lines.iter_mut().chain(&mut self.diffusers) {
            line.clear();
        }
        self.predelay.clear();
        self.damped = [0.0; 8];
        self.wet.snap();
        self.dry.snap();
    }

    fn update(&mut self) {
        for line in 0..8 {
            let delay = LINES_MS[line] * 0.001 * self.sample_rate * self.size;
            self.delays[line] = delay;
            // 60 dB down after `decay` seconds: each trip round the line loses its share.
            self.gains[line] = if self.frozen {
                1.0
            } else {
                10f32.powf(-3.0 * delay / (self.sample_rate * self.decay))
            };
        }
    }
}

fn finite(sample: f32) -> f32 {
    if sample.is_finite() { sample } else { 0.0 }
}

/// The 8-point Hadamard transform in place, scaled to keep energy: a lossless mix of every
/// line into every other.
fn hadamard(values: &mut [f32; 8]) {
    let mut span = 1;
    while span < 8 {
        for start in (0..8).step_by(span * 2) {
            for i in start..start + span {
                let (a, b) = (values[i], values[i + span]);
                values[i] = a + b;
                values[i + span] = a - b;
            }
        }
        span *= 2;
    }
    let scale = 1.0 / 8f32.sqrt();
    for value in values.iter_mut() {
        *value *= scale;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The energy of `signal` in windows of `window` samples, in dB.
    fn envelope(signal: &[f32], window: usize) -> Vec<f32> {
        signal
            .chunks(window)
            .map(|chunk| 10.0 * (chunk.iter().map(|x| x * x).sum::<f32>() + 1e-30).log10())
            .collect()
    }

    fn impulse(reverb: &mut FdnReverb, seconds: f32) -> (Vec<f32>, Vec<f32>) {
        let length = (seconds * 48_000.0) as usize;
        let (mut left, mut right) = (vec![0.0; length], vec![0.0; length]);
        left[0] = 1.0;
        right[0] = 1.0;
        reverb.process(&mut left, &mut right);
        (left, right)
    }

    #[test]
    fn the_tail_falls_by_60_db_in_about_the_decay_time() {
        for decay in [0.5f32, 1.5] {
            let mut reverb = FdnReverb::new(48_000.0);
            reverb.set_decay(decay);
            reverb.set_damping(0.0);
            reverb.set_dry(0.0);
            reverb.set_wet(1.0);
            reverb.reset();
            let (left, _) = impulse(&mut reverb, decay * 2.0);
            let levels = envelope(&left, 2400);
            // From the tail's level 0.15 s in to its level `decay` seconds later.
            let start = levels[3];
            let after = levels[3 + (decay * 20.0) as usize];
            let fall = start - after;
            assert!(
                (45.0..=75.0).contains(&fall),
                "decay {decay} s fell {fall} dB"
            );
        }
    }

    #[test]
    fn it_stays_bounded_frozen_and_its_sides_differ() {
        let mut reverb = FdnReverb::new(48_000.0);
        reverb.set_decay(30.0);
        reverb.set_size(2.0);
        let (left, right) = impulse(&mut reverb, 3.0);
        assert!(
            left.iter()
                .chain(&right)
                .all(|x| x.is_finite() && x.abs() < 2.0)
        );
        let correlation: f32 = left.iter().zip(&right).map(|(l, r)| l * r).sum::<f32>()
            / (left.iter().map(|x| x * x).sum::<f32>() * right.iter().map(|x| x * x).sum::<f32>())
                .sqrt();
        assert!(correlation.abs() < 0.9, "{correlation}");
        // Frozen, the tail holds and the input is ignored.
        reverb.set_freeze(true);
        let (mut l, mut r) = (vec![0.0; 48_000], vec![0.0; 48_000]);
        reverb.process(&mut l, &mut r);
        let early = envelope(&l[..9600], 9600)[0];
        let late = envelope(&l[38_400..], 9600)[0];
        assert!((early - late).abs() < 6.0, "{early} dB then {late} dB");
    }

    #[test]
    fn dry_only_passes_the_input_and_nan_comes_out_silent() {
        let mut reverb = FdnReverb::new(48_000.0);
        reverb.set_wet(0.0);
        reverb.reset();
        let (mut left, mut right) = (vec![0.5, f32::NAN], vec![-0.5, 0.0]);
        reverb.process(&mut left, &mut right);
        assert_eq!(left, [0.5, 0.0]);
        assert_eq!(right, [-0.5, 0.0]);
    }
}
