//! A delay line: write one sample, read any delay up to the capacity, with linear, cubic
//! (Hermite) or Lagrange interpolation for modulated delays (chorus, flanger, vibrato),
//! or through a [`ThiranReader`] (allpass: no high-frequency loss, for tuned feedback
//! loops such as Karplus-Strong and waveguides).

/// Allocates its buffer in [`DelayLine::new`]; reads and writes never allocate.
#[derive(Debug, Clone)]
pub struct DelayLine {
    buffer: Vec<f32>,
    mask: usize,
    write: usize,
}

impl DelayLine {
    /// Holds at least `max_delay` samples (rounded up to a power of two).
    pub fn new(max_delay: usize) -> Self {
        let size = (max_delay + 4).next_power_of_two();
        Self {
            buffer: vec![0.0; size],
            mask: size - 1,
            write: 0,
        }
    }

    /// Longest delay a read can ask for.
    pub fn capacity(&self) -> usize {
        self.buffer.len() - 4
    }

    /// Writes the next sample; it is then at delay 0.
    #[inline]
    pub fn push(&mut self, x: f32) {
        self.buffer[self.write] = x;
        self.write = (self.write + 1) & self.mask;
    }

    /// The sample written `delay` pushes ago (0 is the latest).
    #[inline]
    pub fn read(&self, delay: usize) -> f32 {
        let delay = delay.min(self.capacity());
        self.buffer[(self.write + self.mask - delay) & self.mask]
    }

    /// Fractional delay, linear interpolation.
    #[inline]
    pub fn read_linear(&self, delay: f32) -> f32 {
        let delay = crate::limits::clamp(delay, 0.0, self.capacity() as f32 - 1.0);
        let whole = delay as usize;
        let fraction = delay - whole as f32;
        let a = self.read(whole);
        let b = self.read(whole + 1);
        a + (b - a) * fraction
    }

    /// Fractional delay, 4-point Hermite interpolation: smoother for pitch-modulated reads.
    #[inline]
    pub fn read_hermite(&self, delay: f32) -> f32 {
        let delay = crate::limits::clamp(delay, 1.0, self.capacity() as f32 - 2.0).max(1.0);
        // At least 1, so `whole - 1` can't underflow (a line too short for cubic reads).
        let whole = (delay as usize).max(1);
        let t = delay - whole as f32;
        crate::interpolate::catmull_rom(
            self.read(whole - 1),
            self.read(whole),
            self.read(whole + 1),
            self.read(whole + 2),
            t,
        )
    }

    /// Fractional delay, 3rd-order Lagrange interpolation: flatter in the passband than
    /// Hermite for fixed fractional delays (physical models, tuning), at the same four
    /// reads.
    #[inline]
    pub fn read_lagrange(&self, delay: f32) -> f32 {
        let delay = crate::limits::clamp(delay, 1.0, self.capacity() as f32 - 2.0).max(1.0);
        let whole = (delay as usize).max(1);
        let t = delay - whole as f32;
        let (xm1, x0, x1, x2) = (
            self.read(whole - 1),
            self.read(whole),
            self.read(whole + 1),
            self.read(whole + 2),
        );
        // Lagrange basis through positions -1, 0, 1, 2 at offset t.
        let (a, b, c, d) = (t + 1.0, t, t - 1.0, t - 2.0);
        -xm1 * b * c * d / 6.0 + x0 * a * c * d / 2.0 - x1 * a * b * d / 2.0 + x2 * a * b * c / 6.0
    }

    /// Fills the line with silence.
    pub fn reset(&mut self) {
        self.buffer.fill(0.0);
    }

    /// Fills the line with `value`, as if it had been written that long: a delay read
    /// right after starts at `value` instead of silence.
    pub fn reset_to(&mut self, value: f32) {
        self.buffer.fill(value);
    }
}

/// A first-order Thiran allpass read of a [`DelayLine`].
///
/// Unlike the polynomial reads it passes every frequency at full level, so a string or
/// waveguide loop doesn't lose its top end to the interpolation; the delay is exact at
/// low frequencies and drifts towards Nyquist. It has state: one reader per read tap,
/// read exactly once per sample (after the push), and keep the delay steady or slowly
/// moving (fast modulation clicks; use `read_hermite` for chorus and vibrato). Call
/// [`snap_to_zero`](Self::snap_to_zero) once per block.
#[derive(Debug, Clone, Copy, Default)]
pub struct ThiranReader {
    last: f32,
}

impl ThiranReader {
    /// A reader with its allpass at rest.
    pub fn new() -> Self {
        Self::default()
    }

