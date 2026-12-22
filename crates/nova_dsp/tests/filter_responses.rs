//! Responses of the RBJ band-pass, notch and all-pass biquads (against the cookbook's
//! analog prototypes), every SVF output (against the TPT/Simper transfer functions), and
//! the one-pole high-pass.

use nova_dsp::{Biquad, BiquadKind, OnePole, Svf, SvfMode};
use std::f64::consts::{PI, TAU};

const RATE: f64 = 48_000.0;

fn db(gain: f64) -> f64 {
    20.0 * gain.log10()
}

/// Steady-state gain and phase of a per-sample filter at `hz`, by correlating the output
/// with a sine and a cosine after the transient.
fn measure(mut filter: impl FnMut(f32) -> f32, hz: f64) -> (f64, f64) {
    let w = TAU * hz / RATE;
    let (settle, count) = (24_000, 48_000);
    let (mut re, mut im) = (0.0, 0.0);
    for n in 0..settle + count {
        let y = f64::from(filter((w * n as f64).sin() as f32));
        if n >= settle {
            re += y * (w * n as f64).sin();
            im += y * (w * n as f64).cos();
        }
    }
    let scale = 2.0 / count as f64;
    ((re * re + im * im).sqrt() * scale, im.atan2(re))
}

/// The bilinear transform's prewarped analog frequency for a digital `hz`, relative to a
/// cutoff `f0` (both prewarped), so a digital RBJ response equals the analog prototype
/// evaluated there.
fn warped_ratio(hz: f64, f0: f64) -> f64 {
    let warp = |f: f64| (PI * f / RATE).tan();
    warp(hz) / warp(f0)
}

#[test]
fn biquad_band_pass_notch_and_all_pass_match_the_cookbook() {
    let (f0, q) = (1_000.0, 2.0);
    // Cookbook band-pass (constant 0 dB peak): H(s) = (s/Q) / (s² + s/Q + 1).
    let band_pass = Biquad::new(BiquadKind::BandPass, f0 as f32, q as f32, RATE);
    let notch = Biquad::new(BiquadKind::Notch, f0 as f32, q as f32, RATE);
    let all_pass = Biquad::new(BiquadKind::AllPass, f0 as f32, q as f32, RATE);
    for hz in [50.0, 300.0, 700.0, 1_000.0, 1_400.0, 4_000.0, 15_000.0] {
        let w = warped_ratio(hz, f0);
        let denominator = ((1.0 - w * w).powi(2) + (w / q).powi(2)).sqrt();
        let bp = (w / q) / denominator;
        let notch_gain = (1.0 - w * w).abs() / denominator;
        let got_bp = f64::from(band_pass.magnitude(hz as f32, RATE));
        let got_notch = f64::from(notch.magnitude(hz as f32, RATE));
        assert!(
            (got_bp - bp).abs() < 1e-4,
            "band-pass at {hz}: {got_bp} vs {bp}"
        );
        assert!((got_notch - notch_gain).abs() < 1e-4, "notch at {hz}");
        assert!(
            (f64::from(all_pass.magnitude(hz as f32, RATE)) - 1.0).abs() < 1e-5,
            "all-pass is flat at {hz}"
        );
        // All-pass phase: −2·atan2(w/Q, 1 − w²), wrapped.
        let expected = -2.0 * (w / q).atan2(1.0 - w * w);
        let expected = (expected + PI).rem_euclid(TAU) - PI;
        let got = f64::from(all_pass.phase(hz as f32, RATE));
        let difference = (got - expected + PI).rem_euclid(TAU) - PI;
        assert!(
            difference.abs() < 1e-3,
            "all-pass phase at {hz}: {got} vs {expected}"
        );
    }
    // The landmarks: band-pass 0 dB and notch silent at f0, all-pass −180° there.
    assert!(db(f64::from(band_pass.magnitude(1_000.0, RATE))).abs() < 1e-3);
    assert!(notch.magnitude(1_000.0, RATE) < 1e-4);
    assert!((f64::from(all_pass.phase(1_000.0, RATE)).abs() - PI).abs() < 1e-3);
    // Processing agrees with the analysis: run the band-pass on a sine.
    let mut running = band_pass;
    let (gain, phase) = measure(|x| running.process_sample(x), 1_000.0);
    assert!(
        db(gain).abs() < 0.01 && phase.abs() < 0.01,
        "{gain} {phase}"
    );
}

