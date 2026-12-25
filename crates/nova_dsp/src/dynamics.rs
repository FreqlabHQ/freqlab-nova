//! Dynamics: a feed-forward compressor gain computer with a soft knee, a noise gate, a
//! lookahead brickwall limiter, and soft clipping curves.

use crate::delay::DelayLine;
use crate::env::{EnvelopeFollower, one_pole};
use crate::level::{db_to_gain, gain_to_db};
use crate::limits::{clamp, silence_non_finite, snap, usable_rate_or_default};
use crate::oversample::Oversampler;

/// Compressor settings, in dB and milliseconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompressorSettings {
    /// The level above which gain is reduced, in dBFS.
    pub threshold_db: f32,
    /// Input dB per output dB above the threshold (1 is no compression; at least 1).
    pub ratio: f32,
    /// Soft-knee width; 0 is a hard knee.
    pub knee_db: f32,
    /// How fast the gain comes down when the level rises, in ms.
    pub attack_ms: f32,
    /// How fast the gain recovers when the level falls, in ms.
    pub release_ms: f32,
    /// Gain added after compression, in dB.
    pub makeup_db: f32,
}

impl Default for CompressorSettings {
    fn default() -> Self {
        Self {
            threshold_db: -18.0,
            ratio: 4.0,
            knee_db: 6.0,
            attack_ms: 5.0,
            release_ms: 100.0,
            makeup_db: 0.0,
        }
    }
}

/// Feed-forward compressor. Feed it the detector signal (the input, or a sidechain) and
/// multiply the audio by the gain it returns. Use `ratio` ≥ 20 and a short attack for a
/// limiter (add lookahead with a [`crate::DelayLine`] on the audio). Call
/// [`snap_to_zero`](Self::snap_to_zero) once per block.
#[derive(Debug, Clone, Copy)]
pub struct Compressor {
    detector: EnvelopeFollower,
    threshold_db: f32,
    ratio: f32,
    knee_db: f32,
    makeup_db: f32,
    reduction_db: f32,
}

impl Compressor {
    /// [`CompressorSettings::default`]: -18 dB threshold, 4:1, 6 dB knee, 5 ms attack,
    /// 100 ms release.
    pub fn new(sample_rate: f64) -> Self {
        let settings = CompressorSettings::default();
        Self {
            detector: EnvelopeFollower::peak(settings.attack_ms, settings.release_ms, sample_rate),
            threshold_db: settings.threshold_db,
            ratio: settings.ratio,
            knee_db: settings.knee_db,
            makeup_db: settings.makeup_db,
            reduction_db: 0.0,
        }
    }

    /// New settings; the detector's level is kept, so changing them mid-note doesn't
    /// click. A NaN threshold or make-up gain keeps the last one.
    pub fn set(&mut self, settings: CompressorSettings, sample_rate: f64) {
        if !settings.threshold_db.is_nan() {
            self.threshold_db = settings.threshold_db;
        }
        self.ratio = settings.ratio.max(1.0);
        self.knee_db = settings.knee_db.max(0.0);
        if !settings.makeup_db.is_nan() {
            self.makeup_db = settings.makeup_db;
        }
        self.detector
            .set(settings.attack_ms, settings.release_ms, sample_rate);
    }

    /// Static curve: output level for an input level, in dB.
    pub fn curve(&self, input_db: f32) -> f32 {
        let over = input_db - self.threshold_db;
        let slope = 1.0 / self.ratio - 1.0;
        if 2.0 * over < -self.knee_db {
            input_db
        } else if 2.0 * over.abs() <= self.knee_db && self.knee_db > 0.0 {
            input_db + slope * (over + self.knee_db / 2.0).powi(2) / (2.0 * self.knee_db)
        } else {
            input_db + slope * over
        }
    }

    /// The gain (linear) for this detector sample.
    #[inline]
    pub fn next_gain(&mut self, detector: f32) -> f32 {
        let level_db = gain_to_db(self.detector.process_sample(detector));
        self.reduction_db = self.curve(level_db) - level_db;
        db_to_gain(self.reduction_db + self.makeup_db)
    }

