use super::{LogRamp, ParamSmoother, Ramp, Smoother};

#[test]
fn nan_targets_and_times_are_ignored() {
    let mut smoother = Smoother::new(1.0);
    smoother.set_time(f32::NAN, 48_000.0);
    smoother.set_target(f32::NAN);
    smoother.reset(f32::INFINITY);
    assert_eq!(smoother.next_value(), 1.0);
    smoother.set_time(20.0, f64::NAN);
    smoother.set_target(0.5);
    assert_eq!(
        smoother.next_value(),
        0.5,
        "no smoothing without a valid rate"
    );
}

#[test]
// Millions of samples of plain arithmetic: too slow for CI's Miri job.
#[cfg_attr(miri, ignore)]
fn long_times_and_high_rates_still_arrive() {
    // (time ms, sample rate, log): cases that stall short of the target in f32.
    for (ms, rate, log) in [
        (20.0, 192_000.0, false),
        (70.0, 48_000.0, false),
        (1_000.0, 48_000.0, false),
        (5_000.0, 192_000.0, false),
        (1_000.0, 48_000.0, true),
        (5_000.0, 192_000.0, true),
    ] {
        let (from, to) = if log { (100.0, 1_000.0) } else { (0.0, 1.0) };
        let mut smoother = if log {
            Smoother::logarithmic(from)
        } else {
            Smoother::new(from)
        };
        smoother.set_time(ms, rate);
        smoother.set_target(to);
        let tau = (f64::from(ms) * 0.001 * rate) as usize;
        // One time constant: 63% of the way (in the log domain for log smoothers).
        for _ in 0..tau {
            smoother.next_value();
        }
        let fraction = if log {
            (smoother.current() / from).ln() / (to / from).ln()
        } else {
            smoother.current()
        };
        assert!(
            (fraction - 0.632).abs() < 0.002,
            "{ms} ms at {rate}: {fraction} after 1 tau"
        );
        // Lands exactly on the target within ~20 time constants.
        for _ in 0..tau * 20 {
            smoother.next_value();
        }
        assert!(
            smoother.is_settled(),
            "{ms} ms at {rate} (log {log}) didn't settle"
        );
        assert_eq!(smoother.current(), to);
    }
}

#[test]
fn settled_values_are_the_exact_target() {
    let mut log = Smoother::logarithmic(440.0);
    log.set_time(5.0, 48_000.0);
    log.set_target(880.0);
    let mut out = [0.0; 4096];
    log.fill(&mut out);
    assert!(log.is_settled());
    // Exactly the target once settled, not exp(ln(880)) a few ULPs off.
    assert_eq!(*out.last().unwrap(), 880.0);
    assert_eq!(log.next_value(), 880.0);
    assert_eq!(log.current(), 880.0);
    assert!(out.windows(2).all(|pair| pair[1] >= pair[0]), "monotonic");
    // fill and next_value agree sample for sample.
    let mut a = Smoother::new(0.0);
    let mut b = Smoother::new(0.0);
    a.set_time(1.0, 48_000.0);
    b.set_time(1.0, 48_000.0);
    a.set_target(1.0);
    b.set_target(1.0);
    let mut filled = [0.0; 1024];
    a.fill(&mut filled);
    for value in filled {
        assert_eq!(value, b.next_value());
    }
}

