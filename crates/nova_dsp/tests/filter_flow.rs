//! Two harnesses run over every filter:
//!
//! - **Reported vs measured response.** Each filter's analytic `response()` is compared
//!   bin by bin with the FFT of its impulse response, so a wrong transfer function, a
//!   wrong coefficient or a processing bug shows up as a mismatch at some frequency.
//! - **Block vs sample, and reset.** Each [`Processor`] renders the same input through
//!   `process_block` (in uneven chunks) and through `process_sample`; the two must agree,
//!   and after `reset()` the processor must render the input again exactly as it did
//!   when new.

use nova_dsp::chain::{Bias, Bypassable, Gain, Map, Processor, RampedGain, SvfStage};
use nova_dsp::fir::{self, FirLength};
use nova_dsp::{
    Biquad, BiquadKind, Cascade, Chorus, Complex64, DcBlocker, Design, Fir, FirstOrder,
    FirstOrderTpt, Ladder, LadderMode, Limiter, LinkwitzRiley, OnePole, Pass, Phaser, Reverb, Svf,
    SvfMode, Window, soft_clip,
};
use rustfft::FftPlanner;

const RATE: f64 = 48_000.0;
/// Long enough for every impulse response below to decay under f32 resolution.
const LENGTH: usize = 1 << 15;

/// Compares `response(hz)` with the FFT of the impulse response `tick` produces, at every
/// bin up to Nyquist. `amplitude` scales the impulse (small for the ladder, whose
/// response is the small-signal one).
fn assert_response_matches_impulse(
    name: &str,
    mut tick: impl FnMut(f32) -> f32,
    response: impl Fn(f32) -> Complex64,
    amplitude: f32,
) {
    let mut spectrum: Vec<Complex64> = (0..LENGTH)
        .map(|n| {
            let x = if n == 0 { amplitude } else { 0.0 };
            Complex64::new(f64::from(tick(x)) / f64::from(amplitude), 0.0)
        })
        .collect();
    let tail = spectrum[LENGTH - 64..]
        .iter()
        .fold(0.0_f64, |m, h| m.max(h.re.abs()));
    assert!(
        tail < 1e-6,
        "{name}: impulse response still {tail} at the end"
    );
    FftPlanner::new()
        .plan_fft_forward(LENGTH)
        .process(&mut spectrum);
    for (bin, measured) in spectrum.iter().enumerate().take(LENGTH / 2 + 1) {
        let hz = (bin as f64 * RATE / LENGTH as f64) as f32;
        let reported = response(hz);
        let error = (measured - reported).norm();
        // f32 processing: absolute noise near zeros of the response, relative elsewhere.
        let allowed = 2e-4 + 1e-3 * reported.norm();
        assert!(
            error <= allowed,
            "{name} at {hz} Hz: reported {reported}, measured {measured}"
        );
    }
}

fn check_processor<P: Processor>(name: &str, mut processor: P, amplitude: f32) {
    let reported = |hz: f32| -> Complex64 {
        processor
            .response(hz, RATE)
            .unwrap_or_else(|| panic!("{name} reports no response"))
    };
    // Tabulated up front: processing borrows the processor mutably.
    let table: Vec<Complex64> = (0..=LENGTH / 2)
        .map(|bin| reported((bin as f64 * RATE / LENGTH as f64) as f32))
        .collect();
    let lookup = |hz: f32| table[(f64::from(hz) * LENGTH as f64 / RATE).round() as usize];
    processor.reset();
    assert_response_matches_impulse(name, |x| processor.process_sample(x), lookup, amplitude);
}