    /// Current gain reduction in dB (≤ 0), for a meter (`Block::set_output`).
    pub fn reduction_db(&self) -> f32 {
        self.reduction_db
    }

    /// Sets a detector level below about -160 dB to zero (see
    /// [`EnvelopeFollower::snap_to_zero`]). Call it once per block.
    pub fn snap_to_zero(&mut self) {
        self.detector.snap_to_zero();
    }

    /// Forgets the detector's level and the gain reduction; the settings stay.
    pub fn reset(&mut self) {
        self.detector.reset();
        self.reduction_db = 0.0;
    }
}

/// Soft clipping curves, all unity gain near zero and bounded to ±1.
pub mod soft_clip {
    /// tanh: smooth, saturates gently.
    #[inline]
    pub fn tanh(x: f32) -> f32 {
        x.tanh()
    }

    /// Cubic: cheaper, hard ceiling at ±1 reached at |x| = 1.5.
    #[inline]
    pub fn cubic(x: f32) -> f32 {
        let x = x.clamp(-1.5, 1.5);
        x - x * x * x * (4.0 / 27.0)
    }

    /// Hard clip.
    #[inline]
    pub fn hard(x: f32) -> f32 {
        x.clamp(-1.0, 1.0)
    }
}

/// Noise gate settings, in dB and milliseconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoiseGateSettings {
    /// Opens above this level.
    pub threshold_db: f32,
    /// Closes only once the level is this far below the threshold, so a level hovering
    /// at the threshold doesn't chatter.
    pub hysteresis_db: f32,
    /// How fast the gate opens, in ms.
    pub attack_ms: f32,
    /// Stays open this long after the level drops below the close threshold.
    pub hold_ms: f32,
    /// How fast the gate closes once the hold has run out, in ms.
    pub release_ms: f32,
    /// Gain when closed: -144 dB or lower is silence, -20 dB a gentle expander.
    pub range_db: f32,
    /// Downward expansion while closed: each dB below the close threshold takes
    /// `ratio - 1` dB more off, down to `range_db`. Infinity (the default) drops straight
    /// to `range_db`, a classic gate.
    pub ratio: f32,
}

impl Default for NoiseGateSettings {
    fn default() -> Self {
        Self {
            threshold_db: -50.0,
            hysteresis_db: 6.0,
            attack_ms: 1.0,
            hold_ms: 50.0,
            release_ms: 100.0,
            range_db: -144.0,
            ratio: f32::INFINITY,
        }
    }
}

/// Noise gate with hold and hysteresis. Like [`Compressor`], feed it the detector signal
/// (the input, or a sidechain/key input) and multiply the audio by the gain it returns.
/// Call [`snap_to_zero`](Self::snap_to_zero) once per block.
#[derive(Debug, Clone, Copy)]
pub struct NoiseGate {
    detector: EnvelopeFollower,
    open_level: f32,
    close_level: f32,
    hold_samples: u32,
    hold_left: u32,
    attack: f32,
    release: f32,
    floor: f32,
    /// `ratio - 1`, or infinity for a hard gate.
    expansion: f32,
    gain: f32,
    open: bool,
}

impl NoiseGate {
    /// The detector's times: fast peak detection, as the gate's own attack and release
    /// shape the gain.
    const DETECTOR_ATTACK_MS: f32 = 0.1;
    const DETECTOR_RELEASE_MS: f32 = 5.0;

    /// A gate with `settings`, starting closed.
    pub fn new(settings: NoiseGateSettings, sample_rate: f64) -> Self {
        let mut gate = Self {
            detector: EnvelopeFollower::peak(
                Self::DETECTOR_ATTACK_MS,
                Self::DETECTOR_RELEASE_MS,
                sample_rate,
            ),
            open_level: 0.0,
            close_level: 0.0,
            hold_samples: 0,
            hold_left: 0,
            attack: 1.0,
            release: 1.0,
            floor: 0.0,
            expansion: f32::INFINITY,
            gain: 0.0,
            open: false,
        };
        gate.set(settings, sample_rate);
        gate.gain = gate.floor;
        gate
    }