#[test]
// Millions of samples of plain arithmetic: too slow for CI's Miri job.
#[cfg_attr(miri, ignore)]
fn fill_follows_next_value_in_any_block_split() {
    // (time ms, rate, from, to, log). fill is closed form (log: exact points joined by
    // chords), next_value the per-sample recurrence; they agree within the 1e-4 the
    // smoother snaps at, settle within a sample of each other, and stay monotonic.
    for (ms, rate, from, to, log) in [
        (10.0, 48_000.0, 0.0, 1.0, false),
        (1.0, 48_000.0, -60.0, 12.0, false),
        (20.0, 192_000.0, 1.0, -1.0, false),
        (10.0, 48_000.0, 100.0, 10_000.0, true),
        (0.5, 44_100.0, 20.0, 20_000.0, true),
        (50.0, 96_000.0, 8_000.0, 30.0, true),
    ] {
        let make = || {
            let mut smoother = if log {
                Smoother::logarithmic(from)
            } else {
                Smoother::new(from)
            };
            smoother.set_time(ms, rate);
            smoother.set_target(to);
            smoother
        };
        let (mut filled, mut stepped) = (make(), make());
        let mut out = Vec::new();
        for size in [1, 7, 32, 3, 64, 512, 5].into_iter().cycle().take(1_000) {
            let mut block = vec![0.0; size];
            filled.fill(&mut block);
            out.extend_from_slice(&block);
        }
        let reference: Vec<f32> = (0..out.len()).map(|_| stepped.next_value()).collect();
        let scale = |value: f32| {
            if log {
                value.abs()
            } else {
                1.0_f32.max(to.abs())
            }
        };
        for (index, (&got, &want)) in out.iter().zip(&reference).enumerate() {
            assert!(
                (got - want).abs() <= 1.1e-4 * scale(want),
                "{ms} ms {from}->{to}: sample {index}: {got} vs {want}"
            );
        }
        let monotonic = out.windows(2).all(|pair| {
            if to > from {
                pair[1] >= pair[0]
            } else {
                pair[1] <= pair[0]
            }
        });
        assert!(monotonic, "{ms} ms {from}->{to} not monotonic");
        assert!(filled.is_settled() && stepped.is_settled());
        assert_eq!(*out.last().unwrap(), to);
    }
}

#[test]
fn approaches_target_and_settles() {
    let mut smoother = Smoother::new(0.0);
    smoother.set_time(10.0, 48_000.0);
    smoother.set_target(1.0);
    let after_10ms = (0..480).map(|_| smoother.next_value()).last().unwrap();
    assert!((after_10ms - 0.632).abs() < 0.01, "{after_10ms}");
    for _ in 0..48_000 {
        smoother.next_value();
    }
    assert!(smoother.is_settled());
}

#[test]
fn logarithmic_moves_evenly_in_octaves() {
    // From 100 Hz to 10 kHz the half-way point is 1 kHz, not ~5 kHz.
    let mut smoother = Smoother::logarithmic(100.0);
    smoother.set_time(10.0, 48_000.0);
    smoother.set_target(10_000.0);
    let mut value = 0.0;
    // One time constant covers ~63 %, so the value passes the geometric middle early.
    for _ in 0..333 {
        value = smoother.next_value();
    }
    assert!(value > 900.0 && value < 2_000.0, "{value}");
    for _ in 0..48_000 {
        value = smoother.next_value();
    }
    assert!((value - 10_000.0).abs() < 10.0, "{value}");
    assert!(smoother.is_settled());
    smoother.reset(0.0);
    assert!(smoother.current() > 0.0 && smoother.current().is_finite());
}

#[test]
fn zero_time_jumps() {
    let mut smoother = Smoother::new(0.0);
    smoother.set_time(0.0, 48_000.0);
    smoother.set_target(0.5);
    assert_eq!(smoother.next_value(), 0.5);
}

#[test]
fn ramp_lands_on_the_target_in_exactly_its_length() {
    let mut ramp = Ramp::new(0.0);
    ramp.set_time(1.0, 4000.0); // 4 samples
    ramp.set_target(1.0);
    let values: Vec<f32> = (0..6).map(|_| ramp.next_value()).collect();
    assert_eq!(values, [0.25, 0.5, 0.75, 1.0, 1.0, 1.0]);
    assert!(ramp.is_settled());
    // Same target again: no restart. A new one mid-ramp starts from where it is.
    ramp.set_target(1.0);
    assert!(ramp.is_settled());
    ramp.set_target(0.0);
    ramp.next_value();
    ramp.next_value();
    ramp.set_target(1.0);
    assert_eq!(ramp.remaining(), 4);
    let mut out = [0.0; 4];
    ramp.fill(&mut out);
    assert_eq!(out[3], 1.0);
    // No time: jumps.
    ramp.set_time(0.0, 48_000.0);
    ramp.set_target(0.3);
    assert_eq!(ramp.next_value(), 0.3);
}

