//! Pitch detection: the fundamental frequency of a monophonic signal by the YIN method.

/// A detected pitch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pitch {
    /// The fundamental frequency, in hertz.
    pub hz: f32,
    /// How periodic the signal is, 0 to 1: near 1 for a clean tone, lower for a breathy or
    /// noisy one.
    pub clarity: f32,
}

/// The fundamental frequency of a monophonic signal (a voice, a bass, a single string), by
/// the YIN method (de Cheveigné and Kawahara, 2002), for tuners, pitch correction and
/// pitch-following effects. Feed it samples as they come; it re-estimates every
/// [`hop`](Self::hop) samples from the last [`window`](Self::window). Allocates in `new`
/// only.
///
/// Each estimate costs about `window² / 2` multiply-adds: a 60 Hz floor at 48 kHz is about
/// 800 operations a sample with the default hop. Raise the floor, or the hop, to spend less.
#[derive(Debug, Clone)]
pub struct PitchDetector {
    sample_rate: f32,
    /// The last `window` samples, oldest first from `write`.
    history: Vec<f32>,
    write: usize,
    filled: usize,
    /// The history unrolled, oldest first, for one estimate.
    frame: Vec<f32>,
    /// The cumulative mean normalised difference, by lag.
    difference: Vec<f32>,
    min_lag: usize,
    max_lag: usize,
    hop: usize,
    since: usize,
    threshold: f32,
    pitch: Option<Pitch>,
}

impl PitchDetector {
    /// Detects pitches from `min_hz` to `max_hz` (clamped to 20 Hz .. a quarter of the
    /// sample rate). An unusable sample rate (0, NaN, before activation) is taken as 48 kHz.
    pub fn new(sample_rate: f64, min_hz: f32, max_hz: f32) -> Self {
        let rate = crate::limits::usable_rate_or_default(sample_rate) as f32;
        let ceiling = rate / 4.0;
        let low = if min_hz.is_finite() {
            min_hz.clamp(20.0, ceiling)
        } else {
            60.0
        };
        let high = if max_hz.is_finite() {
            max_hz.clamp(low, ceiling)
        } else {
            ceiling
        };
        let max_lag = (rate / low).ceil() as usize;
        let min_lag = ((rate / high).floor() as usize).max(2);
        let window = max_lag * 2;
        Self {
            sample_rate: rate,
            history: vec![0.0; window],
            write: 0,
            filled: 0,
            frame: vec![0.0; window],
            difference: vec![0.0; max_lag + 2],
            min_lag,
            max_lag,
            hop: (max_lag / 2).max(1),
            since: 0,
            threshold: 0.15,
            pitch: None,
        }
    }

    /// The samples each estimate looks at: twice the period of the lowest pitch.
    pub fn window(&self) -> usize {
        self.history.len()
    }

    /// The samples between estimates (half the lowest pitch's period at first).
    pub fn hop(&self) -> usize {
        self.hop
    }

    /// Estimates every `hop` samples (at least 1).
    pub fn set_hop(&mut self, hop: usize) {
        self.hop = hop.max(1);
    }

    /// How aperiodic a signal may be and still have a pitch, 0.05 (strict) to 0.5 (lax); 0.15
    /// at first.
    pub fn set_threshold(&mut self, threshold: f32) {
        if threshold.is_finite() {
            self.threshold = threshold.clamp(0.05, 0.5);
        }
    }

    /// Takes `samples` and returns the latest estimate: `None` while the window fills, and
    /// for silence, noise or a pitch outside the range.
    pub fn process(&mut self, samples: &[f32]) -> Option<Pitch> {
        for &sample in samples {
            self.history[self.write] = if sample.is_finite() { sample } else { 0.0 };
            self.write = (self.write + 1) % self.history.len();
            self.filled = (self.filled + 1).min(self.history.len());
            self.since += 1;
            if self.since >= self.hop && self.filled == self.history.len() {
                self.since = 0;
                self.pitch = self.estimate();
            }
        }
        self.pitch
    }

    /// The latest estimate (as [`process`](Self::process) returned it).
    pub fn pitch(&self) -> Option<Pitch> {
        self.pitch
    }