    /// New settings; the gate's state (open or closed, current gain) is kept.
    pub fn set(&mut self, settings: NoiseGateSettings, sample_rate: f64) {
        // The detector's times are fixed, but it has to follow a new sample rate.
        self.detector.set(
            Self::DETECTOR_ATTACK_MS,
            Self::DETECTOR_RELEASE_MS,
            sample_rate,
        );
        self.open_level = db_to_gain(settings.threshold_db);
        self.close_level = db_to_gain(settings.threshold_db - settings.hysteresis_db.max(0.0));
        self.hold_samples = (f64::from(settings.hold_ms.max(0.0)) * 0.001 * sample_rate) as u32;
        self.attack = one_pole(settings.attack_ms, sample_rate);
        self.release = one_pole(settings.release_ms, sample_rate);
        self.floor = db_to_gain(settings.range_db.min(0.0));
        let ratio = crate::limits::clamp(settings.ratio, 1.0, f32::INFINITY);
        self.expansion = if ratio.is_finite() {
            ratio - 1.0
        } else {
            f32::INFINITY
        };
    }

    /// The gain (linear, `range`..=1) for this detector sample.
    #[inline]
    pub fn next_gain(&mut self, detector: f32) -> f32 {
        let level = self.detector.process_sample(detector);
        if level > self.open_level {
            self.open = true;
            self.hold_left = self.hold_samples;
        } else if level < self.close_level {
            if self.hold_left > 0 {
                self.hold_left -= 1;
            } else {
                self.open = false;
            }
        }
        let (target, coefficient) = if self.open {
            (1.0, self.attack)
        } else if self.expansion.is_finite() {
            // Expander: the gain falls with the level below the close threshold.
            let below_db =
                crate::level::gain_to_db(level) - crate::level::gain_to_db(self.close_level);
            let gain = crate::level::db_to_gain((below_db.min(0.0) * self.expansion).max(-144.0));
            (gain.max(self.floor), self.release)
        } else {
            (self.floor, self.release)
        };
        self.gain += (target - self.gain) * coefficient;
        self.gain
    }

    /// True from when the level crosses the threshold until it has stayed under the
    /// closing level for the hold time.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Sets a detector level or gain below about -160 dB to zero. Call it once per
    /// block: a gate closing to silence (`range_db` at its floor) otherwise leaves its
    /// gain in the subnormal range, multiplied into the audio.
    pub fn snap_to_zero(&mut self) {
        self.detector.snap_to_zero();
        self.gain = snap(self.gain);
    }

    /// Closes the gate and forgets the detector's level; the settings stay.
    pub fn reset(&mut self) {
        self.detector.reset();
        self.open = false;
        self.hold_left = 0;
        self.gain = self.floor;
    }
}

/// Minimum of the last `window` values (monotonic queue in a fixed ring).
#[derive(Debug, Clone)]
struct SlidingMin {
    values: Vec<f32>,
    times: Vec<u64>,
    front: usize,
    len: usize,
    window: u64,
    now: u64,
}

impl SlidingMin {
    fn new(window: usize) -> Self {
        Self {
            values: vec![0.0; window + 1],
            times: vec![0; window + 1],
            front: 0,
            len: 0,
            window: window as u64,
            now: 0,
        }
    }

    #[inline]
    fn push(&mut self, value: f32) -> f32 {
        let capacity = self.values.len();
        // Drop larger values from the back: they can never be the minimum again.
        while self.len > 0 && self.values[(self.front + self.len - 1) % capacity] >= value {
            self.len -= 1;
        }
        let back = (self.front + self.len) % capacity;
        self.values[back] = value;
        self.times[back] = self.now;
        self.len += 1;
        // Drop values older than the window from the front.
        while self.times[self.front] + self.window <= self.now {
            self.front = (self.front + 1) % capacity;
            self.len -= 1;
        }
        self.now += 1;
        self.values[self.front]
    }

