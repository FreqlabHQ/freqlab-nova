//! The conventions `nova_dsp`'s crate documentation states, checked across the types
//! they cover.

use nova_dsp::chain::Processor;
use nova_dsp::design::{Design, Pass};
use nova_dsp::simd::F32x4;
use nova_dsp::*;

const RATE: f64 = 48_000.0;

fn noise(len: usize) -> Vec<f32> {
    let mut noise = Noise::new(7);
    (0..len).map(|_| noise.next_sample() * 0.5).collect()
}

/// `process` over a fixed input.
fn run(mut process: impl FnMut(f32) -> f32) -> Vec<f32> {
    noise(512).into_iter().map(&mut process).collect()
}

#[test]
fn constructors_take_an_unusable_sample_rate_as_48_khz() {
    for bad in [0.0, -44_100.0, f64::NAN, f64::INFINITY] {
        let butterworth = Design::Butterworth { order: 4 };
        let pairs: [(&str, Vec<f32>, Vec<f32>); 9] = [
            ("Biquad", biquad(bad), biquad(RATE)),
            ("Svf", svf(bad), svf(RATE)),
            ("Svf4", svf4(bad), svf4(RATE)),
            ("OnePole", one_pole(bad), one_pole(RATE)),
            ("Ladder", ladder(bad), ladder(RATE)),
            ("FirstOrderTpt", tpt(bad), tpt(RATE)),
            ("LinkwitzRiley", crossover(bad), crossover(RATE)),
            (
                "Cascade",
                cascade(butterworth, bad),
                cascade(butterworth, RATE),
            ),
            ("Reverb", reverb(bad), reverb(RATE)),
        ];
        for (name, at_bad_rate, at_48k) in pairs {
            assert_eq!(at_bad_rate, at_48k, "{name} built at {bad}");
            assert!(at_48k.iter().any(|y| *y != 0.0), "{name} passes signal");
        }
    }
}

fn biquad(rate: f64) -> Vec<f32> {
    let mut filter = Biquad::new(BiquadKind::LowPass, 1_000.0, 0.7, rate);
    run(|x| filter.process_sample(x))
}

fn svf(rate: f64) -> Vec<f32> {
    let mut filter = Svf::new(1_000.0, 0.7, rate);
    run(|x| filter.process_sample(x, SvfMode::LowPass))
}

fn svf4(rate: f64) -> Vec<f32> {
    let mut filter = Svf4::new(1_000.0, 0.7, rate);
    run(|x| filter.process_sample(F32x4::splat(x), SvfMode::LowPass).0[3])
}

fn one_pole(rate: f64) -> Vec<f32> {
    let mut filter = OnePole::new(1_000.0, rate);
    run(|x| filter.low_pass(x))
}

fn ladder(rate: f64) -> Vec<f32> {
    let mut filter = Ladder::new(LadderMode::LowPass24, 1_000.0, 0.3, rate);
    run(|x| filter.process_sample(x))
}

fn tpt(rate: f64) -> Vec<f32> {
    let mut filter = FirstOrderTpt::new(FirstOrder::HighPass, 1_000.0, rate);
    run(|x| filter.process_sample(x))
}

fn crossover(rate: f64) -> Vec<f32> {
    let mut filter = LinkwitzRiley::new(1_000.0, rate);
    run(|x| filter.split(x).0)
}

fn cascade(design: Design, rate: f64) -> Vec<f32> {
    let mut filter = Cascade::new(design, Pass::LowPass, 1_000.0, rate);
    run(|x| filter.process_sample(x))
}

fn reverb(rate: f64) -> Vec<f32> {
    let mut reverb = Reverb::new(rate);
    let mut block = noise(4_096);
    reverb.process_block(&mut block);
    block
}

#[test]
fn a_limiter_built_at_an_unusable_sample_rate_or_lookahead_stays_bounded() {
    for bad in [0.0, -44_100.0, f64::NAN, f64::INFINITY] {
        // 5 ms at 48 kHz.
        assert_eq!(Limiter::new(5.0, bad, 64, false).latency(), 240, "{bad}");
    }
    assert_eq!(
        Limiter::new(f32::INFINITY, RATE, 64, false).latency(),
        48_000
    );
    assert_eq!(Limiter::new(f32::NAN, RATE, 64, false).latency(), 1);
}

