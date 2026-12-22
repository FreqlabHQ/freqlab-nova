use super::*;

#[test]
fn a_non_finite_gain_leaves_a_biquad_as_it_was() {
    for kind in [
        BiquadKind::Peak { gain_db: f32::NAN },
        BiquadKind::LowShelf {
            gain_db: f32::INFINITY,
        },
        BiquadKind::HighShelf {
            gain_db: f32::NEG_INFINITY,
        },
    ] {
        let mut biquad = Biquad::new(BiquadKind::Peak { gain_db: 6.0 }, 1_000.0, 1.0, 48_000.0);
        let before = biquad.coefficients();
        biquad.set(kind, 1_000.0, 1.0, 48_000.0);
        assert_eq!(biquad.coefficients(), before);
        assert!(biquad.process_sample(0.5).is_finite());
    }
    // Huge finite gains are limited rather than overflowing.
    let mut loud = Biquad::new(BiquadKind::Peak { gain_db: 1.0e6 }, 1_000.0, 1.0, 48_000.0);
    assert!(loud.process_sample(0.5).is_finite());
}

#[test]
fn first_order_shapes_and_phase_responses() {
    use std::f32::consts::{FRAC_1_SQRT_2, FRAC_PI_2, PI};
    let rate = 48_000.0;
    let low = Biquad::first_order(FirstOrder::LowPass, 1_000.0, rate);
    let high = Biquad::first_order(FirstOrder::HighPass, 1_000.0, rate);
    let all = Biquad::first_order(FirstOrder::AllPass, 1_000.0, rate);
    // -3 dB at the cutoff (prewarped), unity in the passband, nothing at the far end.
    assert!((low.magnitude(1_000.0, rate) - FRAC_1_SQRT_2).abs() < 1e-5);
    assert!((high.magnitude(1_000.0, rate) - FRAC_1_SQRT_2).abs() < 1e-5);
    assert!((low.magnitude(1.0, rate) - 1.0).abs() < 1e-4);
    assert!(low.magnitude(23_999.0, rate) < 1e-3);
    assert!(high.magnitude(1.0, rate) < 1e-3);
    // 6 dB per octave well above the cutoff.
    let octave = crate::level::gain_to_db(low.magnitude(8_000.0, rate))
        - crate::level::gain_to_db(low.magnitude(4_000.0, rate));
    assert!((octave + 6.0).abs() < 0.6, "{octave} dB per octave");
    // Low- and high-pass sum to the input... in magnitude-squared (power complementary).
    for f in [100.0, 1_000.0, 5_000.0] {
        let sum = low.magnitude(f, rate).powi(2) + high.magnitude(f, rate).powi(2);
        assert!((sum - 1.0).abs() < 1e-4, "{f} Hz: {sum}");
    }
    // The all-pass: flat, -90° at its frequency; the first-order low-pass is -45° there.
    for f in [50.0, 1_000.0, 15_000.0] {
        assert!((all.magnitude(f, rate) - 1.0).abs() < 1e-5);
    }
    assert!((all.phase(1_000.0, rate) + FRAC_PI_2).abs() < 1e-4);
    assert!((low.phase(1_000.0, rate) + PI / 4.0).abs() < 1e-4);
    // RBJ biquads: -90° for the low-pass and -180° (wrapped) for the all-pass at f0.
    let biquad_low = Biquad::new(BiquadKind::LowPass, 2_000.0, 0.707, rate);
    assert!((biquad_low.phase(2_000.0, rate) + FRAC_PI_2).abs() < 1e-3);
    let biquad_all = Biquad::new(BiquadKind::AllPass, 2_000.0, 0.707, rate);
    assert!((biquad_all.phase(2_000.0, rate).abs() - PI).abs() < 1e-3);
    // A cascade's phase is its sections' sum, wrapped.
    let cascade = crate::Cascade::new(
        crate::Design::Butterworth { order: 4 },
        crate::Pass::LowPass,
        1_000.0,
        rate,
    );
    let sum: f64 = cascade
        .sections()
        .iter()
        .map(|section| section.phase(3_000.0, rate) as f64)
        .sum();
    assert!((cascade.phase(3_000.0, rate) as f64 - wrap_phase(sum)).abs() < 1e-5);
}