    fn reset(&mut self) {
        self.len = 0;
        self.front = 0;
    }
}

/// One channel's audio delay and, for true peak, its oversampled detector.
struct LimiterChannel {
    delay: DelayLine,
    oversampler: Option<Oversampler>,
    /// This block's inter-sample peaks (true-peak mode).
    peaks: Vec<f32>,
    /// The two previous blocks' last peaks, for the 3-sample detector window.
    previous: [f32; 2],
}

impl LimiterChannel {
    /// Fills `peaks[..samples.len()]` with the inter-sample peak at each position
    /// (delayed by the oversampler's up-path latency).
    fn find_peaks(&mut self, samples: &[f32]) {
        let Some(oversampler) = &mut self.oversampler else {
            return;
        };
        let peaks = &mut self.peaks;
        let factor = oversampler.factor();
        oversampler.analyze(samples, |high| {
            for (peak, group) in peaks.iter_mut().zip(high.chunks_exact(factor)) {
                *peak = group.iter().fold(0.0, |m: f32, x| m.max(x.abs()));
            }
        });
    }

    /// Detector level at index `i` of the block: the peak window, 3 samples wide.
    #[inline]
    fn peak_window(&mut self, i: usize) -> f32 {
        if self.oversampler.is_none() {
            return 0.0;
        }
        let p = self.peaks[i];
        let level = p.max(self.previous[0]).max(self.previous[1]);
        self.previous = [p, self.previous[0]];
        level
    }
}

/// Lookahead brickwall limiter: the output never exceeds the ceiling. The audio is
/// delayed by the lookahead; the gain needed by each incoming peak is spread over the
/// lookahead (sliding minimum, then a moving average) so it is fully applied when the peak
/// comes out, then recovers with the release time. True-peak mode also detects peaks
/// between samples on a 4× oversampled copy, which adds a little latency. Mono, or stereo
/// with one gain for both channels (no image shift). Report [`Limiter::latency`].
pub struct Limiter {
    channels: [LimiterChannel; 2],
    max_block: usize,
    lookahead: usize,
    /// Extra audio delay matching the true-peak detector.
    extra: usize,
    ceiling: f32,
    release: f32,
    minimum: SlidingMin,
    recovered: f32,
    average: Vec<f32>,
    average_position: usize,
    average_sum: f64,
    gain: f32,
}

impl std::fmt::Debug for Limiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Limiter")
            .field("ceiling", &self.ceiling)
            .field("lookahead", &self.lookahead)
            .field("gain", &self.gain)
            .finish_non_exhaustive()
    }
}

impl Limiter {
    /// The longest lookahead [`new`](Self::new) allocates for, in ms.
    pub const MAX_LOOKAHEAD_MS: f32 = 1_000.0;

    /// `lookahead_ms` (1–5 ms is typical, at most
    /// [`MAX_LOOKAHEAD_MS`](Self::MAX_LOOKAHEAD_MS)) and `true_peak` are fixed here (they
    /// size the buffers); `max_block` is how many samples are processed at a time (longer
    /// blocks are split). An unusable sample rate (0, NaN, infinite) is taken as 48 kHz.
    pub fn new(lookahead_ms: f32, sample_rate: f64, max_block: usize, true_peak: bool) -> Self {
        let sample_rate = usable_rate_or_default(sample_rate);
        let lookahead_ms = clamp(lookahead_ms, 0.0, Self::MAX_LOOKAHEAD_MS);
        let lookahead = ((f64::from(lookahead_ms) * 0.001 * sample_rate).round() as usize).max(1);
        let max_block = max_block.max(1);
        let oversamplers = [(); 2].map(|()| true_peak.then(|| Oversampler::new(2, max_block)));
        let extra = oversamplers[0]
            .as_ref()
            .map_or(0, |o| (o.latency_exact() / 2.0).ceil() as usize + 1);
        let channels = oversamplers.map(|oversampler| LimiterChannel {
            delay: DelayLine::new(lookahead + extra + 1),
            oversampler,
            peaks: vec![0.0; max_block],
            previous: [0.0; 2],
        });
        let mut limiter = Self {
            channels,
            max_block,
            lookahead,
            extra,
            ceiling: 1.0,
            release: 0.0,
            minimum: SlidingMin::new(lookahead + 1),
            recovered: 1.0,
            average: vec![1.0; lookahead],
            average_position: 0,
            average_sum: lookahead as f64,
            gain: 1.0,
        };
        limiter.set_release(100.0, sample_rate);
        limiter
    }