#[test]
fn a_fixed_rate_takes_an_unusable_host_rate_as_48_khz() {
    for bad in [0.0, -44_100.0, f64::NAN, f64::INFINITY] {
        let fixed = FixedRate::new(1, bad, 24_000.0, 64, Interpolation::Linear);
        assert_eq!(fixed.ratio(), 0.5, "{bad}");
        let fixed = FixedRate::new(1, 44_100.0, bad, 64, Interpolation::Linear);
        assert_eq!(fixed.ratio(), 1.0, "{bad}");
    }
}

#[test]
fn a_fixed_rate_reports_the_latency_it_adds_when_the_kernel_outreaches_the_block() {
    // A kernel reaching 513 inner frames each way against blocks of 16: the silence the
    // way back is primed with is far longer than a block.
    let sinc = Sinc::new(64, Window::Kaiser { beta: 9.0 }, 16.0);
    let mut fixed = FixedRate::new(1, 44_100.0, RATE, 16, Interpolation::Sinc(sinc));
    let tone = |n: f64| (std::f64::consts::TAU * 700.0 * n / 44_100.0).sin();
    let mut signal: Vec<f32> = (0..12_000).map(|n| tone(n as f64) as f32).collect();
    for block in signal.chunks_mut(16) {
        fixed.process_channels(&mut [block], |_| {});
    }
    assert_eq!(fixed.underruns(), 0);
    let latency = fixed.latency_exact();
    assert!((latency - 1_462.987_5).abs() < 1e-3, "latency {latency}");
    let worst = (4_000..11_000)
        .map(|n| (f64::from(signal[n]) - tone(n as f64 - latency)).abs())
        .fold(0.0, f64::max);
    assert!(worst < 2e-3, "worst error {worst}, latency {latency}");
}

#[test]
fn a_compressor_ignores_a_nan_threshold_and_make_up_gain() {
    let settings = CompressorSettings {
        threshold_db: -20.0,
        makeup_db: 6.0,
        knee_db: 0.0,
        ..CompressorSettings::default()
    };
    let mut compressor = Compressor::new(RATE);
    compressor.set(settings, RATE);
    let mut reference = compressor;
    compressor.set(
        CompressorSettings {
            threshold_db: f32::NAN,
            makeup_db: f32::NAN,
            ..settings
        },
        RATE,
    );
    // 20 dB over the threshold at 4:1.
    assert_eq!(compressor.curve(0.0), -15.0);
    for _ in 0..64 {
        let gain = compressor.next_gain(1.0);
        assert_eq!(gain, reference.next_gain(1.0));
        assert!(gain.is_finite() && gain > 0.0);
    }
}

#[test]
fn a_filter_setter_given_an_unusable_sample_rate_keeps_the_design() {
    for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        let mut biquad = Biquad::new(BiquadKind::LowPass, 1_000.0, 0.7, RATE);
        let before = biquad.coefficients();
        biquad.set(BiquadKind::HighPass, 5_000.0, 2.0, bad);
        assert_eq!(biquad.coefficients(), before);

        let mut cascade = Cascade::new(Design::Butterworth { order: 4 }, Pass::LowPass, 1e3, RATE);
        let before: Vec<_> = cascade
            .sections()
            .iter()
            .map(Biquad::coefficients)
            .collect();
        cascade.set(Design::Butterworth { order: 2 }, Pass::HighPass, 5e3, bad);
        let after: Vec<_> = cascade
            .sections()
            .iter()
            .map(Biquad::coefficients)
            .collect();
        assert_eq!(after, before);

        let mut changed = Svf::new(1_000.0, 0.7, RATE);
        changed.set(5_000.0, 2.0, bad);
        let mut kept = Svf::new(1_000.0, 0.7, RATE);
        let input = noise(64);
        for &x in &input {
            assert_eq!(changed.tick(x), kept.tick(x));
        }

        let mut changed = Ladder::new(LadderMode::LowPass24, 1_000.0, 0.3, RATE);
        changed.set_cutoff(5_000.0, bad);
        let mut kept = Ladder::new(LadderMode::LowPass24, 1_000.0, 0.3, RATE);
        for &x in &input {
            assert_eq!(changed.process_sample(x), kept.process_sample(x));
        }
    }
}