    /// Forgets the signal heard so far.
    pub fn reset(&mut self) {
        self.history.fill(0.0);
        self.write = 0;
        self.filled = 0;
        self.since = 0;
        self.pitch = None;
    }

    fn estimate(&mut self) -> Option<Pitch> {
        let window = self.history.len();
        let (older, newer) = self.history.split_at(self.write);
        self.frame[..newer.len()].copy_from_slice(newer);
        self.frame[newer.len()..].copy_from_slice(older);
        let frame = &self.frame;
        let span = self.max_lag;
        let energy: f32 = frame[..span].iter().map(|x| x * x).sum();
        if energy < 1e-8 * span as f32 {
            return None;
        }
        // The difference function, then normalised by its running mean.
        self.difference[0] = 1.0;
        let mut running = 0.0f32;
        for lag in 1..=self.max_lag.min(window - span) {
            let mut sum = 0.0f32;
            for (a, b) in frame[..span].iter().zip(&frame[lag..lag + span]) {
                let d = a - b;
                sum += d * d;
            }
            running += sum;
            self.difference[lag] = if running > 0.0 {
                sum * lag as f32 / running
            } else {
                1.0
            };
        }
        let last = self.max_lag.min(window - span);
        // The first dip under the threshold, followed to its bottom.
        let mut lag = self.min_lag;
        let mut found = None;
        while lag <= last {
            if self.difference[lag] < self.threshold {
                while lag < last && self.difference[lag + 1] < self.difference[lag] {
                    lag += 1;
                }
                found = Some(lag);
                break;
            }
            lag += 1;
        }
        let lag = found?;
        let refined = if lag > 1 && lag < last {
            let (a, b, c) = (
                self.difference[lag - 1],
                self.difference[lag],
                self.difference[lag + 1],
            );
            let curve = a - 2.0 * b + c;
            if curve.abs() > f32::EPSILON {
                lag as f32 + 0.5 * (a - c) / curve
            } else {
                lag as f32
            }
        } else {
            lag as f32
        };
        Some(Pitch {
            hz: self.sample_rate / refined,
            clarity: (1.0 - self.difference[lag]).clamp(0.0, 1.0),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, rate: f32, seconds: f32, shape: impl Fn(f32) -> f32) -> Vec<f32> {
        (0..(rate * seconds) as usize)
            .map(|n| shape((n as f32 * hz / rate).fract()))
            .collect()
    }

    #[test]
    fn a_sine_and_a_sawtooth_are_found_within_a_few_cents() {
        for (hz, shape) in [
            (
                220.0,
                (|phase: f32| (phase * std::f32::consts::TAU).sin()) as fn(f32) -> f32,
            ),
            (110.0, |phase: f32| 2.0 * phase - 1.0),
            (659.3, |phase: f32| (phase * std::f32::consts::TAU).sin()),
        ] {
            let mut detector = PitchDetector::new(48_000.0, 60.0, 1500.0);
            let pitch = detector
                .process(&tone(hz, 48_000.0, 0.2, shape))
                .expect("a pitch");
            let cents = 1200.0 * (pitch.hz / hz).log2();
            assert!(cents.abs() < 5.0, "{hz} Hz heard as {} Hz", pitch.hz);
            assert!(pitch.clarity > 0.8, "{pitch:?}");
        }
    }

    #[test]
    fn silence_and_noise_have_no_pitch() {
        let mut detector = PitchDetector::new(48_000.0, 60.0, 1500.0);
        assert_eq!(detector.process(&vec![0.0; 9600]), None);
        let mut seed = 12345u32;
        let noise: Vec<f32> = (0..9600)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1 << 24) as f32 * 2.0 - 1.0
            })
            .collect();
        assert_eq!(detector.process(&noise), None);
    }

    #[test]
    fn nothing_is_estimated_until_the_window_is_full() {
        let mut detector = PitchDetector::new(48_000.0, 100.0, 1000.0);
        let window = detector.window();
        let sine = tone(440.0, 48_000.0, 0.1, |p| (p * std::f32::consts::TAU).sin());
        assert_eq!(detector.process(&sine[..window - 1]), None);
        assert!(detector.process(&sine[window - 1..]).is_some());
        detector.reset();
        assert_eq!(detector.pitch(), None);
    }
}