    /// The most the output reaches, in dBFS (e.g. -1.0), at most +24. NaN is ignored.
    pub fn set_ceiling_db(&mut self, ceiling_db: f32) {
        if ceiling_db.is_nan() {
            return;
        }
        self.ceiling = db_to_gain(ceiling_db.min(24.0)).max(1e-6);
    }

    /// How fast the gain recovers after a peak, in ms. Without a usable sample rate it
    /// recovers at once.
    pub fn set_release(&mut self, release_ms: f32, sample_rate: f64) {
        self.release = one_pole(release_ms, sample_rate);
    }

    /// Samples of delay (lookahead, plus the true-peak detector's).
    pub fn latency(&self) -> u32 {
        (self.lookahead + self.extra) as u32
    }

    /// Current gain reduction in dB (≤ 0), for a meter.
    pub fn reduction_db(&self) -> f32 {
        gain_to_db(self.gain)
    }

    /// The gain for a detector level, applied `lookahead` samples later.
    #[inline]
    fn next_gain(&mut self, level: f32) -> f32 {
        let needed = if level > self.ceiling {
            self.ceiling / level
        } else {
            1.0
        };
        let minimum = self.minimum.push(needed);
        // Instant attack to the window minimum, exponential release; never above it.
        self.recovered = if minimum < self.recovered {
            minimum
        } else {
            self.recovered + (minimum - self.recovered) * self.release
        };
        let old = self.average[self.average_position];
        self.average[self.average_position] = self.recovered;
        self.average_position = (self.average_position + 1) % self.average.len();
        self.average_sum += self.recovered as f64 - old as f64;
        self.gain = (self.average_sum / self.average.len() as f64) as f32;
        self.gain
    }

    /// Limits one channel in place. A NaN or infinite sample is taken as silence.
    pub fn process_block(&mut self, samples: &mut [f32]) {
        for chunk in samples.chunks_mut(self.max_block) {
            // Before the detector and delay: the gain for an infinite peak is 0, and 0 × ∞
            // would come out as a full-scale sample.
            silence_non_finite(chunk);
            let [channel, _] = &mut self.channels;
            channel.find_peaks(chunk);
            for (i, sample) in chunk.iter_mut().enumerate() {
                let channel = &mut self.channels[0];
                channel.delay.push(*sample);
                let level = channel
                    .peak_window(i)
                    .max(channel.delay.read(self.extra).abs());
                let delayed = channel.delay.read(self.extra + self.lookahead);
                let gain = self.next_gain(level);
                *sample = crate::limits::clamp(delayed * gain, -self.ceiling, self.ceiling);
            }
        }
    }

