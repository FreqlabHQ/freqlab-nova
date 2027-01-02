//! Granular synthesis: short windowed grains read from live input or a loaded sample.

/// One grain in play.
#[derive(Debug, Clone, Copy, Default)]
struct Grain {
    /// Where in the buffer it reads now, in samples (fractional).
    position: f64,
    /// Samples read per output sample (its pitch).
    rate: f64,
    /// How far through its life it is, 0 to 1, and how much that moves a sample.
    age: f32,
    step: f32,
    left: f32,
    right: f32,
}

/// Granular synthesis: short grains, each faded in and out with a Hann window, read from a
/// buffer that either records the input as it plays (a granular delay or freeze) or holds a
/// loaded sample (a granular instrument). Each grain picks its own start, pitch and pan within
/// the spreads set. Stereo out. Allocates in `new` and [`load`](Self::load) only.
#[derive(Debug, Clone)]
pub struct Granulator {
    sample_rate: f32,
    buffer: Vec<f32>,
    /// Samples of the buffer in use: all of it when live, the sample's length otherwise.
    length: usize,
    write: usize,
    live: bool,
    frozen: bool,
    grains: Vec<Grain>,
    rng: u32,
    until_next: f32,
    density: f32,
    size: f32,
    position: f32,
    position_spread: f32,
    pitch: f32,
    pitch_spread: f32,
    pan_spread: f32,
    gain: f32,
}

impl Granulator {
    /// A buffer of `max_seconds` (live input, or the longest sample to load) and up to
    /// `max_grains` grains at once. Live at first. An unusable sample rate (0, NaN, before
    /// activation) is taken as 48 kHz.
    pub fn new(sample_rate: f64, max_seconds: f32, max_grains: usize) -> Self {
        let rate = crate::limits::usable_rate_or_default(sample_rate) as f32;
        let seconds = if max_seconds.is_finite() {
            max_seconds.clamp(0.1, 600.0)
        } else {
            4.0
        };
        let length = (seconds * rate) as usize;
        Self {
            sample_rate: rate,
            buffer: vec![0.0; length],
            length,
            write: 0,
            live: true,
            frozen: false,
            grains: Vec::with_capacity(max_grains.clamp(1, 1024)),
            rng: 0x9e37_79b9,
            until_next: 0.0,
            density: 20.0,
            size: 0.08,
            position: 0.25,
            position_spread: 0.05,
            pitch: 1.0,
            pitch_spread: 0.0,
            pan_spread: 0.5,
            gain: 1.0,
        }
    }

    /// Plays grains from `sample` from now on instead of the input (copied; as much as the
    /// buffer holds). Not from the audio thread: load into one made off it, in
    /// `Dsp::prepare_data`, or call it there.
    pub fn load(&mut self, sample: &[f32]) {
        let length = sample.len().min(self.buffer.len());
        self.buffer[..length].copy_from_slice(&sample[..length]);
        self.length = length.max(1);
        self.live = false;
        self.grains.clear();
    }

    /// Plays grains from the input from now on, recording it into the buffer.
    pub fn set_live(&mut self) {
        self.live = true;
        self.length = self.buffer.len();
    }

    /// While live: stops recording, so the grains keep playing what's in the buffer.
    pub fn set_frozen(&mut self, frozen: bool) {
        self.frozen = frozen;
    }

    /// Grains started a second (0 to 1000).
    pub fn set_density(&mut self, per_second: f32) {
        self.density = finite_or(per_second, self.density).clamp(0.0, 1000.0);
    }

    /// Each grain's length, in seconds (5 ms to 2 s).
    pub fn set_size(&mut self, seconds: f32) {
        self.size = finite_or(seconds, self.size).clamp(0.005, 2.0);
    }

    /// Where grains start: live, how far back from now as a share of the buffer (0 is the
    /// newest); from a sample, how far into it (0 its start, 1 its end). `spread` scatters each
    /// grain around it by up to that share.
    pub fn set_position(&mut self, position: f32, spread: f32) {
        self.position = finite_or(position, self.position).clamp(0.0, 1.0);
        self.position_spread = finite_or(spread, self.position_spread).clamp(0.0, 1.0);
    }

    /// The grains' pitch, as a ratio (0.25 to 4), and up to how many semitones each strays
    /// from it at random.
    pub fn set_pitch(&mut self, ratio: f32, spread_semitones: f32) {
        self.pitch = finite_or(ratio, self.pitch).clamp(0.25, 4.0);
        self.pitch_spread = finite_or(spread_semitones, self.pitch_spread).clamp(0.0, 24.0);
    }

    /// How far each grain may sit from the centre of the stereo field, 0 (all centred) to 1.
    pub fn set_pan_spread(&mut self, spread: f32) {
        self.pan_spread = finite_or(spread, self.pan_spread).clamp(0.0, 1.0);
    }

    /// The output level, linear.
    pub fn set_gain(&mut self, gain: f32) {
        self.gain = finite_or(gain, self.gain).max(0.0);
    }

    /// Grains in play now.
    pub fn active(&self) -> usize {
        self.grains.len()
    }