#[test]
fn an_oscillator_given_an_unusable_sample_rate_stops() {
    let saw: Vec<f32> = (0..64).map(|n| n as f32 / 32.0 - 1.0).collect();
    let table = Wavetable::new(&saw);
    for bad in [0.0, -1.0, f64::NAN] {
        let mut oscillator = Oscillator::new(Waveform::Saw);
        oscillator.set_frequency(440.0, RATE);
        oscillator.set_frequency(440.0, bad);
        let mut lfo = Lfo::new(LfoShape::Triangle);
        lfo.set_rate(5.0, RATE);
        lfo.set_rate(5.0, bad);
        let mut wavetable = WavetableOscillator::new();
        wavetable.set_frequency(440.0, RATE);
        wavetable.set_frequency(440.0, bad);
        let mut out = [[0.0_f32; 16]; 3];
        oscillator.fill(&mut out[0]);
        lfo.fill(&mut out[1]);
        wavetable.fill(&table, &mut out[2]);
        for (name, samples) in ["Oscillator", "Lfo", "WavetableOscillator"].iter().zip(out) {
            assert!(
                samples.iter().all(|y| *y == samples[0] && y.is_finite()),
                "{name} at {bad}: {samples:?}"
            );
        }
    }
}

#[test]
fn fill_is_next_sample_over_a_block() {
    let saw: Vec<f32> = (0..64).map(|n| n as f32 / 32.0 - 1.0).collect();
    let table = Wavetable::new(&saw);
    let mut filled = [0.0_f32; 300];

    let mut oscillator = Oscillator::new(Waveform::Square);
    oscillator.set_frequency(441.0, RATE);
    let mut twin = oscillator;
    oscillator.fill(&mut filled);
    assert!(filled.iter().all(|y| *y == twin.next_sample()));

    let mut lfo = Lfo::new(LfoShape::SampleAndHold);
    lfo.set_rate(900.0, RATE);
    let mut twin = lfo;
    lfo.fill(&mut filled);
    assert!(filled.iter().all(|y| *y == twin.next_sample()));

    let mut noise = Noise::new(3);
    let mut twin = noise;
    noise.fill(&mut filled);
    assert!(filled.iter().all(|y| *y == twin.next_sample()));

    let mut wavetable = WavetableOscillator::new();
    wavetable.set_frequency(441.0, RATE);
    let mut twin = wavetable;
    wavetable.fill(&table, &mut filled);
    assert!(filled.iter().all(|y| *y == twin.next_sample(&table)));

    let mut envelope = Adsr::default();
    envelope.set(1.0, 2.0, 0.5, 3.0, RATE);
    envelope.note_on();
    let mut twin = envelope;
    envelope.fill(&mut filled);
    assert!(filled.iter().all(|y| *y == twin.next_sample()));
}

#[test]
fn a_mode_is_a_setting_that_keeps_the_state() {
    let input = noise(256);
    let mut ladder = Ladder::new(LadderMode::LowPass24, 800.0, 0.2, RATE);
    let mut reference = ladder;
    for &x in &input[..128] {
        ladder.process_sample(x);
        reference.process_sample(x);
    }
    ladder.set_mode(LadderMode::HighPass12);
    assert_eq!(ladder.mode(), LadderMode::HighPass12);
    // The outputs differ, but the state carries over: back in low-pass, the ladder
    // matches the reference run alongside.
    let mut differs = false;
    for &x in &input[128..] {
        differs |= ladder.process_sample(x) != reference.process_sample(x);
    }
    assert!(differs);
    ladder.set_mode(LadderMode::LowPass24);
    assert_eq!(ladder.process_sample(0.25), reference.process_sample(0.25));

    let mut tpt = FirstOrderTpt::new(FirstOrder::LowPass, 800.0, RATE);
    tpt.set_mode(FirstOrder::AllPass);
    assert_eq!(tpt.mode(), FirstOrder::AllPass);
    let mut oscillator = Oscillator::new(Waveform::Sine);
    oscillator.set_waveform(Waveform::Triangle);
    assert_eq!(oscillator.waveform(), Waveform::Triangle);
    let mut lfo = Lfo::new(LfoShape::Sine);
    lfo.set_shape(LfoShape::Saw);
    assert_eq!(lfo.shape(), LfoShape::Saw);
}

