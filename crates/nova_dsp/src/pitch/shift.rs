//! Real-time pitch shifting with two crossfading read heads on a delay line.

use crate::smooth::LinearRamp;

/// Shifts pitch in real time without changing timing, for harmonizers, octavers and shimmer
/// reverbs: two read heads sweep a short delay line half a sweep apart, each faded in and
/// out with a raised cosine, so one is always clear of the wrap the other passes through.
/// Mono; use one per channel. Latency: about half the window. Allocates in `new` only.
///
/// Cheap and low-latency, it warbles: each head's phase jumps where it wraps, which spreads a
/// steady tone into lines a sweep rate apart (25 Hz for an octave up with a 40 ms window).
/// That suits a shimmer's tail and rough harmonies; for exact pitch on tonal material use
/// [`SpectralPitchShifter`](super::SpectralPitchShifter). A longer window flutters less but
/// echoes more; 40 to 80 ms suits most material.
#[derive(Debug, Clone)]
pub struct PitchShifter {
    buffer: Vec<f32>,
    write: usize,
    /// The window, in samples.
    window: f32,
    /// Where the first head is in its sweep, 0 to 1.
    phase: f32,
    ratio: LinearRamp,
    ramp: usize,
}

impl PitchShifter {
    /// A window of `window_ms` (5 to 500 ms), at a ratio of 1. An unusable sample rate
    /// (0, NaN, before activation) is taken as 48 kHz.
    pub fn new(sample_rate: f64, window_ms: f32) -> Self {
        let rate = crate::limits::usable_rate_or_default(sample_rate);
        let window_ms = if window_ms.is_finite() {
            window_ms.clamp(5.0, 500.0)
        } else {
            50.0
        };
        let window = (f64::from(window_ms) * 0.001 * rate).max(8.0) as f32;
        Self {
            buffer: vec![0.0; window as usize * 4 + 4],
            write: 0,
            window,
            phase: 0.0,
            ratio: LinearRamp::new(1.0),
            ramp: (0.01 * rate) as usize,
        }
    }

    /// The pitch ratio: 2 an octave up, 0.5 an octave down (clamped to 0.25 ..= 4). Smoothed
    /// over about 10 ms.
    pub fn set_ratio(&mut self, ratio: f32) {
        if ratio.is_finite() {
            self.ratio.retarget(ratio.clamp(0.25, 4.0), self.ramp);
        }
    }

    /// The shift in semitones (12 an octave up).
    pub fn set_semitones(&mut self, semitones: f32) {
        self.set_ratio(2.0f32.powf(semitones / 12.0));
    }

    /// The samples the output lags the input by, on average.
    pub fn latency(&self) -> usize {
        (self.window / 2.0) as usize
    }

    /// One sample in, one out.
    pub fn process_sample(&mut self, input: f32) -> f32 {
        let length = self.buffer.len();
        self.buffer[self.write] = if input.is_finite() { input } else { 0.0 };
        let ratio = self.ratio.next();
        // A head moving at `ratio` through a delay that grows by one a sample: the delay
        // changes by 1 - ratio each sample, a sweep's worth every window / |1 - ratio|.
        self.phase = (self.phase + (1.0 - ratio) / self.window).rem_euclid(1.0);
        let mut out = 0.0;
        for offset in [0.0, 0.5] {
            let phase = (self.phase + offset).fract();
            let delay = 1.0 + phase * self.window;
            let gain = 0.5 - 0.5 * (phase * std::f32::consts::TAU).cos();
            out += gain * self.read(delay, length);
        }
        self.write = (self.write + 1) % length;
        crate::limits::snap(out)
    }

    /// Shifts `samples` in place.
    pub fn process(&mut self, samples: &mut [f32]) {
        for sample in samples {
            *sample = self.process_sample(*sample);
        }
    }

    /// Clears the delay line.
    pub fn reset(&mut self) {
        self.buffer.fill(0.0);
        self.phase = 0.0;
        self.ratio.snap();
    }

    /// The sample `delay` samples before the one just written, linearly interpolated.
    fn read(&self, delay: f32, length: usize) -> f32 {
        let whole = delay.floor();
        let fraction = delay - whole;
        let index = |back: usize| (self.write + length * 2 - back) % length;
        let near = self.buffer[index(whole as usize)];
        let far = self.buffer[index(whole as usize + 1)];
        near + (far - near) * fraction
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{sine, strongest};
    use super::*;

    #[test]
    fn a_tone_comes_out_within_a_sweep_rate_of_the_shifted_pitch() {
        for (semitones, expected) in [(12.0, 440.0), (-12.0, 110.0), (7.0, 329.63)] {
            let mut shifter = PitchShifter::new(48_000.0, 40.0);
            shifter.set_semitones(semitones);
            let mut signal = sine(220.0, 48_000.0, 48_000);
            shifter.process(&mut signal);
            // Each head's phase jumps where it wraps, which spreads a pure tone into lines a
            // sweep rate apart around the shifted pitch: the strongest is within one of it.
            let sweep = (1.0 - 2.0f32.powf(semitones / 12.0)).abs() * 48_000.0 / (0.04 * 48_000.0);
            let hz = strongest(&signal[24_000..], 48_000.0, expected * 0.7, expected * 1.4);
            assert!(
                (hz - expected).abs() <= sweep + 2.0,
                "{semitones} st: heard {hz} Hz, lines {sweep} Hz apart"
            );
        }
    }

    #[test]
    fn at_a_ratio_of_one_the_tone_passes_at_its_level() {
        let mut shifter = PitchShifter::new(48_000.0, 50.0);
        let mut signal = sine(300.0, 48_000.0, 24_000);
        shifter.process(&mut signal);
        let peak = signal[12_000..]
            .iter()
            .fold(0.0f32, |peak, x| peak.max(x.abs()));
        assert!((0.9..=1.1).contains(&peak), "{peak}");
        shifter.reset();
        assert_eq!(shifter.process_sample(0.0), 0.0);
    }
}