    /// Records `input` (when live and not frozen) and writes the grains into `left` and
    /// `right`, which it overwrites. The three are the same length (the shortest is used).
    pub fn process(&mut self, input: &[f32], left: &mut [f32], right: &mut [f32]) {
        let frames = input.len().min(left.len()).min(right.len());
        for frame in 0..frames {
            if self.live && !self.frozen {
                let sample = input[frame];
                self.buffer[self.write] = if sample.is_finite() { sample } else { 0.0 };
                self.write = (self.write + 1) % self.buffer.len();
            }
            if self.density > 0.0 {
                self.until_next -= 1.0;
                if self.until_next <= 0.0 {
                    self.start_grain();
                    // Jittered, so grains don't line up into a pitch of their own.
                    let mean = self.sample_rate / self.density;
                    self.until_next += mean * (0.5 + self.random());
                }
            }
            let (mut l, mut r) = (0.0, 0.0);
            let length = self.length as f64;
            for grain in &mut self.grains {
                let window = 0.5 - 0.5 * (grain.age * std::f32::consts::TAU).cos();
                let value = read(&self.buffer[..self.length], grain.position) * window;
                l += value * grain.left;
                r += value * grain.right;
                grain.position = (grain.position + grain.rate).rem_euclid(length);
                grain.age += grain.step;
            }
            self.grains.retain(|grain| grain.age < 1.0);
            // Overlapping grains add up: about `density × size` play at once.
            let overlap = (self.density * self.size).max(1.0).sqrt();
            left[frame] = crate::limits::snap(l * self.gain / overlap);
            right[frame] = crate::limits::snap(r * self.gain / overlap);
        }
    }

    /// Stops every grain and clears a live buffer.
    pub fn reset(&mut self) {
        self.grains.clear();
        if self.live {
            self.buffer.fill(0.0);
        }
        self.until_next = 0.0;
    }

    fn start_grain(&mut self) {
        if self.grains.len() == self.grains.capacity() {
            return;
        }
        let length = self.length as f32;
        let scatter = (self.random() * 2.0 - 1.0) * self.position_spread;
        let place = (self.position + scatter).clamp(0.0, 1.0);
        let start = if self.live {
            // Back from the write head, far enough that a grain never catches it up.
            let reach = self.size * self.sample_rate * self.pitch.max(1.0);
            let back = place * (length - reach).max(0.0) + reach;
            (self.write as f32 - back).rem_euclid(length)
        } else {
            place * (length - 1.0)
        };
        let semitones = (self.random() * 2.0 - 1.0) * self.pitch_spread;
        let pan = (self.random() * 2.0 - 1.0) * self.pan_spread;
        let angle = (pan + 1.0) * std::f32::consts::FRAC_PI_4;
        let samples = (self.size * self.sample_rate).max(2.0);
        self.grains.push(Grain {
            position: f64::from(start),
            rate: f64::from(self.pitch * 2.0f32.powf(semitones / 12.0)),
            age: 0.0,
            step: 1.0 / samples,
            left: angle.cos(),
            right: angle.sin(),
        });
    }

    /// A uniform random number in 0..1 (xorshift).
    fn random(&mut self) -> f32 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 17;
        self.rng ^= self.rng << 5;
        (self.rng >> 8) as f32 / (1 << 24) as f32
    }
}

fn finite_or(value: f32, otherwise: f32) -> f32 {
    if value.is_finite() { value } else { otherwise }
}

/// `buffer` at fractional `position`, linearly interpolated, wrapping at its end.
fn read(buffer: &[f32], position: f64) -> f32 {
    let whole = position.floor();
    let fraction = (position - whole) as f32;
    let index = whole as usize % buffer.len();
    let next = (index + 1) % buffer.len();
    buffer[index] + (buffer[next] - buffer[index]) * fraction
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f32, length: usize) -> Vec<f32> {
        (0..length)
            .map(|n| (n as f32 * hz / 48_000.0 * std::f32::consts::TAU).sin())
            .collect()
    }

    fn rms(signal: &[f32]) -> f32 {
        (signal.iter().map(|x| x * x).sum::<f32>() / signal.len() as f32).sqrt()
    }

    #[test]
    fn grains_from_a_sample_play_it_back_at_a_steady_level() {
        let mut granulator = Granulator::new(48_000.0, 2.0, 64);
        granulator.load(&sine(440.0, 48_000));
        granulator.set_density(40.0);
        granulator.set_size(0.05);
        granulator.set_position(0.5, 0.2);
        let silence = vec![0.0; 24_000];
        let (mut left, mut right) = (vec![0.0; 24_000], vec![0.0; 24_000]);
        granulator.process(&silence, &mut left, &mut right);
        let level = rms(&left[4_800..]) + rms(&right[4_800..]);
        assert!(level > 0.2 && level < 2.0, "{level}");
        assert!(granulator.active() > 0 && granulator.active() <= 64);
        assert!(
            left.iter()
                .chain(&right)
                .all(|x| x.is_finite() && x.abs() < 4.0)
        );
    }

    #[test]
    fn live_grains_replay_the_input_and_none_play_at_density_zero() {
        let mut granulator = Granulator::new(48_000.0, 1.0, 32);
        granulator.set_position(0.1, 0.0);
        let input = sine(300.0, 48_000);
        let (mut left, mut right) = (vec![0.0; 48_000], vec![0.0; 48_000]);
        granulator.process(&input, &mut left, &mut right);
        assert!(rms(&left[24_000..]) > 0.05, "the input comes back");
        granulator.set_density(0.0);
        granulator.reset();
        granulator.process(&input, &mut left, &mut right);
        assert!(left.iter().all(|x| *x == 0.0));
    }

    #[test]
    fn a_full_grain_pool_takes_no_more() {
        let mut granulator = Granulator::new(48_000.0, 1.0, 4);
        granulator.set_density(1000.0);
        granulator.set_size(1.0);
        let input = vec![0.1; 4_800];
        let (mut left, mut right) = (vec![0.0; 4_800], vec![0.0; 4_800]);
        granulator.process(&input, &mut left, &mut right);
        assert_eq!(granulator.active(), 4);
    }
}
