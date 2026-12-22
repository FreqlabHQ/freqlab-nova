//! Built on the other designs: a half-band low-pass, spectral inversion and DC-gain
//! normalisation.

use super::{MAX_EQUIRIPPLE_TAPS, low_pass_equiripple, magnitude};

/// A half-band low-pass (cutoff at a quarter of the rate, every other tap zero, centre
/// tap 0.5): the filter 2× resamplers use.
///
/// `transition_width` is the transition band as a fraction of the rate (centred on
/// rate / 4; 0.001..=0.45) and `attenuation_db` the stopband level (e.g. -90). The length
/// grows until the stopband meets it, up to 1023 taps: a narrow transition with a deep
/// stopband can need more, and then gets the 1023-tap half-band, short of that stopband.
/// Equiripple (Parks–McClellan) with both bands weighted alike, which makes the design
/// half-band; the zero taps are then set exactly.
pub fn half_band_equiripple(transition_width: f32, attenuation_db: f32) -> Vec<f32> {
    let width = f64::from(crate::limits::clamp(transition_width, 0.001, 0.45));
    let target = f64::from(-attenuation_db.abs().clamp(10.0, 300.0));
    let ripple = 10.0_f64.powf(target / 20.0);
    // Bellanger's length estimate for equal ripples, rounded to 4m + 3 taps.
    let estimate = (2.0 / 3.0) * (1.0 / (10.0 * ripple * ripple)).log10() / width;
    let mut taps = (((estimate as usize).saturating_sub(3) / 4) * 4 + 3).min(MAX_EQUIRIPPLE_TAPS);
    let stop_edge = 0.25 + width / 2.0;
    loop {
        let mut h = low_pass_equiripple(0.25, width as f32, 1.0, taps, 1.0);
        let centre = h.len() / 2;
        for (index, tap) in h.iter_mut().enumerate() {
            let distance = index.abs_diff(centre);
            if distance == 0 {
                *tap = 0.5;
            } else if distance % 2 == 0 {
                *tap = 0.0;
            }
        }
        let worst = (0..=200)
            .map(|n| stop_edge + (0.5 - stop_edge) * n as f64 / 200.0)
            .map(|f| f64::from(magnitude(&h, f as f32, 1.0)))
            .fold(0.0, f64::max);
        if 20.0 * worst.max(1e-30).log10() <= target || taps + 4 > MAX_EQUIRIPPLE_TAPS {
            return h;
        }
        taps += 4;
    }
}

/// Turns an odd-length linear-phase low-pass into the complementary high-pass
/// (`δ − h`): any low-pass design here (least squares, equiripple, transition method)
/// becomes a high-pass at the same edge. Even lengths are left alone (no centre tap).
pub fn spectral_inversion(coefficients: &mut [f32]) {
    if coefficients.len() % 2 == 1 {
        let centre = coefficients.len() / 2;
        for tap in coefficients.iter_mut() {
            *tap = -*tap;
        }
        coefficients[centre] += 1.0;
    }
}

/// Scales the taps so the DC gain is exactly 1 (left alone if they sum to 0).
pub fn normalize_dc_gain(coefficients: &mut [f32]) {
    let sum: f64 = coefficients.iter().map(|&c| f64::from(c)).sum();
    if sum.is_finite() && sum.abs() > 1e-12 {
        let scale = (1.0 / sum) as f32;
        for tap in coefficients {
            *tap *= scale;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_band_designs_are_half_band_and_meet_their_attenuation() {
        for (width, db) in [(0.1, -60.0), (0.05, -90.0)] {
            let h = half_band_equiripple(width, db);
            assert_eq!(h.len() % 4, 3, "4m + 3 taps");
            let centre = h.len() / 2;
            assert_eq!(h[centre], 0.5);
            for (index, tap) in h.iter().enumerate() {
                if index != centre && index.abs_diff(centre) % 2 == 0 {
                    assert_eq!(*tap, 0.0);
                }
            }
            // Half-band symmetry: |H(f)|² + |H(0.5 − f)|² ≈ 1 → H(0.25) = 0.5.
            assert!((magnitude(&h, 0.25, 1.0) - 0.5).abs() < 1e-3);
            let stop = 0.25 + width / 2.0;
            for n in 0..=50 {
                let f = stop + (0.5 - stop) * n as f32 / 50.0;
                let level = 20.0 * magnitude(&h, f, 1.0).log10();
                assert!(level <= db + 0.5, "{width} {db}: {level} dB at {f}");
            }
            assert!((magnitude(&h, 0.0, 1.0) - 1.0).abs() < 1e-2);
        }
    }

    #[test]
    fn a_design_past_the_longest_filter_is_still_half_band() {
        // The length estimates are 1333 and 8667 taps. At 1023 taps the first falls just
        // short; the second can't do better than about 5% ripple (the equiripple design),
        // or less where the exchange doesn't converge and least squares stands in, which
        // depends on the platform's rounding.
        for (width, db, ripple) in [(0.004, -90.0, 1e-3), (0.001, -140.0, 0.06)] {
            let h = half_band_equiripple(width, db);
            assert_eq!(h.len(), 1023);
            let centre = h.len() / 2;
            assert_eq!(h[centre], 0.5);
            for (index, tap) in h.iter().enumerate() {
                if index != centre && index.abs_diff(centre) % 2 == 0 {
                    assert_eq!(*tap, 0.0, "tap {index}");
                }
            }
            let dc: f64 = h.iter().map(|&tap| f64::from(tap)).sum();
            assert!((dc - 1.0).abs() < ripple, "{width} {db}: DC gain {dc}");
            assert!((f64::from(magnitude(&h, 0.1, 1.0)) - 1.0).abs() < ripple);
            assert!((magnitude(&h, 0.25, 1.0) - 0.5).abs() < 1e-3);
            assert!(f64::from(magnitude(&h, 0.4, 1.0)) < ripple);
        }
    }

    #[test]
    fn spectral_inversion_and_dc_normalisation() {
        let sr = 48_000.0;
        let mut h = super::super::low_pass_least_squares(4_000.0, 1_000.0, sr, 127, 10.0);
        spectral_inversion(&mut h);
        assert!(magnitude(&h, 100.0, sr) < 0.01);
        assert!((magnitude(&h, 12_000.0, sr) - 1.0).abs() < 0.01);
        let mut even = [1.0_f32, 1.0];
        spectral_inversion(&mut even);
        assert_eq!(even, [1.0, 1.0]);
        let mut taps = [1.0_f32, 2.0, 1.0];
        normalize_dc_gain(&mut taps);
        assert_eq!(taps, [0.25, 0.5, 0.25]);
        let mut zero = [1.0_f32, -1.0];
        normalize_dc_gain(&mut zero);
        assert_eq!(zero, [1.0, -1.0]);
    }
}