#[test]
fn chains_run_each_filter_s_own_block_processing() {
    // A chain's block call and the filter's give the same samples and the same state.
    let input = noise(200);
    let mut in_chain = (
        Ladder::new(LadderMode::LowPass24, 800.0, 0.2, RATE),
        DcBlocker::new(RATE),
    );
    let mut ladder = in_chain.0;
    let mut dc = in_chain.1;
    let mut chained = input.clone();
    in_chain.process_block(&mut chained);
    let mut direct = input;
    ladder.process_block(&mut direct);
    dc.process_block(&mut direct);
    assert_eq!(chained, direct);
}

/// An impulse, then silence, in `blocks` 64-sample blocks through `process_block`: the
/// tail ends in exact silence. State is snapped at the end of a block, so a fast decay can
/// pass through the subnormal range inside one, but never for as long as a block.
fn tail_ends_in_silence(name: &str, blocks: usize, mut process_block: impl FnMut(&mut [f32])) {
    let mut block = [0.0_f32; 64];
    block[0] = 1.0;
    let (mut sounded, mut subnormals) = (false, 0);
    for _ in 0..blocks {
        process_block(&mut block);
        sounded |= block.iter().any(|y| *y != 0.0);
        subnormals += block.iter().filter(|y| y.is_subnormal()).count();
        block = [0.0; 64];
    }
    assert!(sounded, "{name} passes signal");
    assert!(subnormals < 64, "{name}: {subnormals} subnormal samples");
    process_block(&mut block);
    assert_eq!(block, [0.0; 64], "{name}");
}

#[test]
fn a_decaying_tail_ends_in_silence_not_on_subnormals() {
    for filter in [OversamplingFilter::Fir, OversamplingFilter::Iir] {
        for quality in [
            OversamplingQuality::Nova,
            OversamplingQuality::Standard,
            OversamplingQuality::Maximum,
        ] {
            for integer_latency in [false, true] {
                let options = OversamplerOptions {
                    filter,
                    quality,
                    integer_latency,
                };
                let mut oversampler = Oversampler::with_options(2, 64, options);
                tail_ends_in_silence(
                    &format!("Oversampler {filter:?} {quality:?} {integer_latency}"),
                    100,
                    |block| oversampler.process_block(block, |_| {}),
                );
            }
        }
    }

    let mut phaser = Phaser::new(RATE);
    phaser.set_feedback(0.9);
    tail_ends_in_silence("Phaser", 4_000, |block| phaser.process_block(block));
    let mut phaser = Phaser::new(RATE);
    phaser.set_feedback(0.9);
    tail_ends_in_silence("Phaser, stereo", 4_000, |block| {
        let mut right = [0.0; 64];
        right.copy_from_slice(block);
        phaser.process_stereo(block, &mut right);
        block.copy_from_slice(&right);
    });

    let mut chorus = Chorus::new(RATE);
    chorus.set_center_delay_ms(1.0);
    chorus.set_feedback(0.9);
    tail_ends_in_silence("Chorus", 4_000, |block| chorus.process_block(block));

    // Units run per sample, snapped once per block by their caller.
    let mut cascade = Cascade::new(Design::Butterworth { order: 4 }, Pass::LowPass, 100.0, RATE);
    tail_ends_in_silence("Cascade", 4_000, |block| {
        for sample in block.iter_mut() {
            *sample = cascade.process_sample(*sample);
        }
        cascade.snap_to_zero();
    });

    for (name, mut follower) in [
        ("peak", EnvelopeFollower::peak(1.0, 5.0, RATE)),
        ("RMS", EnvelopeFollower::rms(1.0, 5.0, RATE)),
    ] {
        tail_ends_in_silence(&format!("EnvelopeFollower, {name}"), 4_000, |block| {
            for sample in block.iter_mut() {
                *sample = follower.process_sample(*sample);
            }
            follower.snap_to_zero();
        });
    }

    let mut gate = NoiseGate::new(NoiseGateSettings::default(), RATE);
    tail_ends_in_silence("NoiseGate", 4_000, |block| {
        for sample in block.iter_mut() {
            *sample = gate.next_gain(*sample);
        }
        gate.snap_to_zero();
    });

    let mut line = DelayLine::new(16);
    let mut reader = ThiranReader::new();
    tail_ends_in_silence("ThiranReader", 4_000, |block| {
        for sample in block.iter_mut() {
            line.push(*sample);
            *sample = reader.read(&line, 3.4);
        }
        reader.snap_to_zero();
    });
}