    /// The fractional `delay` (in samples, at least 1 behind the latest push) through the
    /// allpass. `[audio-thread]`
    #[inline]
    pub fn read(&mut self, line: &DelayLine, delay: f32) -> f32 {
        let delay = crate::limits::clamp(delay, 0.0, line.capacity() as f32 - 1.0);
        let mut whole = delay as usize;
        let mut fraction = delay - whole as f32;
        if fraction == 0.0 {
            // A whole delay needs no filter; the state follows so a later fraction starts
            // from the signal, not from silence.
            self.last = line.read(whole);
            return self.last;
        }
        // Keep the allpass coefficient's delay in 0.618..1.618, where its phase delay is
        // flattest.
        if fraction < 0.618 && whole >= 1 {
            fraction += 1.0;
            whole -= 1;
        }
        let alpha = (1.0 - fraction) / (1.0 + fraction);
        let output = line.read(whole + 1) + alpha * (line.read(whole) - self.last);
        self.last = output;
        output
    }

    /// Sets tiny (or NaN) allpass state to zero. Call it once per block: the allpass
    /// would otherwise keep a NaN it has read for good, and end a decaying tail on
    /// subnormals.
    pub fn snap_to_zero(&mut self) {
        self.last = crate::limits::snap(self.last);
    }

    /// Clears the allpass state (after the line itself is reset).
    pub fn reset(&mut self) {
        self.last = 0.0;
    }

    /// The allpass's steady state for a constant `value` (pair it with
    /// [`DelayLine::reset_to`]).
    pub fn reset_to(&mut self, value: f32) {
        self.last = value;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thiran_reads_delay_low_frequencies_and_keep_the_top_end() {
        let sample_rate = 48_000.0_f64;
        // A level ratio after settling, and the delay error of a low sine.
        let run = |frequency: f32, delay: f32, thiran: bool| {
            let mut line = DelayLine::new(64);
            let mut reader = ThiranReader::new();
            let w = std::f32::consts::TAU * frequency / sample_rate as f32;
            let (mut power, mut input_power, mut error) = (0.0_f32, 0.0_f32, 0.0_f32);
            for n in 0..4800 {
                line.push((w * n as f32).sin());
                let y = if thiran {
                    reader.read(&line, delay)
                } else {
                    line.read_linear(delay)
                };
                if n > 2400 {
                    let x = (w * n as f32).sin();
                    power += y * y;
                    input_power += x * x;
                    error = error.max((y - (w * (n as f32 - delay)).sin()).abs());
                }
            }
            ((power / input_power).sqrt(), error)
        };
        // 200 Hz, 10.3 samples: the right delay.
        let (_, error) = run(200.0, 10.3, true);
        assert!(error < 1e-3, "delay error {error}");
        // 18 kHz at half a sample: linear interpolation loses most of it, Thiran none.
        let (thiran, _) = run(18_000.0, 10.5, true);
        let (linear, _) = run(18_000.0, 10.5, false);
        assert!((thiran - 1.0).abs() < 0.01, "allpass level {thiran}");
        assert!(linear < 0.5, "linear level {linear}");
        // Whole delays are plain reads.
        let mut line = DelayLine::new(8);
        let mut reader = ThiranReader::new();
        for x in [1.0, 2.0, 3.0] {
            line.push(x);
        }
        assert_eq!(reader.read(&line, 2.0), 1.0);
    }

    #[test]
    fn lagrange_reads_are_exact_for_cubics() {
        // Third-order Lagrange interpolation reproduces any cubic exactly.
        let cubic = |n: f32| 0.001 * n * n * n - 0.02 * n * n + 0.3 * n - 1.0;
        let mut line = DelayLine::new(64);
        for n in 0..40 {
            line.push(cubic(n as f32));
        }
        // The newest sample (n = 39) is at delay 0; delay d reads n = 39 - d.
        for delay in [1.25_f32, 7.5, 12.875] {
            let expected = cubic(39.0 - delay);
            assert!(
                (line.read_lagrange(delay) - expected).abs() < 1e-3,
                "{delay}"
            );
        }
    }

    #[test]
    fn integer_and_fractional_reads() {
        let mut line = DelayLine::new(100);
        for n in 0..50 {
            line.push(n as f32);
        }
        assert_eq!(line.read(0), 49.0);
        assert_eq!(line.read(10), 39.0);
        assert!((line.read_linear(10.5) - 38.5).abs() < 1e-5);
        assert!(
            (line.read_hermite(10.5) - 38.5).abs() < 1e-4,
            "a ramp is exact"
        );
        assert!(line.capacity() >= 100);
    }
}