#[test]
fn multiplicative_ramps_move_in_equal_ratios_and_land_exactly() {
    let mut ramp = Ramp::multiplicative(100.0);
    ramp.set_length(4);
    ramp.set_target(1600.0);
    let values: Vec<f32> = (0..5).map(|_| ramp.next_value()).collect();
    // ×2 per sample: 200, 400, 800, then exactly the target.
    for (value, expected) in values.iter().zip([200.0, 400.0, 800.0, 1600.0, 1600.0]) {
        assert!((value - expected).abs() < 1e-3, "{values:?}");
    }
    assert_eq!(values[3], 1600.0);
    // Zero and negative targets are floored, never NaN.
    ramp.set_target(0.0);
    let mut out = [0.0; 8];
    ramp.fill(&mut out);
    assert!(out.iter().all(|value| value.is_finite() && *value > 0.0));
}

#[test]
fn ramps_skip_and_apply_gain_like_stepping() {
    for multiplicative in [false, true] {
        let make = || {
            let mut ramp = if multiplicative {
                Ramp::multiplicative(0.25)
            } else {
                Ramp::new(0.25)
            };
            ramp.set_length(64);
            ramp.set_target(1.0);
            ramp
        };
        let (mut stepped, mut skipped) = (make(), make());
        for _ in 0..10 {
            stepped.next_value();
        }
        assert!((skipped.skip(10) - stepped.current()).abs() < 1e-5);
        assert_eq!(skipped.remaining(), 54);
        assert_eq!(skipped.skip(1000), 1.0);
        assert!(skipped.is_settled());
        let (mut gain, mut reference) = (make(), make());
        let mut samples = [2.0_f32; 80];
        gain.apply_gain(&mut samples);
        for sample in samples {
            assert!((sample - 2.0 * reference.next_value()).abs() < 1e-6);
        }
        assert_eq!(samples[79], 2.0);
    }
}

#[test]
fn log_ramps_bend_the_way_they_are_asked_and_land_exactly() {
    // An increasing rate starts shallow, a decreasing one steep.
    for (rate_increases, below_half) in [(true, true), (false, false)] {
        let mut ramp = LogRamp::new(0.0);
        ramp.set_curve(-40.0, rate_increases);
        ramp.set_time(1.0, 1000.0); // 1 sample: too short to bend
        ramp.set_time(100.0, 1000.0); // 100 samples
        ramp.set_target(1.0);
        let values: Vec<f32> = (0..100).map(|_| ramp.next_value()).collect();
        assert_eq!(values[99], 1.0);
        assert!(ramp.is_settled());
        assert!(
            values.windows(2).all(|pair| pair[1] >= pair[0]),
            "monotonic"
        );
        let half = values[49];
        assert_eq!(half < 0.5, below_half, "{rate_increases}: {half}");
        // The midpoint sits near -40 dB of the step (or its mirror).
        let expected = if rate_increases { 0.01 } else { 0.99 };
        assert!((half - expected).abs() < 0.01, "{half}");
    }
    let (mut a, mut b) = (LogRamp::new(1.0), LogRamp::new(1.0));
    for ramp in [&mut a, &mut b] {
        ramp.set_time(10.0, 4800.0);
        ramp.set_target(0.0);
    }
    for _ in 0..20 {
        a.next_value();
    }
    assert!((b.skip(20) - a.current()).abs() < 1e-6);
    let mut samples = [1.0_f32; 64];
    b.apply_gain(&mut samples);
    assert_eq!(samples[63], 0.0);
    let mut jump = LogRamp::new(0.5);
    jump.set_target(f32::NAN);
    jump.set_target(0.7);
    assert_eq!(jump.next_value(), 0.7, "no time: jumps");
}