    /// Limits a stereo pair with one shared gain. A NaN or infinite sample is taken as
    /// silence.
    pub fn process_stereo(&mut self, left: &mut [f32], right: &mut [f32]) {
        let len = left.len().min(right.len());
        let mut start = 0;
        while start < len {
            let end = (start + self.max_block).min(len);
            let (l, r) = (&mut left[start..end], &mut right[start..end]);
            silence_non_finite(l);
            silence_non_finite(r);
            self.channels[0].find_peaks(l);
            self.channels[1].find_peaks(r);
            for (i, (l, r)) in l.iter_mut().zip(r.iter_mut()).enumerate() {
                let mut level = 0.0_f32;
                for (channel, x) in self.channels.iter_mut().zip([*l, *r]) {
                    channel.delay.push(x);
                    level = level
                        .max(channel.peak_window(i))
                        .max(channel.delay.read(self.extra).abs());
                }
                let gain = self.next_gain(level);
                let delay = self.extra + self.lookahead;
                *l = crate::limits::clamp(
                    self.channels[0].delay.read(delay) * gain,
                    -self.ceiling,
                    self.ceiling,
                );
                *r = crate::limits::clamp(
                    self.channels[1].delay.read(delay) * gain,
                    -self.ceiling,
                    self.ceiling,
                );
            }
            start = end;
        }
    }