#[test]
fn every_svf_output_matches_its_transfer_function() {
    let (f0, q) = (2_000.0, 1.5);
    let k = 1.0 / q;
    for hz in [100.0, 800.0, 2_000.0, 5_000.0, 12_000.0] {
        let w = warped_ratio(hz, f0);
        // H(jw) for the TPT SVF outputs: denominator 1 − w² + j·k·w.
        let (den_re, den_im) = (1.0 - w * w, k * w);
        let den = (den_re * den_re + den_im * den_im).sqrt();
        let expected = [
            (SvfMode::LowPass, 1.0 / den),
            (SvfMode::BandPass, w / den),
            (SvfMode::HighPass, w * w / den),
            (SvfMode::Notch, (1.0 - w * w).abs() / den),
            (SvfMode::Peak, (1.0 + w * w) / den),
            (SvfMode::AllPass, 1.0),
        ];
        for (mode, gain) in expected {
            let mut svf = Svf::new(f0 as f32, q as f32, RATE);
            let (got, _) = measure(|x| svf.process_sample(x, mode), hz);
            let close = if gain < 1e-3 {
                (got - gain).abs() < 1e-4
            } else {
                (db(got) - db(gain)).abs() < 0.05
            };
            assert!(
                close,
                "{mode:?} at {hz}: {:.3} dB vs {:.3} dB",
                db(got),
                db(gain)
            );
        }
    }
    // Landmarks at the cutoff: band-pass peaks at Q (its unnormalised gain), the notch
    // is silent, peak is 2Q, all-pass is flat and −180°.
    let mut svf = Svf::new(f0 as f32, q as f32, RATE);
    assert!((measure(|x| svf.process_sample(x, SvfMode::BandPass), f0).0 - q).abs() < 0.01);
    let mut svf = Svf::new(f0 as f32, q as f32, RATE);
    assert!(measure(|x| svf.process_sample(x, SvfMode::Notch), f0).0 < 1e-3);
    let mut svf = Svf::new(f0 as f32, q as f32, RATE);
    assert!((measure(|x| svf.process_sample(x, SvfMode::Peak), f0).0 - 2.0 * q).abs() < 0.01);
    let mut svf = Svf::new(f0 as f32, q as f32, RATE);
    let (_, phase) = measure(|x| svf.process_sample(x, SvfMode::AllPass), f0);
    assert!((phase.abs() - PI).abs() < 0.01, "{phase}");
}

#[test]
fn one_pole_high_pass_is_the_complement_of_its_low_pass() {
    // OnePole's coefficient is the impulse-invariant c = 1 − e^(−2π·fc/fs), so the
    // low-pass is c / (1 − (1 − c)·z⁻¹) and the high-pass is 1 minus that.
    let cutoff = 500.0_f64;
    let c = 1.0 - (-TAU * cutoff / RATE).exp();
    for hz in [20.0, 100.0, 500.0, 2_000.0, 10_000.0] {
        let w = TAU * hz / RATE;
        // HP(z) = (1 − z⁻¹)(1 − c) / (1 − (1 − c) z⁻¹).
        let (num_re, num_im) = ((1.0 - w.cos()) * (1.0 - c), w.sin() * (1.0 - c));
        let (den_re, den_im) = (1.0 - (1.0 - c) * w.cos(), (1.0 - c) * w.sin());
        let expected =
            ((num_re * num_re + num_im * num_im) / (den_re * den_re + den_im * den_im)).sqrt();
        let mut filter = OnePole::new(cutoff as f32, RATE);
        let (got, _) = measure(|x| filter.high_pass(x), hz);
        assert!(
            (db(got) - db(expected)).abs() < 0.05,
            "{hz}: {} vs {}",
            db(got),
            db(expected)
        );
    }
    // DC is removed completely; the top end passes (within the matched-z droop).
    let mut filter = OnePole::new(cutoff as f32, RATE);
    let last = (0..48_000).map(|_| filter.high_pass(1.0)).last().unwrap();
    assert!(last.abs() < 1e-6);
    let mut filter = OnePole::new(cutoff as f32, RATE);
    assert!(db(measure(|x| filter.high_pass(x), 20_000.0).0).abs() < 0.5);
}

/// Block processing ends by zeroing tiny or NaN state, so a NaN block doesn't silence a
/// filter for good and decays don't run on denormals.
#[test]
fn snap_to_zero_clears_tiny_and_nan_state() {
    use nova_dsp::{Ladder, LadderMode};
    let mut biquad = Biquad::new(BiquadKind::LowPass, 1_000.0, 0.7, RATE);
    let mut svf = Svf::new(1_000.0, 0.7, RATE);
    let mut ladder = Ladder::new(LadderMode::LowPass24, 1_000.0, 0.5, RATE);
    let mut one_pole = OnePole::new(500.0, RATE);
    let mut poisoned = [f32::NAN; 16];
    biquad.process_block(&mut poisoned);
    let mut poisoned = [f32::NAN; 16];
    svf.process_block(&mut poisoned, SvfMode::LowPass);
    let _ = ladder.process_sample(f32::NAN);
    ladder.snap_to_zero();
    let _ = one_pole.low_pass(f32::NAN);
    one_pole.snap_to_zero();
    for _ in 0..64 {
        assert!(biquad.process_sample(0.5).is_finite());
        assert!(svf.process_sample(0.5, SvfMode::LowPass).is_finite());
        assert!(ladder.process_sample(0.5).is_finite());
        assert!(one_pole.low_pass(0.5).is_finite());
    }
    // A decayed tail is exactly zero after a block of silence plus the snap.
    let mut silence = [0.0_f32; 48_000];
    biquad.process_block(&mut silence);
    svf.process_block(&mut silence, SvfMode::LowPass);
    assert_eq!(biquad.process_sample(0.0), 0.0);
    assert_eq!(svf.process_sample(0.0, SvfMode::LowPass), 0.0);
}