#[test]
fn a_nan_sample_leaves_a_unit_run_per_sample_once_it_is_snapped() {
    let mut cascade = Cascade::new(Design::Butterworth { order: 4 }, Pass::LowPass, 1e3, RATE);
    let mut settled = cascade;
    let level = (0..4_800).map(|_| settled.process_sample(0.5)).last();
    assert!(cascade.process_sample(f32::NAN).is_nan());
    assert!(
        cascade.process_sample(0.5).is_nan(),
        "it stays until snapped"
    );
    cascade.snap_to_zero();
    assert_eq!(
        (0..4_800).map(|_| cascade.process_sample(0.5)).last(),
        level
    );

    let mut line = DelayLine::new(16);
    let mut reader = ThiranReader::new();
    line.push(f32::NAN);
    assert!(reader.read(&line, 1.5).is_nan());
    for _ in 0..16 {
        line.push(0.5);
        assert!(reader.read(&line, 1.5).is_nan(), "it stays until snapped");
    }
    reader.snap_to_zero();
    for _ in 0..64 {
        line.push(0.5);
        reader.read(&line, 1.5);
    }
    line.push(0.5);
    assert!((reader.read(&line, 1.5) - 0.5).abs() < 1e-6);
}

/// A DSP built before activation (sample rate 0 or NaN) must not panic on the audio
/// thread when it's set up or run, and must not produce NaN or infinity (which would stick
/// in the state and silence the plugin for good once a real rate arrives).
#[test]
fn degenerate_sample_rates_never_panic() {
    let finite = |label: &str, rate: f64, value: f32| {
        assert!(value.is_finite(), "{label} at rate {rate}: {value}");
    };
    for rate in [0.0_f64, 1.0, 2.0, f64::NAN, -48_000.0] {
        let mut svf = Svf::default();
        svf.set(1_000.0, 0.7, rate);
        let mut svf_new = Svf::new(1_000.0, 0.7, rate);
        let mut biquad = Biquad::new(BiquadKind::LowPass, 1_000.0, 0.7, rate);
        let mut first = Biquad::first_order(FirstOrder::LowPass, 1_000.0, rate);
        let mut ladder = Ladder::new(LadderMode::LowPass24, 1_000.0, 0.5, rate);
        let mut one_pole = OnePole::new(500.0, rate);
        let mut dc = DcBlocker::new(rate);
        let mut crossover = LinkwitzRiley::new(1_000.0, rate);
        let mut follower = EnvelopeFollower::rms(5.0, 50.0, rate);
        let mut compressor = Compressor::new(rate);
        let mut gate = NoiseGate::new(NoiseGateSettings::default(), rate);
        let mut adsr = Adsr::default();
        adsr.set(5.0, 50.0, 0.5, 200.0, rate);
        adsr.note_on();
        let mut osc = Oscillator::new(Waveform::Saw);
        osc.set_frequency(110.0, rate);
        let mut lfo = Lfo::new(LfoShape::Sine);
        lfo.set_rate(3.0, rate);
        let mut cascade = Cascade::new(
            Design::Butterworth { order: 4 },
            Pass::LowPass,
            1_000.0,
            rate,
        );
        let mut chorus = Chorus::new(rate);
        let mut phaser = Phaser::new(rate);
        let mut reverb = Reverb::new(rate);
        let mut limiter = Limiter::new(1.0, rate, 64, false);
        // A few samples settle any NaN into the state, then the outputs are checked.
        for n in 0..64 {
            let x = if n % 2 == 0 { 0.5 } else { -0.25 };
            finite("Svf::set", rate, svf.process_sample(x, SvfMode::LowPass));
            finite(
                "Svf::new",
                rate,
                svf_new.process_sample(x, SvfMode::HighPass),
            );
            finite("Biquad", rate, biquad.process_sample(x));
            finite("Biquad::first_order", rate, first.process_sample(x));
            finite("Ladder", rate, ladder.process_sample(x));
            finite("OnePole", rate, one_pole.low_pass(x));
            finite("DcBlocker", rate, dc.process_sample(x));
            let (low, high) = crossover.split(x);
            finite("LinkwitzRiley", rate, low + high);
            finite("EnvelopeFollower", rate, follower.process_sample(x));
            finite("Compressor", rate, compressor.next_gain(x));
            finite("NoiseGate", rate, gate.next_gain(x));
            finite("Adsr", rate, adsr.next_sample());
            finite("Oscillator", rate, osc.next_sample());
            finite("Lfo", rate, lfo.next_sample());
            finite("Cascade", rate, cascade.process_sample(x));
        }
        // Each effect on its own signal: the limiter's clamp would hide a NaN before it.
        let stereo = |label: &str, effect: &mut dyn FnMut(&mut [f32], &mut [f32])| {
            let mut left = [0.5_f32; 64];
            let mut right = [-0.25_f32; 64];
            effect(&mut left, &mut right);
            effect(&mut left, &mut right);
            for sample in left.iter().chain(&right) {
                finite(label, rate, *sample);
            }
        };
        stereo("Chorus", &mut |l, r| chorus.process_stereo(l, r));
        stereo("Phaser", &mut |l, r| phaser.process_stereo(l, r));
        stereo("Reverb", &mut |l, r| reverb.process_stereo(l, r));
        stereo("Limiter", &mut |l, r| limiter.process_stereo(l, r));
    }
    let mut delay = DelayLine::new(0);
    delay.push(1.0);
    let _ = delay.read(100);
    let _ = delay.read_linear(100.0);
    let _ = delay.read_hermite(100.0);
    assert_eq!(clamp(f32::NAN, 0.0, 1.0), 0.0);
    assert_eq!(clamp(5.0, 2.0, 1.0), 1.0);
}