    /// Clears the lookahead and returns the gain to unity; the settings stay.
    pub fn reset(&mut self) {
        for channel in &mut self.channels {
            channel.delay.reset();
            channel.previous = [0.0; 2];
            if let Some(oversampler) = &mut channel.oversampler {
                oversampler.reset();
            }
        }
        self.minimum.reset();
        self.recovered = 1.0;
        self.average.fill(1.0);
        self.average_sum = self.average.len() as f64;
        self.gain = 1.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gate_retimes_its_detector_for_a_new_sample_rate() {
        let settings = NoiseGateSettings::default();
        // Built before activation, then given the real rate.
        let mut gate = NoiseGate::new(settings, 0.0);
        gate.set(settings, 48_000.0);
        let fresh = NoiseGate::new(settings, 48_000.0);
        let mut fresh_detector = fresh.detector;
        for n in 0..256 {
            let x = if n % 3 == 0 { 0.5 } else { 0.01 };
            assert_eq!(
                gate.detector.process_sample(x),
                fresh_detector.process_sample(x)
            );
        }
    }

    #[test]
    fn a_nan_ceiling_is_ignored() {
        let mut limiter = Limiter::new(1.0, 48_000.0, 64, false);
        limiter.set_ceiling_db(-1.0);
        let ceiling = limiter.ceiling;
        limiter.set_ceiling_db(f32::NAN);
        assert_eq!(limiter.ceiling, ceiling);
    }

    #[test]
    fn curve_and_gain() {
        let mut comp = Compressor::new(48_000.0);
        let settings = CompressorSettings {
            threshold_db: -20.0,
            ratio: 4.0,
            knee_db: 0.0,
            attack_ms: 1.0,
            release_ms: 50.0,
            makeup_db: 0.0,
        };
        comp.set(settings, 48_000.0);
        assert!(
            (comp.curve(-30.0) + 30.0).abs() < 1e-4,
            "below threshold: unity"
        );
        assert!(
            (comp.curve(0.0) + 15.0).abs() < 1e-4,
            "20 dB over at 4:1 is 5 dB over"
        );
        let mut gain = 1.0;
        for _ in 0..48_000 {
            gain = comp.next_gain(1.0);
        }
        assert!(
            (gain_to_db(gain) + 15.0).abs() < 0.2,
            "{}",
            gain_to_db(gain)
        );
        assert!((comp.reduction_db() + 15.0).abs() < 0.2);
        // A soft knee is continuous at its edges.
        comp.set(
            CompressorSettings {
                knee_db: 10.0,
                ..settings
            },
            48_000.0,
        );
        assert!((comp.curve(-25.0) + 25.0).abs() < 1e-3);
        assert!((comp.curve(-15.0) - (-20.0 + 5.0 / 4.0)).abs() < 1e-3);
    }

    #[test]
    fn soft_clips_are_bounded() {
        for x in [-10.0_f32, -1.0, 0.0, 0.3, 1.0, 10.0] {
            for y in [soft_clip::tanh(x), soft_clip::cubic(x), soft_clip::hard(x)] {
                assert!(y.abs() <= 1.0);
            }
        }
        assert!((soft_clip::cubic(1.5) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn a_gate_ratio_expands_below_the_threshold() {
        let sr = 48_000.0;
        let settings = NoiseGateSettings {
            threshold_db: -20.0,
            hysteresis_db: 0.0,
            ratio: 2.0,
            range_db: -60.0,
            ..NoiseGateSettings::default()
        };
        // A steady level 10 dB below the threshold: ratio 2 takes another 10 dB off.
        let mut gate = NoiseGate::new(settings, sr);
        let level = db_to_gain(-30.0);
        let mut gain = 1.0;
        for _ in 0..48_000 {
            gain = gate.next_gain(level);
        }
        assert!(
            (20.0 * gain.log10() + 10.0).abs() < 0.2,
            "{} dB",
            20.0 * gain.log10()
        );
        // Far below, the range floors it.
        let mut gate = NoiseGate::new(settings, sr);
        for _ in 0..48_000 {
            gain = gate.next_gain(db_to_gain(-120.0));
        }
        assert!((20.0 * gain.log10() + 60.0).abs() < 0.2);
    }

    #[test]
    fn noise_gate_opens_holds_and_closes_with_hysteresis() {
        let sr = 48_000.0;
        let settings = NoiseGateSettings {
            threshold_db: -20.0,
            hysteresis_db: 10.0,
            attack_ms: 0.5,
            hold_ms: 10.0,
            release_ms: 5.0,
            range_db: -144.0,
            ratio: f32::INFINITY,
        };
        let mut gate = NoiseGate::new(settings, sr);
        // Quiet input: stays closed.
        let mut gain = 1.0;
        for _ in 0..4_800 {
            gain = gate.next_gain(0.01);
        }
        assert!(!gate.is_open() && gain < 1e-6);
        // Loud: opens fully.
        for _ in 0..4_800 {
            gain = gate.next_gain(0.5);
        }
        assert!(gate.is_open() && (gain - 1.0).abs() < 1e-3);
        // Between the close level (-30 dB) and the threshold: stays open.
        for _ in 0..48_000 {
            gain = gate.next_gain(db_to_gain(-25.0));
        }
        assert!(gate.is_open() && (gain - 1.0).abs() < 1e-3);
        // Below the close level: open through the hold time, then released.
        let mut closed_at = None;
        for n in 0..48_000 {
            gain = gate.next_gain(0.001);
            if closed_at.is_none() && !gate.is_open() {
                closed_at = Some(n);
            }
        }
        let closed_at = closed_at.expect("gate closes");
        assert!(
            (480..1_000).contains(&closed_at),
            "closed after {closed_at} samples"
        );
        assert!(gain < 1e-6);
        // A range above silence floors the gain there.
        let mut expander = NoiseGate::new(
            NoiseGateSettings {
                range_db: -20.0,
                ..settings
            },
            sr,
        );
        for _ in 0..48_000 {
            gain = expander.next_gain(0.0);
        }
        assert!((gain - 0.1).abs() < 1e-4);
    }

    fn burst(len: usize) -> Vec<f32> {
        (0..len)
            .map(|n| match n {
                0..4_000 => 0.2 * (n as f32 * 0.05).sin(),
                4_000..8_000 => 4.0 * (n as f32 * 0.13).sin(),
                8_000..12_000 if n % 500 == 0 => 3.0,
                8_000..12_000 => 0.1,
                12_000..20_000 => 2.0 * (n as f32 * 2.9).sin(),
                _ => 0.0,
            })
            .collect()
    }

    #[test]
    fn limiter_never_exceeds_the_ceiling() {
        for true_peak in [false, true] {
            let mut limiter = Limiter::new(2.0, 48_000.0, 256, true_peak);
            limiter.set_ceiling_db(-1.0);
            limiter.set_release(50.0, 48_000.0);
            let ceiling = db_to_gain(-1.0);
            let input = burst(30_000);
            let mut output = input.clone();
            for block in output.chunks_mut(100) {
                limiter.process_block(block);
            }
            let peak = output.iter().fold(0.0, |m: f32, x| m.max(x.abs()));
            assert!(peak <= ceiling, "true peak {true_peak}: {peak}");
            // Below the ceiling the signal is just delayed.
            let latency = limiter.latency() as usize;
            for n in latency + 100..3_000 {
                assert!((output[n] - input[n - latency]).abs() < 1e-6);
            }
            // The gain moves smoothly: no sample-to-sample jumps (it isn't clipping).
            let gains: Vec<f32> = (4_200..7_800)
                .filter(|&n| input[n - latency].abs() > 0.5)
                .map(|n| output[n] / input[n - latency])
                .collect();
            for pair in gains.windows(2) {
                assert!((pair[0] - pair[1]).abs() < 0.01, "{pair:?}");
            }
            assert!(limiter.reduction_db() <= 0.0);
        }
    }

    #[test]
    fn a_nan_or_infinite_sample_is_limited_as_silence() {
        for true_peak in [false, true] {
            let mut limiter = Limiter::new(1.0, 48_000.0, 64, true_peak);
            let mut reference = Limiter::new(1.0, 48_000.0, 64, true_peak);
            let mut bad = [0.1_f32; 512];
            (bad[5], bad[9], bad[300]) = (f32::INFINITY, f32::NAN, f32::NEG_INFINITY);
            let mut silenced = [0.1_f32; 512];
            (silenced[5], silenced[9], silenced[300]) = (0.0, 0.0, 0.0);

            let (mut left, mut clean) = (bad, silenced);
            limiter.process_block(&mut left);
            reference.process_block(&mut clean);
            assert_eq!(left, clean, "true peak {true_peak}");
            assert!(left.iter().all(|y| (0.0..=0.1).contains(y)), "{left:?}");
            assert_eq!(limiter.reduction_db(), 0.0);

            let (mut left, mut right) = (bad, [0.1_f32; 512]);
            let (mut clean, mut other) = (silenced, [0.1_f32; 512]);
            limiter.process_stereo(&mut left, &mut right);
            reference.process_stereo(&mut clean, &mut other);
            assert_eq!((left, right), (clean, other), "true peak {true_peak}");
            assert!(left.iter().chain(&right).all(|y| (0.0..=0.1).contains(y)));
        }
    }

    #[test]
    fn true_peak_mode_catches_peaks_between_samples() {
        // A quarter-rate sine at 45°: samples at ±0.92, the waveform peaks at 1.3.
        let input: Vec<f32> = (0..8_000)
            .map(|n| {
                1.3 * (std::f32::consts::FRAC_PI_2 * n as f32 + std::f32::consts::FRAC_PI_4).sin()
            })
            .collect();
        let mut gains = [0.0; 2];
        for (gain, true_peak) in gains.iter_mut().zip([false, true]) {
            let mut limiter = Limiter::new(1.0, 48_000.0, 512, true_peak);
            limiter.set_ceiling_db(0.0);
            let mut output = input.clone();
            limiter.process_block(&mut output);
            *gain = db_to_gain(limiter.reduction_db());
        }
        assert!((gains[0] - 1.0).abs() < 1e-6, "sample peaks are under 0 dB");
        assert!((gains[1] - 1.0 / 1.3).abs() < 0.02, "{}", gains[1]);
    }

    #[test]
    fn stereo_limiting_shares_one_gain() {
        let mut limiter = Limiter::new(1.0, 48_000.0, 128, false);
        limiter.set_ceiling_db(0.0);
        let mut left = burst(16_000);
        let mut right: Vec<f32> = left.iter().map(|x| 0.25 * x).collect();
        let input_left = left.clone();
        limiter.process_stereo(&mut left, &mut right);
        let latency = limiter.latency() as usize;
        for n in latency..16_000 {
            assert!(left[n].abs() <= 1.0 && right[n].abs() <= 1.0);
            if input_left[n - latency].abs() > 0.5 {
                assert!((right[n] - 0.25 * left[n]).abs() < 1e-5, "{n}");
            }
        }
    }
}