#[test]
fn param_smoothers_follow_the_declared_style() {
    use crate::{ParamKind, ParamSpec, Smoothing};
    let spec = ParamSpec {
        smoothing_ms: 1.0,
        smoothing: Smoothing::Linear,
        ..ParamSpec::new("level", ParamKind::Float, 0.0, 1.0, 0.0)
    };
    // 1 ms at 4 kHz: a linear ramp of exactly 4 samples.
    let mut linear = ParamSmoother::for_param(&spec, 0.0, 4000.0);
    linear.set_target(1.0);
    let mut out = [0.0; 5];
    linear.fill(&mut out);
    assert_eq!(out, [0.25, 0.5, 0.75, 1.0, 1.0]);
    assert!(linear.is_settled());
    let geometric = ParamSpec {
        smoothing: Smoothing::Multiplicative,
        min: 0.5,
        max: 8.0,
        ..spec
    };
    let mut multiplicative = ParamSmoother::for_param(&geometric, 0.5, 4000.0);
    multiplicative.set_target(8.0);
    assert!((multiplicative.next_value() - 1.0).abs() < 1e-5);
    let exponential = ParamSpec {
        smoothing: Smoothing::Exponential,
        ..spec
    };
    let mut one_pole = ParamSmoother::for_param(&exponential, 0.0, 4000.0);
    one_pole.set_target(1.0);
    let first = one_pole.next_value();
    assert!(first > 0.2 && first < 0.25, "one-pole, not a ramp: {first}");
    one_pole.reset(0.3);
    assert_eq!(one_pole.current(), 0.3);
}

#[test]
fn snapping_to_the_target_ends_a_move_at_the_value_it_was_heading_for() {
    let mut smoother = Smoother::new(0.0);
    smoother.set_time(20.0, 48_000.0);
    smoother.set_target(1.0);
    smoother.next_value();
    assert!(smoother.current() < 0.5 && smoother.target() == 1.0);
    smoother.snap_to_target();
    assert!(smoother.is_settled());
    assert_eq!((smoother.current(), smoother.next_value()), (1.0, 1.0));

    let mut log = Smoother::logarithmic(100.0);
    log.set_time(20.0, 48_000.0);
    log.set_target(1000.0);
    log.next_value();
    assert_eq!(log.target(), 1000.0);
    log.snap_to_target();
    assert_eq!(log.current(), 1000.0);

    let mut ramp = Ramp::new(0.0);
    ramp.set_length(8);
    ramp.set_target(2.0);
    ramp.next_value();
    ramp.snap_to_target();
    assert!(ramp.is_settled());
    assert_eq!((ramp.current(), ramp.next_value()), (2.0, 2.0));

    let mut log_ramp = LogRamp::new(0.0);
    log_ramp.set_time(10.0, 48_000.0);
    log_ramp.set_target(1.0);
    log_ramp.next_value();
    log_ramp.snap_to_target();
    assert!(log_ramp.is_settled());
    assert_eq!(log_ramp.current(), 1.0);
}

#[test]
fn every_ramp_takes_the_nearest_whole_number_of_samples_and_at_least_one() {
    // 2.6 samples, and 0.2 of one: a positive time always ramps.
    for (ms, samples) in [(2.6, 3), (0.2, 1)] {
        let mut ramp = Ramp::new(0.0);
        ramp.set_time(ms, 1000.0);
        ramp.set_target(1.0);
        let mut log_ramp = LogRamp::new(0.0);
        log_ramp.set_time(ms, 1000.0);
        log_ramp.set_target(1.0);
        assert_eq!(ramp.remaining(), samples, "ramp, {ms} ms");
        let mut steps = 0;
        while !log_ramp.is_settled() {
            log_ramp.next_value();
            steps += 1;
        }
        assert_eq!(steps, samples, "log ramp, {ms} ms");
    }
}