/// As `degenerate_sample_rates_never_panic`, for the panner, ramped gain, function
/// oscillator, swappable convolution, spec-designed cascade, load meter and tone source.
#[test]
fn design_time_and_utility_units_survive_degenerate_sample_rates() {
    use nova_dsp::chain::RampedGain;
    use nova_dsp::source::{Source, ToneSource};
    for rate in [0.0_f64, 1.0, f64::NAN, -48_000.0] {
        let mut tpt = FirstOrderTpt::new(FirstOrder::LowPass, 1_000.0, rate);
        tpt.set(500.0, rate);
        let mut panner = Panner::new(PanRule::Linear, rate);
        panner.set_sample_rate(rate);
        panner.set_pan(0.5);
        let mut tone = FnOscillator::new(f32::sin);
        tone.set_frequency(440.0, rate);
        let mut gain = RampedGain::new(1.0, 0.05, rate);
        gain.set_gain(0.5);
        let mut convolution = Convolution::new(1, rate, 64, 64, 64);
        let spec = design::Spec {
            pass_hz: 1_000.0,
            stop_hz: 3_000.0,
            ripple_db: 1.0,
            stopband_db: 40.0,
        };
        let mut cascade = spec.cascade(design::Family::Butterworth, rate);
        let meter = LoadMeasurer::new(rate, 64);
        meter.register(std::time::Duration::from_millis(1), 64);
        let mut source = ToneSource::new(440.0, 0.5);
        source.prepare(rate, 64);
        let mut block = [0.5_f32; 64];
        let mut other = [0.25_f32; 64];
        convolution.process_channels(&mut [&mut block[..]]);
        panner.process_stereo(&mut block, &mut other);
        for sample in block.iter_mut() {
            *sample = gain.process_sample(tpt.process_sample(*sample) + tone.next_sample());
            *sample = cascade.process_sample(*sample);
        }
        let mut rendered = vec![vec![0.0_f32; 64]; 1];
        source.render(&mut AudioBlockMut::new(&mut rendered));
        let all = block.iter().chain(&other).chain(&rendered[0]);
        assert!(all.clone().all(|x| x.is_finite()), "rate {rate}");
        assert!(meter.load().is_finite() && meter.overruns() == 0);
    }
}
