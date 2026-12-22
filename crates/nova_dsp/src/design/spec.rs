//! Designing from a specification instead of an order: the lowest order of each family
//! that meets passband and stopband edges and levels, and the [`Design`] and cutoff that
//! realise it.

use super::{Cascade, Design, Pass};
use crate::math::elliptic_k;

/// An IIR family that [`Spec`] can size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Family {
    /// Maximally flat: the highest order for a given spec, no ripple anywhere.
    Butterworth,
    /// Ripple in the passband, monotonic stopband.
    Chebyshev1,
    /// Flat passband, ripple in the stopband.
    Chebyshev2,
    /// Ripple in both bands: the lowest order for a given spec.
    Elliptic,
}

/// Band edges (Hz) and levels: the passband may droop by at most `ripple_db`, the stopband
/// must be at least `stopband_db` down. For a low-pass `pass_hz < stop_hz`; for a
/// high-pass the other way round.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spec {
    /// The passband edge in Hz.
    pub pass_hz: f32,
    /// The stopband edge in Hz.
    pub stop_hz: f32,
    /// The most the passband may deviate, in dB.
    pub ripple_db: f32,
    /// The least attenuation in the stopband, in dB (positive).
    pub stopband_db: f32,
}

impl Spec {
    /// Prewarped edges (passband, stopband), or `None` for an unusable spec.
    fn warped(&self, sample_rate: f64) -> Option<(f64, f64)> {
        if !crate::limits::is_usable_rate(sample_rate) {
            return None;
        }
        let nyquist = sample_rate * 0.499;
        let warp = |hz: f32| {
            let hz = f64::from(hz);
            (hz.is_finite() && hz > 0.0)
                .then(|| (std::f64::consts::PI * hz.min(nyquist) / sample_rate).tan())
        };
        let (pass, stop) = (warp(self.pass_hz)?, warp(self.stop_hz)?);
        (pass != stop).then_some((pass, stop))
    }

    /// The pass type the edges imply.
    pub fn pass(&self) -> Pass {
        if self.pass_hz <= self.stop_hz {
            Pass::LowPass
        } else {
            Pass::HighPass
        }
    }

    /// (ε², δ²−1) terms: `10^(Ap/10) − 1` and `10^(As/10) − 1`.
    fn levels(&self) -> (f64, f64) {
        let ripple = f64::from(crate::limits::clamp(self.ripple_db, 0.01, 12.0));
        let stop = f64::from(crate::limits::clamp(
            self.stopband_db,
            ripple as f32 + 1.0,
            150.0,
        ));
        (
            10.0_f64.powf(ripple / 10.0) - 1.0,
            10.0_f64.powf(stop / 10.0) - 1.0,
        )
    }

    /// The lowest order of `family` that meets the spec (not capped at the 8 a
    /// [`Cascade`] holds); 1 for an unusable spec.
    pub fn order(&self, family: Family, sample_rate: f64) -> usize {
        let Some((pass, stop)) = self.warped(sample_rate) else {
            return 1;
        };
        let selectivity = (stop / pass).max(pass / stop);
        let (e2, d2) = self.levels();
        let order = match family {
            Family::Butterworth => (d2 / e2).log10() / (2.0 * selectivity.log10()),
            Family::Chebyshev1 | Family::Chebyshev2 => {
                (d2 / e2).sqrt().acosh() / selectivity.acosh()
            }
            Family::Elliptic => {
                let k = 1.0 / selectivity;
                let k1 = (e2 / d2).sqrt();
                let complement = |k: f64| elliptic_k((1.0 - k * k).sqrt());
                elliptic_k(k) * complement(k1) / (complement(k) * elliptic_k(k1))
            }
        };
        // A hair of tolerance so an exactly met spec doesn't round up.
        ((order - 1e-9).ceil() as usize).max(1)
    }

    /// The design (order capped at 8) and the frequency to give [`Cascade`] for it: the
    /// passband edge for Chebyshev I and elliptic, the stopband edge for Chebyshev II,
    /// and for Butterworth the −3 dB point that puts the passband edge at exactly
    /// −`ripple_db`.
    pub fn design(&self, family: Family, sample_rate: f64) -> (Design, f32) {
        let order = self.order(family, sample_rate).min(8);
        let (e2, _) = self.levels();
        let (ripple_db, stopband_db) = (self.ripple_db, self.stopband_db);
        match family {
            Family::Butterworth => {
                let frequency = self.warped(sample_rate).map_or(self.pass_hz, |(pass, _)| {
                    // |H(Ωp)|² = 1 / (1 + (Ωp/Ωc)^2n) = 1 / (1 + ε²) for a low-pass.
                    let ratio = e2.powf(1.0 / (2.0 * order as f64));
                    let cutoff = match self.pass() {
                        Pass::LowPass => pass / ratio,
                        Pass::HighPass => pass * ratio,
                    };
                    (cutoff.atan() * sample_rate / std::f64::consts::PI) as f32
                });
                (Design::Butterworth { order }, frequency)
            }
            Family::Chebyshev1 => (Design::Chebyshev1 { order, ripple_db }, self.pass_hz),
            Family::Chebyshev2 => (Design::Chebyshev2 { order, stopband_db }, self.stop_hz),
            Family::Elliptic => (
                Design::Elliptic {
                    order,
                    ripple_db,
                    stopband_db,
                },
                self.pass_hz,
            ),
        }
    }