#[test]
fn every_filter_reports_the_response_it_measures() {
    let kinds = [
        BiquadKind::LowPass,
        BiquadKind::HighPass,
        BiquadKind::BandPass,
        BiquadKind::Notch,
        BiquadKind::AllPass,
        BiquadKind::Peak { gain_db: 9.0 },
        BiquadKind::LowShelf { gain_db: -6.0 },
        BiquadKind::HighShelf { gain_db: 4.0 },
    ];
    for kind in kinds {
        for q in [0.5, 0.707, 3.0] {
            check_processor(
                &format!("Biquad {kind:?} q {q}"),
                Biquad::new(kind, 1_500.0, q, RATE),
                1.0,
            );
        }
    }
    for kind in [
        FirstOrder::LowPass,
        FirstOrder::HighPass,
        FirstOrder::AllPass,
    ] {
        check_processor(
            &format!("Biquad::first_order {kind:?}"),
            Biquad::first_order(kind, 700.0, RATE),
            1.0,
        );
        check_processor(
            &format!("FirstOrderTpt {kind:?}"),
            FirstOrderTpt::new(kind, 700.0, RATE),
            1.0,
        );
    }
    for design in [
        Design::Butterworth { order: 5 },
        Design::Chebyshev1 {
            order: 4,
            ripple_db: 1.0,
        },
        Design::Chebyshev2 {
            order: 6,
            stopband_db: 60.0,
        },
        Design::Elliptic {
            order: 4,
            ripple_db: 0.5,
            stopband_db: 50.0,
        },
        Design::LinkwitzRiley { order: 4 },
    ] {
        for pass in [Pass::LowPass, Pass::HighPass] {
            check_processor(
                &format!("Cascade {design:?} {pass:?}"),
                Cascade::new(design, pass, 2_000.0, RATE),
                1.0,
            );
        }
    }
    for mode in [
        SvfMode::LowPass,
        SvfMode::BandPass,
        SvfMode::HighPass,
        SvfMode::Notch,
        SvfMode::Peak,
        SvfMode::AllPass,
    ] {
        for (cutoff, q) in [(1_000.0, 0.707), (5_000.0, 4.0), (40.0, 0.5)] {
            check_processor(
                &format!("Svf {mode:?} {cutoff} Hz q {q}"),
                SvfStage {
                    filter: Svf::new(cutoff, q, RATE),
                    mode,
                },
                1.0,
            );
        }
    }
    for mode in [
        LadderMode::LowPass12,
        LadderMode::LowPass24,
        LadderMode::HighPass12,
        LadderMode::HighPass24,
        LadderMode::BandPass12,
        LadderMode::BandPass24,
    ] {
        for resonance in [0.0, 0.5, 0.8] {
            let mut ladder = Ladder::new(mode, 2_000.0, resonance, RATE);
            ladder.set_drive(1.0);
            // Small enough that tanh is linear to well under the tolerance.
            check_processor(&format!("Ladder {mode:?} res {resonance}"), ladder, 1e-4);
        }
    }
    check_processor("DcBlocker", DcBlocker::new(RATE), 1.0);
    let taps = fir::low_pass(
        3_000.0,
        RATE,
        FirLength::Taps {
            taps: 63,
            window: Window::Blackman,
        },
    );
    check_processor("Fir", Fir::new(&taps, 256), 1.0);

    let mut one_pole = OnePole::new(300.0, RATE);
    let reference = one_pole;
    assert_response_matches_impulse(
        "OnePole low-pass",
        |x| one_pole.low_pass(x),
        |hz| reference.low_pass_response(hz, RATE),
        1.0,
    );
    one_pole.reset();
    assert_response_matches_impulse(
        "OnePole high-pass",
        |x| one_pole.high_pass(x),
        |hz| reference.high_pass_response(hz, RATE),
        1.0,
    );
    let reference = LinkwitzRiley::new(800.0, RATE);
    let mut crossover = reference;
    assert_response_matches_impulse(
        "LinkwitzRiley low",
        |x| crossover.split(x).0,
        |hz| reference.response(hz, RATE).0,
        1.0,
    );
    crossover.reset();
    assert_response_matches_impulse(
        "LinkwitzRiley high",
        |x| crossover.split(x).1,
        |hz| reference.response(hz, RATE).1,
        1.0,
    );
    crossover.reset();
    assert_response_matches_impulse(
        "LinkwitzRiley allpass",
        |x| crossover.allpass(x),
        |hz| {
            let (low, high) = reference.response(hz, RATE);
            low + high
        },
        1.0,
    );

    // A chain's response is the product of its stages', bypassed stages count as unity.
    let mut bypassed = Bypassable::new(Biquad::new(BiquadKind::HighPass, 8_000.0, 0.7, RATE));
    bypassed.bypassed = true;
    check_processor(
        "chain",
        (
            Biquad::new(BiquadKind::Peak { gain_db: 6.0 }, 400.0, 1.0, RATE),
            Gain(0.5),
            Bias(0.0),
            SvfStage {
                filter: Svf::new(3_000.0, 0.9, RATE),
                mode: SvfMode::LowPass,
            },
            bypassed,
            (DcBlocker::new(RATE), RampedGain::new(1.5, 0.01, RATE)),
        ),
        1.0,
    );
}