#[test]
fn log_frequencies_cover_the_range_evenly() {
    let points: Vec<f32> = crate::log_frequencies(4, 20.0, 20_000.0).collect();
    assert_eq!(points.len(), 4);
    for (point, expected) in points.iter().zip([20.0, 200.0, 2_000.0, 20_000.0]) {
        assert!((point / expected - 1.0).abs() < 1e-4, "{point}");
    }
    assert_eq!(crate::log_frequencies(0, 20.0, 20_000.0).count(), 0);
    assert_eq!(crate::log_frequencies(1, 20.0, 20_000.0).next(), Some(20.0));
    // Linear-phase FIR: phase is -w (n - 1) / 2 where the response is positive.
    let taps = crate::fir::low_pass(
        4_000.0,
        48_000.0,
        crate::FirLength::Taps {
            taps: 9,
            window: crate::Window::Hann,
        },
    );
    let w = std::f32::consts::TAU * 500.0 / 48_000.0;
    assert!((crate::fir::phase(&taps, 500.0, 48_000.0) + 4.0 * w).abs() < 1e-4);
}

const SR: f64 = 48_000.0;

/// Steady-state gain of `process` on a sine at `frequency`.
fn gain_at(mut process: impl FnMut(f32) -> f32, frequency: f32) -> f32 {
    let mut peak = 0.0_f32;
    for n in 0..48_000 {
        let y = process((std::f32::consts::TAU * frequency * n as f32 / SR as f32).sin());
        if n > 24_000 {
            peak = peak.max(y.abs());
        }
    }
    peak
}