    /// A ready [`Cascade`] for the spec (allocation-free).
    pub fn cascade(&self, family: Family, sample_rate: f64) -> Cascade {
        let (design, frequency) = self.design(family, sample_rate);
        Cascade::new(design, self.pass(), frequency, sample_rate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db(gain: f32) -> f32 {
        20.0 * gain.max(1e-12).log10()
    }

    /// Worst passband and stopband levels over the bands.
    fn levels(cascade: &Cascade, spec: &Spec, rate: f64) -> (f32, f32) {
        let (pass_band, stop_band) = match spec.pass() {
            Pass::LowPass => ((10.0, spec.pass_hz), (spec.stop_hz, (rate * 0.49) as f32)),
            Pass::HighPass => ((spec.pass_hz, (rate * 0.49) as f32), (10.0, spec.stop_hz)),
        };
        let scan = |(low, high): (f32, f32), pick: fn(f32, f32) -> f32, start: f32| {
            (0..=400)
                .map(|n| low + (high - low) * n as f32 / 400.0)
                .map(|f| db(cascade.magnitude(f, rate)))
                .fold(start, pick)
        };
        (
            scan(pass_band, f32::min, 0.0),
            scan(stop_band, f32::max, -300.0),
        )
    }

    #[test]
    fn spec_designs_use_the_lowest_order_that_meets_the_spec() {
        let rate = 48_000.0;
        let low = Spec {
            pass_hz: 1_000.0,
            stop_hz: 3_000.0,
            ripple_db: 1.0,
            stopband_db: 40.0,
        };
        // Textbook order formulas on the prewarped edges (selectivity 3.035).
        assert_eq!(low.order(Family::Butterworth, rate), 5);
        assert_eq!(low.order(Family::Chebyshev1, rate), 4);
        assert_eq!(low.order(Family::Chebyshev2, rate), 4);
        assert_eq!(low.order(Family::Elliptic, rate), 3);
        let high = Spec {
            pass_hz: 4_000.0,
            stop_hz: 1_500.0,
            ripple_db: 0.5,
            stopband_db: 40.0,
        };
        assert_eq!(high.order(Family::Butterworth, rate), 6);
        for spec in [low, high] {
            for family in [
                Family::Butterworth,
                Family::Chebyshev1,
                Family::Chebyshev2,
                Family::Elliptic,
            ] {
                let cascade = spec.cascade(family, rate);
                let (pass, stop) = levels(&cascade, &spec, rate);
                assert!(
                    pass >= -spec.ripple_db - 0.02,
                    "{family:?} {spec:?}: passband {pass}"
                );
                assert!(
                    stop <= -spec.stopband_db + 0.02,
                    "{family:?} {spec:?}: stop {stop}"
                );
                // One order less misses the spec somewhere.
                let order = spec.order(family, rate);
                let (design, frequency) = spec.design(family, rate);
                let lower = match design {
                    Design::Butterworth { .. } => Design::Butterworth { order: order - 1 },
                    Design::Chebyshev1 { ripple_db, .. } => Design::Chebyshev1 {
                        order: order - 1,
                        ripple_db,
                    },
                    Design::Chebyshev2 { stopband_db, .. } => Design::Chebyshev2 {
                        order: order - 1,
                        stopband_db,
                    },
                    Design::Elliptic {
                        ripple_db,
                        stopband_db,
                        ..
                    } => Design::Elliptic {
                        order: order - 1,
                        ripple_db,
                        stopband_db,
                    },
                    _ => unreachable!(),
                };
                if order > 1 {
                    // For Butterworth the cutoff is re-derived for the lower order.
                    let frequency = if family == Family::Butterworth {
                        let e2 = 10.0_f64.powf(f64::from(spec.ripple_db) / 10.0) - 1.0;
                        let warp = (std::f64::consts::PI * f64::from(spec.pass_hz) / rate).tan();
                        let ratio = e2.powf(1.0 / (2.0 * (order - 1) as f64));
                        let cutoff = if spec.pass() == Pass::LowPass {
                            warp / ratio
                        } else {
                            warp * ratio
                        };
                        (cutoff.atan() * rate / std::f64::consts::PI) as f32
                    } else {
                        frequency
                    };
                    let weaker = Cascade::new(lower, spec.pass(), frequency, rate);
                    let (pass, stop) = levels(&weaker, &spec, rate);
                    assert!(
                        pass < -spec.ripple_db - 0.02 || stop > -spec.stopband_db + 0.02,
                        "{family:?} order {} already meets {spec:?}",
                        order - 1
                    );
                }
            }
        }
        // Unusable specs give order 1 instead of NaN arithmetic.
        let bad = Spec {
            pass_hz: f32::NAN,
            ..low
        };
        assert_eq!(bad.order(Family::Elliptic, rate), 1);
        assert_eq!(low.order(Family::Butterworth, 0.0), 1);
    }
}