#[test]
fn responses_match_the_closed_forms_at_landmarks() {
    use std::f32::consts::FRAC_1_SQRT_2;
    // -3 dB at the cutoff for the Butterworth SVF and the TPT one-poles, -6 dB per LR band.
    let svf = Svf::new(1_000.0, FRAC_1_SQRT_2, RATE);
    let low = svf.response(SvfMode::LowPass, 1_000.0, RATE);
    assert!((low.norm() - f64::from(FRAC_1_SQRT_2)).abs() < 1e-5);
    assert!((low.arg() + std::f64::consts::FRAC_PI_2).abs() < 1e-5);
    assert!((svf.response(SvfMode::AllPass, 300.0, RATE).norm() - 1.0).abs() < 1e-6);
    let peak = Svf::new(2_000.0, 4.0, RATE).response(SvfMode::BandPass, 2_000.0, RATE);
    assert!((peak.norm() - 4.0).abs() < 1e-3, "band-pass peak gain is q");
    let tpt = FirstOrderTpt::new(FirstOrder::HighPass, 500.0, RATE);
    assert!((tpt.response(500.0, RATE).norm() - f64::from(FRAC_1_SQRT_2)).abs() < 1e-5);
    let (low, high) = LinkwitzRiley::new(1_200.0, RATE).response(1_200.0, RATE);
    assert!((low.norm() - 0.5).abs() < 1e-5 && (high.norm() - 0.5).abs() < 1e-5);
    assert!(
        ((low + high).norm() - 1.0).abs() < 1e-5,
        "LR bands sum flat"
    );
    // The ladder's passband drops with resonance, as the real one does: 1 / (1 + k) at DC.
    let ladder = Ladder::new(LadderMode::LowPass24, 1_000.0, 0.5, RATE);
    assert!((ladder.response(0.0, RATE).norm() - 1.0 / 3.1).abs() < 1e-5);
    assert_eq!(DcBlocker::new(RATE).response(0.0, RATE).norm(), 0.0);
    // Biquad magnitude and phase are the response's norm and argument.
    let biquad = Biquad::new(BiquadKind::LowShelf { gain_db: 6.0 }, 200.0, 0.7, RATE);
    let h = biquad.response(150.0, RATE);
    assert!((h.norm() as f32 - biquad.magnitude(150.0, RATE)).abs() < 1e-7);
    assert!((h.arg() as f32 - biquad.phase(150.0, RATE)).abs() < 1e-7);
}

#[test]
fn chains_report_no_response_through_nonlinear_stages_and_sum_latencies() {
    let taps = vec![0.25_f32; 9];
    let mut chain = (
        Fir::new(&taps, 64),
        Limiter::new(2.0, RATE, 64, false),
        Map(soft_clip::tanh),
    );
    assert_eq!(chain.0.latency(), 4);
    assert_eq!(
        Processor::latency(&chain),
        4 + chain.1.latency(),
        "a chain's latency is its stages' sum"
    );
    assert!(chain.1.latency() > 0);
    assert!(
        chain.response(1_000.0, RATE).is_none(),
        "a waveshaper has none"
    );
    for unit in [
        &Chorus::new(RATE) as &dyn Processor,
        &Phaser::new(RATE),
        &Reverb::new(RATE),
        &Limiter::new(1.0, RATE, 64, false),
    ] {
        assert!(unit.response(1_000.0, RATE).is_none());
    }
    // Bypassing a stage takes its delay out too.
    let mut bypassable = Bypassable::new(Fir::new(&taps, 64));
    assert_eq!(bypassable.latency(), 4);
    bypassable.bypassed = true;
    assert_eq!(bypassable.latency(), 0);
    assert_eq!(
        bypassable.response(5_000.0, RATE),
        Some(Complex64::new(1.0, 0.0))
    );
    chain.reset();
}