#[test]
fn biquad_low_cutoffs_at_high_rates_keep_their_response() {
    // (cutoff, rate): with f32 coefficients and state, 20 Hz at 192 kHz gets +1.2 dB of
    // DC gain and 5 Hz outputs silence.
    for (cutoff, rate) in [(20.0, 192_000.0), (5.0, 192_000.0), (10.0, 48_000.0)] {
        let mut low = Biquad::new(
            BiquadKind::LowPass,
            cutoff,
            std::f32::consts::FRAC_1_SQRT_2,
            rate,
        );
        let mut last = 0.0;
        for _ in 0..(rate as usize * 2) {
            last = low.process_sample(1.0);
        }
        assert!(
            (last - 1.0).abs() < 1e-4,
            "{cutoff} Hz at {rate}: DC gain {last}"
        );
        let at_cutoff = low.magnitude(cutoff, rate);
        assert!(
            (at_cutoff - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-3,
            "{cutoff} Hz: {at_cutoff} at cutoff"
        );
        let mut high = Biquad::new(
            BiquadKind::HighPass,
            cutoff,
            std::f32::consts::FRAC_1_SQRT_2,
            rate,
        );
        for _ in 0..(rate as usize * 2) {
            last = high.process_sample(1.0);
        }
        assert!(last.abs() < 1e-4, "{cutoff} Hz high-pass leaks DC: {last}");
    }
    // A degenerate sample rate leaves the filter alone instead of panicking.
    let mut filter = Biquad::default();
    filter.set(BiquadKind::LowPass, 1_000.0, 0.7, 0.0);
    filter.set(BiquadKind::LowPass, 1_000.0, 0.7, f64::NAN);
    assert_eq!(filter.process_sample(0.5), 0.5);
}

#[test]
fn biquad_lowpass_passes_lows_and_cuts_highs() {
    let mut filter = Biquad::new(BiquadKind::LowPass, 1_000.0, 0.707, SR);
    assert!((gain_at(|x| filter.process_sample(x), 100.0) - 1.0).abs() < 0.02);
    filter.reset();
    assert!(gain_at(|x| filter.process_sample(x), 10_000.0) < 0.02);
    // The response function matches: -3 dB at the cutoff.
    assert!((filter.magnitude(1_000.0, SR) - 0.707).abs() < 0.01);
}

#[test]
fn biquad_peak_and_shelves_hit_their_gain() {
    let filter = Biquad::new(BiquadKind::Peak { gain_db: 6.0 }, 2_000.0, 1.0, SR);
    assert!((filter.magnitude(2_000.0, SR) - 1.995).abs() < 0.01);
    let low = Biquad::new(BiquadKind::LowShelf { gain_db: -12.0 }, 200.0, 0.707, SR);
    assert!((low.magnitude(20.0, SR) - 0.251).abs() < 0.02);
    assert!((low.magnitude(10_000.0, SR) - 1.0).abs() < 0.02);
    let high = Biquad::new(BiquadKind::HighShelf { gain_db: 6.0 }, 4_000.0, 0.707, SR);
    assert!((high.magnitude(20_000.0, SR) - 1.995).abs() < 0.05);
}

#[test]
fn svf_modes_and_modulation_stay_stable() {
    let mut filter = Svf::new(1_000.0, 0.707, SR);
    assert!(gain_at(|x| filter.process_sample(x, SvfMode::LowPass), 10_000.0) < 0.03);
    filter.reset();
    assert!(gain_at(|x| filter.process_sample(x, SvfMode::HighPass), 100.0) < 0.03);
    // Sweeping the cutoff every sample at high resonance never blows up.
    let mut filter = Svf::new(100.0, 20.0, SR);
    for n in 0..96_000 {
        let cutoff = 50.0 + 20_000.0 * (0.5 + 0.5 * (n as f32 * 0.001).sin());
        filter.set(cutoff, 20.0, SR);
        let y = filter.process_sample(if n % 100 == 0 { 1.0 } else { 0.0 }, SvfMode::LowPass);
        assert!(y.is_finite() && y.abs() < 100.0);
    }
}

#[test]
fn one_pole_and_dc_blocker() {
    let mut filter = OnePole::new(1_000.0, SR);
    assert!(gain_at(|x| filter.low_pass(x), 20_000.0) < 0.1);
    let mut blocker = DcBlocker::new(SR);
    let mut y = 0.0;
    for _ in 0..48_000 {
        y = blocker.process_sample(1.0);
    }
    assert!(y.abs() < 0.01, "DC removed: {y}");
}

#[test]
fn ladder_modes_have_the_right_shape() {
    let quiet = |mut filter: Ladder, f: f32| gain_at(|x| filter.process_sample(0.1 * x), f) * 10.0;
    let lp = Ladder::new(LadderMode::LowPass24, 1_000.0, 0.0, SR);
    assert!((quiet(lp, 50.0) - 1.0).abs() < 0.02);
    assert!(quiet(lp, 8_000.0) < 0.001, "24 dB/octave");
    let lp12 = Ladder::new(LadderMode::LowPass12, 1_000.0, 0.0, SR);
    assert!(quiet(lp12, 8_000.0) > 0.005 && quiet(lp12, 8_000.0) < 0.03);
    let hp = Ladder::new(LadderMode::HighPass24, 1_000.0, 0.0, SR);
    assert!(quiet(hp, 100.0) < 0.001);
    assert!((quiet(hp, 15_000.0) - 1.0).abs() < 0.05);
    let bp = Ladder::new(LadderMode::BandPass12, 1_000.0, 0.0, SR);
    assert!(quiet(bp, 1_000.0) > 5.0 * quiet(bp, 100.0));
    assert!(quiet(bp, 1_000.0) > 5.0 * quiet(bp, 10_000.0));
    // Resonance peaks at the cutoff.
    let resonant = Ladder::new(LadderMode::LowPass24, 1_000.0, 0.8, SR);
    assert!(quiet(resonant, 1_000.0) > 2.0 * quiet(resonant, 50.0));
}

#[test]
fn ladder_self_oscillates_at_the_cutoff_with_a_bounded_level() {
    let mut filter = Ladder::new(LadderMode::LowPass24, 1_000.0, 1.0, SR);
    let mut crossings = 0;
    let mut previous = 0.0;
    let mut peak = 0.0_f32;
    for n in 0..96_000 {
        let y = filter.process_sample(if n == 0 { 0.1 } else { 0.0 });
        if n >= 48_000 {
            peak = peak.max(y.abs());
            if previous < 0.0 && y >= 0.0 {
                crossings += 1;
            }
        }
        previous = y;
    }
    assert!(peak > 0.1 && peak < 3.0, "oscillation level {peak}");
    assert!((crossings as f32 - 1_000.0).abs() < 50.0, "{crossings} Hz");
}

#[test]
fn ladder_stays_stable_under_per_sample_modulation() {
    for mode in [
        LadderMode::LowPass24,
        LadderMode::HighPass12,
        LadderMode::BandPass24,
    ] {
        let mut filter = Ladder::new(mode, 100.0, 1.0, SR);
        filter.set_drive(2.0);
        for n in 0..96_000 {
            let cutoff = 20.0 + 22_000.0 * (0.5 + 0.5 * (n as f32 * 0.003).sin());
            filter.set_cutoff(cutoff, SR);
            let x = if n % 97 < 3 { 1.0 } else { -0.3 };
            let y = filter.process_sample(x);
            assert!(y.is_finite() && y.abs() < 20.0, "{mode:?} at {n}: {y}");
        }
    }
}

#[test]
fn linkwitz_riley_bands_sum_flat() {
    use realfft::RealFftPlanner;
    let mut crossover = LinkwitzRiley::new(1_000.0, SR);
    let size = 1 << 15;
    let mut sum: Vec<f32> = (0..size)
        .map(|n| {
            let (low, high) = crossover.split(if n == 0 { 1.0 } else { 0.0 });
            low + high
        })
        .collect();
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(size);
    let mut spectrum = fft.make_output_vec();
    fft.process(&mut sum, &mut spectrum).unwrap();
    let worst = spectrum
        .iter()
        .map(|bin| (20.0 * bin.norm().log10()).abs())
        .fold(0.0, f32::max);
    assert!(worst < 0.01, "sum deviates {worst} dB");
    // Each band is -6 dB at the crossover.
    crossover.reset();
    let low = gain_at(|x| crossover.split(x).0, 1_000.0);
    crossover.reset();
    let high = gain_at(|x| crossover.split(x).1, 1_000.0);
    assert!(
        (low - 0.5).abs() < 0.01 && (high - 0.5).abs() < 0.01,
        "{low} {high}"
    );
    crossover.reset();
    assert!(gain_at(|x| crossover.split(x).0, 10_000.0) < 0.001);
}

/// A decaying tail through `process_block` in 64-sample blocks: no output is ever a
/// subnormal float, because the state is snapped to zero first.
fn tail_stays_out_of_the_subnormal_range(mut process_block: impl FnMut(&mut [f32])) {
    let mut block = [0.0_f32; 64];
    block[0] = 1.0;
    for _ in 0..4_000 {
        process_block(&mut block);
        assert!(block.iter().all(|y| !y.is_subnormal()), "{block:?}");
        block = [0.0; 64];
    }
    process_block(&mut block);
    assert_eq!(block, [0.0; 64], "the tail ends in exact silence");
}

#[test]
fn block_processing_snaps_every_filter_s_state_before_it_goes_subnormal() {
    use crate::chain::Processor;
    let rate = 48_000.0;
    let mut ladder = Ladder::new(LadderMode::LowPass24, 100.0, 0.0, rate);
    tail_stays_out_of_the_subnormal_range(|block| ladder.process_block(block));
    let mut ladder = Ladder::new(LadderMode::HighPass12, 100.0, 0.0, rate);
    tail_stays_out_of_the_subnormal_range(|block| Processor::process_block(&mut ladder, block));
    let mut dc = DcBlocker::new(rate);
    tail_stays_out_of_the_subnormal_range(|block| dc.process_block(block));
    let mut dc = DcBlocker::new(rate);
    tail_stays_out_of_the_subnormal_range(|block| Processor::process_block(&mut dc, block));
    let mut svf = Svf::new(100.0, 0.7, rate);
    tail_stays_out_of_the_subnormal_range(|block| svf.process_block(block, SvfMode::LowPass));
    let mut tpt = FirstOrderTpt::new(FirstOrder::LowPass, 100.0, rate);
    tail_stays_out_of_the_subnormal_range(|block| tpt.process_block(block));
    // Per-sample users snap once per block themselves.
    let mut crossover = LinkwitzRiley::new(100.0, rate);
    tail_stays_out_of_the_subnormal_range(|block| {
        for sample in block.iter_mut() {
            *sample = crossover.split(*sample).0;
        }
        crossover.snap_to_zero();
    });
    let mut one_pole = OnePole::new(20.0, rate);
    tail_stays_out_of_the_subnormal_range(|block| {
        for sample in block.iter_mut() {
            *sample = one_pole.low_pass(*sample);
        }
        one_pole.snap_to_zero();
    });
}

#[test]
fn a_nan_cutoff_reads_as_the_top_of_the_range_in_every_filter() {
    let rate = 48_000.0;
    let mut svf = Svf::new(1_000.0, 0.7, rate);
    svf.set(f32::NAN, 0.7, rate);
    let mut ladder = Ladder::new(LadderMode::LowPass24, 1_000.0, 0.2, rate);
    ladder.set_cutoff(f32::NAN, rate);
    let mut tpt = FirstOrderTpt::new(FirstOrder::LowPass, 1_000.0, rate);
    tpt.set(f32::NAN, rate);
    let mut crossover = LinkwitzRiley::new(1_000.0, rate);
    crossover.set(f32::NAN, rate);
    let mut biquad = Biquad::new(BiquadKind::LowPass, f32::NAN, 0.7, rate);
    let mut first_order = Biquad::first_order(FirstOrder::LowPass, f32::NAN, rate);
    for n in 0..256 {
        let x = if n % 2 == 0 { 0.5 } else { -0.25 };
        let (low, high) = crossover.split(x);
        for (name, y) in [
            ("svf", svf.process_sample(x, SvfMode::LowPass)),
            ("ladder", ladder.process_sample(x)),
            ("tpt", tpt.process_sample(x)),
            ("crossover low", low),
            ("crossover high", high),
            ("biquad", biquad.process_sample(x)),
            ("first order", first_order.process_sample(x)),
        ] {
            assert!(y.is_finite(), "{name} at {n}: {y}");
        }
    }
    // The same coefficients as asking for the top outright.
    let mut top = Svf::new(1_000.0, 0.7, rate);
    top.set(f32::INFINITY, 0.7, rate);
    assert_eq!(svf.coefficients(), top.coefficients());
}

#[test]
fn a_sample_rate_just_above_the_floor_designs_instead_of_panicking() {
    // Between 2 and 2.04 Hz the top of the cutoff range (0.49 × the rate) is below its
    // 1 Hz bottom.
    for rate in [2.000_001, 2.01, 2.04, 2.05, 3.0] {
        let mut svf = Svf::new(1_000.0, 0.7, rate);
        let mut ladder = Ladder::new(LadderMode::LowPass24, 1_000.0, 0.2, rate);
        let mut tpt = FirstOrderTpt::new(FirstOrder::LowPass, 1_000.0, rate);
        let mut biquad = Biquad::new(BiquadKind::LowPass, 1_000.0, 0.7, rate);
        for _ in 0..16 {
            assert!(svf.process_sample(0.5, SvfMode::LowPass).is_finite());
            assert!(ladder.process_sample(0.5).is_finite());
            assert!(tpt.process_sample(0.5).is_finite());
            assert!(biquad.process_sample(0.5).is_finite());
        }
    }
}