/// Renders `input` through `make()` by blocks (uneven chunks) and by samples, then resets
/// the block instance and renders again: all three must match.
fn assert_block_equals_sample_and_reset<P: Processor>(name: &str, make: impl Fn() -> P) {
    let input: Vec<f32> = (0..3_000)
        .map(|n| {
            let n = n as f32;
            0.6 * (n * 0.031).sin() + 0.3 * (n * 0.47).sin() + if n < 1.0 { 1.0 } else { 0.0 }
        })
        .collect();
    let by_blocks = |processor: &mut P| {
        let mut output = input.clone();
        let mut rest = output.as_mut_slice();
        for size in [1, 7, 64, 3, 32, 50, 17].into_iter().cycle() {
            if rest.is_empty() {
                break;
            }
            let (chunk, tail) = rest.split_at_mut(size.min(rest.len()));
            processor.process_block(chunk);
            rest = tail;
        }
        output
    };
    let mut blocked = make();
    let first = by_blocks(&mut blocked);
    let mut sampled = make();
    let per_sample: Vec<f32> = input.iter().map(|&x| sampled.process_sample(x)).collect();
    for (n, (a, b)) in first.iter().zip(&per_sample).enumerate() {
        assert!(
            (a - b).abs() < 1e-5,
            "{name}: sample {n}: block {a}, per sample {b}"
        );
    }
    blocked.reset();
    let again = by_blocks(&mut blocked);
    for (n, (a, b)) in first.iter().zip(&again).enumerate() {
        assert!(
            (a - b).abs() < 1e-6,
            "{name}: sample {n} differs after reset: {a} vs {b}"
        );
    }
}

#[test]
fn every_processor_matches_by_block_and_by_sample_and_resets() {
    assert_block_equals_sample_and_reset("Biquad", || {
        Biquad::new(BiquadKind::Peak { gain_db: 6.0 }, 900.0, 2.0, RATE)
    });
    assert_block_equals_sample_and_reset("Cascade", || {
        Cascade::new(
            Design::Elliptic {
                order: 5,
                ripple_db: 0.5,
                stopband_db: 60.0,
            },
            Pass::LowPass,
            3_000.0,
            RATE,
        )
    });
    for mode in [SvfMode::LowPass, SvfMode::Notch, SvfMode::AllPass] {
        assert_block_equals_sample_and_reset("Svf", || SvfStage {
            filter: Svf::new(1_200.0, 2.0, RATE),
            mode,
        });
    }
    assert_block_equals_sample_and_reset("FirstOrderTpt", || {
        FirstOrderTpt::new(FirstOrder::AllPass, 2_000.0, RATE)
    });
    assert_block_equals_sample_and_reset("Ladder", || {
        Ladder::new(LadderMode::LowPass24, 1_500.0, 0.9, RATE)
    });
    assert_block_equals_sample_and_reset("DcBlocker", || DcBlocker::new(RATE));
    let taps = fir::low_pass(
        5_000.0,
        RATE,
        FirLength::Taps {
            taps: 31,
            window: Window::Hann,
        },
    );
    assert_block_equals_sample_and_reset("Fir", || Fir::new(&taps, 16));
    assert_block_equals_sample_and_reset("Limiter", || Limiter::new(1.5, RATE, 64, true));
    assert_block_equals_sample_and_reset("Chorus", || Chorus::new(RATE));
    assert_block_equals_sample_and_reset("Phaser", || Phaser::new(RATE));
    assert_block_equals_sample_and_reset("Reverb", || Reverb::new(RATE));
    assert_block_equals_sample_and_reset("Gain", || Gain::from_db(-3.0));
    assert_block_equals_sample_and_reset("RampedGain", || RampedGain::new(0.5, 0.01, RATE));
    assert_block_equals_sample_and_reset("Bias", || Bias(0.1));
    assert_block_equals_sample_and_reset("chain", || {
        (
            Gain::from_db(6.0),
            Map(soft_clip::tanh),
            Bypassable::new(DcBlocker::new(RATE)),
            Biquad::new(BiquadKind::LowPass, 6_000.0, 0.7, RATE),
        )
    });
}
