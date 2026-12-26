use std::f32::consts::PI;

use super::*;

#[test]
fn a_passband_sine_comes_back_delayed_by_the_reported_latency() {
    for stages in 1..=4 {
        let mut oversampler = Oversampler::new(stages, 256);
        let latency = oversampler.latency_exact();
        let frequency = 1_000.0 / 48_000.0;
        // The sine, processed in place.
        let mut output: Vec<f32> = (0..4_096)
            .map(|n| (2.0 * PI * frequency * n as f32).sin())
            .collect();
        for block in output.chunks_mut(256) {
            oversampler.process_block(block, |_| {});
        }
        // The latency can be fractional (46.5 samples at 4×): compare with the sine
        // delayed by exactly that much.
        let error = (1_024..4_000)
            .map(|n| {
                (output[n] - (2.0 * PI * frequency * ((n as f64 - latency) as f32)).sin()).abs()
            })
            .fold(0.0, f32::max);
        assert!(
            error < 0.02,
            "{stages} stages: error {error}, latency {latency}"
        );
    }
}

#[test]
fn the_callback_sees_the_higher_rate() {
    let mut oversampler = Oversampler::new(2, 64);
    let mut seen = 0;
    oversampler.process_block(&mut [0.0; 64], |block| seen = block.len());
    assert_eq!(seen, 256);
    assert_eq!(oversampler.factor(), 4);
}

#[test]
fn a_block_longer_than_max_block_is_processed_whole_in_pieces() {
    let input: Vec<f32> = (0..64 * 3 + 5).map(|n| (n as f32 * 0.37).sin()).collect();
    let shape = |block: &mut [f32]| block.iter_mut().for_each(|x| *x = (*x * 2.0).tanh());
    for options in [
        OversamplerOptions::default(),
        OversamplerOptions {
            filter: OversamplingFilter::Iir,
            integer_latency: true,
            ..OversamplerOptions::default()
        },
    ] {
        let mut whole = Oversampler::with_options(2, 64, options);
        let mut pieces = whole.clone();
        let mut expected = input.clone();
        for block in expected.chunks_mut(64) {
            pieces.process_block(block, shape);
        }
        let mut output = input.clone();
        let mut calls = 0;
        whole.process_block(&mut output, |block| {
            calls += 1;
            shape(block);
        });
        assert_eq!(output, expected);
        assert_eq!(calls, 4, "one call per piece");
    }
    // No stages (1×) and a zero `max_block` still process everything.
    let mut bypass = Oversampler::from_stages(&[], 0, false);
    let mut block = [0.5_f32; 10];
    bypass.process_each(&mut block, |x| x * 2.0);
    assert_eq!(block, [1.0; 10]);
}

#[test]
fn analyzing_sees_the_same_oversampled_block_as_processing() {
    let input: Vec<f32> = (0..64 * 2 + 9).map(|n| (n as f32 * 0.37).sin()).collect();
    for filter in [OversamplingFilter::Fir, OversamplingFilter::Iir] {
        let mut processing = Oversampler::with_filter(2, 64, filter);
        let mut analyzing = processing.clone();
        let mut expected = Vec::new();
        processing.process_block(&mut input.clone(), |high| expected.extend_from_slice(high));
        let mut seen = Vec::new();
        analyzing.analyze(&input, |high| seen.extend_from_slice(high));
        assert_eq!(seen.len(), input.len() * 4);
        assert_eq!(seen, expected);
    }
    let mut bypass = Oversampler::from_stages(&[], 64, false);
    let mut seen = Vec::new();
    bypass.analyze(&input, |high| seen.extend_from_slice(high));
    assert_eq!(seen, input);
}

#[test]
fn generating_matches_processing_a_block_the_callback_overwrites() {
    for options in [
        OversamplerOptions::default(),
        OversamplerOptions {
            filter: OversamplingFilter::Iir,
            integer_latency: true,
            ..OversamplerOptions::default()
        },
    ] {
        let mut generating = Oversampler::with_options(3, 64, options);
        let mut processing = generating.clone();
        let source = |start: f32| {
            let mut ramp = start;
            move || {
                ramp += 0.01;
                (ramp * 7.0).sin()
            }
        };
        let mut generated = [0.0_f32; 200];
        generating.generate(&mut generated, source(0.0));
        let mut processed = [0.0_f32; 200];
        let mut next = source(0.0);
        processing.process_block(&mut processed, |high| high.fill_with(&mut next));
        assert_eq!(generated, processed);
    }
}

#[test]
fn per_sample_processing_matches_block_processing() {
    let shape = |x: f32| (2.5 * x).tanh();
    let input: Vec<f32> = (0..300).map(|n| (n as f32 * 0.07).sin() * 0.9).collect();
    for filter in [OversamplingFilter::Fir, OversamplingFilter::Iir] {
        let mut block = Oversampler::with_filter(3, 64, filter);
        let mut expected = input.clone();
        for chunk in expected.chunks_mut(64) {
            block.process_each(chunk, shape);
        }
        let mut single = Oversampler::with_filter(3, 64, filter);
        let actual: Vec<f32> = input
            .iter()
            .map(|&x| single.process_sample(x, shape))
            .collect();
        for (n, (a, b)) in actual.iter().zip(&expected).enumerate() {
            assert!((a - b).abs() < 1e-5, "{filter:?} sample {n}: {a} vs {b}");
        }
    }
}

#[test]
fn generated_signals_come_down_delayed_by_half_the_latency() {
    // A 1 kHz sine generated at 4x 48 kHz comes down as a 1 kHz sine at 48 kHz, delayed by
    // half the round-trip latency.
    let mut oversampler = Oversampler::new(2, 512);
    let rate = 48_000.0 * oversampler.factor() as f64;
    let mut phase = 0.0_f64;
    let mut out = vec![0.0_f32; 512];
    oversampler.generate(&mut out, || {
        let value = (phase * std::f64::consts::TAU).sin() as f32;
        phase += 1_000.0 / rate;
        value
    });
    // Only the way down delays it.
    let latency = oversampler.latency_exact() / 2.0;
    for (n, &y) in out.iter().enumerate().skip(200) {
        let expected = ((n as f64 - latency) * 1_000.0 / 48_000.0 * std::f64::consts::TAU).sin();
        assert!(
            (y as f64 - expected).abs() < 2e-3,
            "sample {n}: {y} vs {expected}"
        );
    }
}

/// The straightforward version: zero-stuff, run the full 63-tap FIR at the higher
/// rate, then filter and keep every other sample.
fn reference(stages: usize, input: &[f32], mut process: impl FnMut(&mut [f32])) -> Vec<f32> {
    let taps = halfband();
    let fir = |signal: &[f32]| -> Vec<f32> {
        (0..signal.len())
            .map(|n| {
                (0..TAPS)
                    .filter(|&j| j <= n)
                    .map(|j| taps[j] as f64 * signal[n - j] as f64)
                    .sum::<f64>() as f32
            })
            .collect()
    };
    let mut signal = input.to_vec();
    for _ in 0..stages {
        let stuffed: Vec<f32> = signal.iter().flat_map(|&x| [2.0 * x, 0.0]).collect();
        signal = fir(&stuffed);
    }
    process(&mut signal);
    for _ in 0..stages {
        signal = fir(&signal).into_iter().step_by(2).collect();
    }
    signal
}

#[test]
fn matches_the_direct_form_reference() {
    let input: Vec<f32> = (0..1_000)
        .map(|n| ((n * 7919) % 101) as f32 / 101.0 - 0.5)
        .collect();
    let shape = |block: &mut [f32]| {
        for sample in block {
            *sample = (*sample * 3.0).tanh();
        }
    };
    for stages in 1..=3 {
        let expected = reference(stages, &input, shape);
        let mut oversampler = Oversampler::new(stages, 128);
        let mut output = input.clone();
        // Uneven blocks, to exercise the history hand-over.
        let mut start = 0;
        for size in [128, 1, 77, 100, 3].iter().cycle() {
            if start >= output.len() {
                break;
            }
            let end = (start + size).min(output.len());
            oversampler.process_block(&mut output[start..end], shape);
            start = end;
        }
        let worst = output
            .iter()
            .zip(&expected)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        assert!(worst < 2e-6, "{stages} stages: worst error {worst}");
    }
}

fn sine(frequency: f32, len: usize) -> Vec<f32> {
    (0..len)
        .map(|n| (2.0 * PI * frequency * n as f32).sin())
        .collect()
}

/// Amplitude of `frequency` (cycles per sample) in `signal`, by projection.
fn amplitude(signal: &[f32], frequency: f32) -> f32 {
    let (mut re, mut im) = (0.0f64, 0.0f64);
    for (n, &x) in signal.iter().enumerate() {
        let phase = 2.0 * std::f64::consts::PI * frequency as f64 * n as f64;
        re += x as f64 * phase.cos();
        im += x as f64 * phase.sin();
    }
    (2.0 * (re * re + im * im).sqrt() / signal.len() as f64) as f32
}

#[test]
fn iir_low_frequencies_come_back_delayed_by_the_reported_latency() {
    for stages in 1..=4 {
        let mut oversampler = Oversampler::with_filter(stages, 256, OversamplingFilter::Iir);
        let latency = oversampler.latency_exact();
        assert!(
            latency < Oversampler::new(stages, 256).latency_exact() / 4.0,
            "{latency}"
        );
        // 1 kHz: low enough to be in the flat-delay region, high enough that a delay
        // off by a fraction of a sample shows.
        let frequency = 1_000.0 / 48_000.0;
        let mut output = sine(frequency, 8_192);
        for block in output.chunks_mut(256) {
            oversampler.process_block(block, |_| {});
        }
        let error = (2_048..8_000)
            .map(|n| {
                (output[n] - (2.0 * PI * frequency * ((n as f64 - latency) as f32)).sin()).abs()
            })
            .fold(0.0, f32::max);
        assert!(
            error < 0.01,
            "{stages} stages: error {error}, latency {latency}"
        );
    }
}

#[test]
fn iir_passband_is_flat_and_images_and_aliases_are_rejected() {
    let rate = 48_000.0;
    let mut oversampler = Oversampler::with_filter(1, 4_096, OversamplingFilter::Iir);
    // Passband: up to 0.4 × the host rate, within 0.01 dB. (Whole cycles in the 3072
    // analysed samples, so the projection doesn't leak.)
    for hz in [93.75, 5_000.0, 15_000.0, 18_984.375] {
        oversampler.reset();
        let mut block = sine(hz / rate, 4_096);
        oversampler.process_block(&mut block, |_| {});
        let level = 20.0 * amplitude(&block[1_024..], hz / rate).log10();
        assert!(level.abs() < 0.01, "{hz} Hz: {level} dB");
    }
    // Upsampling: a 5 kHz input's image (at 48 − 5 = 43 kHz in the 96 kHz signal) is gone.
    oversampler.reset();
    let mut block = sine(5_000.0 / rate, 4_096);
    let mut image = 0.0;
    oversampler.process_block(&mut block, |up| {
        image = amplitude(&up[2_048..], (rate - 5_000.0) / (2.0 * rate));
    });
    assert!(
        20.0 * image.log10() < -85.0,
        "image {} dB",
        20.0 * image.log10()
    );
    // Downsampling: 30 kHz made at the higher rate doesn't alias to 18 kHz.
    oversampler.reset();
    let mut block = vec![0.0; 4_096];
    let mut n = 0;
    oversampler.process_block(&mut block, |up| {
        for sample in up {
            *sample = (2.0 * PI * 30_000.0 / (2.0 * rate) * n as f32).sin();
            n += 1;
        }
    });
    let alias = amplitude(&block[1_024..], 18_000.0 / rate);
    assert!(
        20.0 * alias.log10() < -85.0,
        "alias {} dB",
        20.0 * alias.log10()
    );
}

/// The largest error of `output` against a sine of `frequency` delayed by `latency`.
fn delay_error(output: &[f32], frequency: f32, latency: f64, from: usize) -> f32 {
    (from..output.len())
        .map(|n| (output[n] - (2.0 * PI * frequency * ((n as f64 - latency) as f32)).sin()).abs())
        .fold(0.0, f32::max)
}

fn run(oversampler: &mut Oversampler, input: &[f32], block: usize) -> Vec<f32> {
    let mut output = input.to_vec();
    for chunk in output.chunks_mut(block) {
        oversampler.process_block(chunk, |_| {});
    }
    output
}

#[test]
fn per_stage_quality_designs_pass_sines_and_meet_their_stopbands() {
    let rate = 48_000.0;
    let frequency = 1_000.0 / rate;
    for filter in [OversamplingFilter::Fir, OversamplingFilter::Iir] {
        for (quality, up_db, down_db) in [
            (OversamplingQuality::Standard, -65.0, -55.0),
            (OversamplingQuality::Maximum, -85.0, -70.0),
        ] {
            let options = OversamplerOptions {
                filter,
                quality,
                integer_latency: false,
            };
            for stages in 1..=4 {
                let mut oversampler = Oversampler::with_options(stages, 256, options);
                assert_eq!(oversampler.filter(), filter);
                assert_eq!(oversampler.stages().len(), stages);
                let latency = oversampler.latency_exact();
                let output = run(&mut oversampler, &sine(frequency, 8_192), 256);
                let error = delay_error(&output[..8_000], frequency, latency, 2_048);
                assert!(
                    error < 0.02,
                    "{filter:?} {quality:?} {stages}: error {error}, latency {latency}"
                );
            }
            // The Standard equiripple designs are shorter than the default 63-tap FIR.
            if filter == OversamplingFilter::Fir && quality == OversamplingQuality::Standard {
                assert!(
                    Oversampler::with_options(1, 64, options).latency_exact()
                        < Oversampler::new(1, 64).latency_exact(),
                    "{quality:?}"
                );
            }
            // First stage: the image of 5 kHz (43 kHz at 96 kHz) on the way up, and
            // 30 kHz made at 96 kHz (which would alias to 18 kHz) on the way down.
            let mut oversampler = Oversampler::with_options(1, 4_096, options);
            let mut block = sine(5_000.0 / rate, 4_096);
            let mut image = 0.0;
            oversampler.process_block(&mut block, |up| {
                image = amplitude(&up[2_048..], (rate - 5_000.0) / (2.0 * rate));
            });
            let image_db = 20.0 * image.log10();
            assert!(
                image_db < up_db,
                "{filter:?} {quality:?}: image {image_db} dB"
            );
            oversampler.reset();
            let mut block = vec![0.0; 4_096];
            let mut n = 0;
            oversampler.process_block(&mut block, |up| {
                for sample in up {
                    *sample = (2.0 * PI * 30_000.0 / (2.0 * rate) * n as f32).sin();
                    n += 1;
                }
            });
            let alias_db = 20.0 * amplitude(&block[1_024..], 18_000.0 / rate).log10();
            assert!(
                alias_db < down_db,
                "{filter:?} {quality:?}: alias {alias_db} dB"
            );
        }
    }
}

/// The latency of each filter and quality at one to four stages.
#[test]
fn latencies_are_the_documented_ones() {
    use OversamplingFilter::{Fir, Iir};
    use OversamplingQuality::{Maximum, Nova, Standard};
    let documented = [
        (Fir, Nova, [31.0, 46.5, 54.25, 58.1]),
        (Fir, Standard, [28.0, 34.0, 36.5, 37.6]),
        (Fir, Maximum, [45.0, 54.5, 58.75, 60.5]),
        (Iir, Nova, [3.3, 5.0, 5.8, 6.2]),
        (Iir, Standard, [2.3, 3.4, 3.8, 4.0]),
        (Iir, Maximum, [3.1, 4.4, 5.0, 5.2]),
    ];
    for (filter, quality, expected) in documented {
        for (stages, expected) in (1..).zip(expected) {
            let options = OversamplerOptions {
                filter,
                quality,
                integer_latency: false,
            };
            let latency = Oversampler::with_options(stages, 16, options).latency_exact();
            assert!(
                (latency - expected).abs() < 0.05,
                "{filter:?} {quality:?} {stages} stages: {latency}"
            );
        }
    }
}

/// One NaN sample: two pieces of `max_block` later the output is finite, and one more
/// and it is the settled one again, for every design, with and without the
/// integer-latency allpass.
#[test]
fn a_nan_sample_leaves_every_design_within_a_few_blocks() {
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
                let name = format!("{filter:?} {quality:?} integer latency {integer_latency}");
                let mut oversampler = Oversampler::with_options(2, 64, options);
                let mut block = [0.5_f32; 64];
                for _ in 0..32 {
                    block = [0.5; 64];
                    oversampler.process_block(&mut block, |_| {});
                }
                let settled = block[63];
                assert!((settled - 0.5).abs() < 5e-3, "{name}: settled at {settled}");

                block = [0.5; 64];
                block[3] = f32::NAN;
                oversampler.process_block(&mut block, |_| {});
                assert!(block.iter().any(|y| y.is_nan()), "{name}");
                let mut after = [0.5_f32; 512];
                oversampler.process_block(&mut after, |_| {});
                // The state is cleared at the end of each 64-sample piece, and the allpass
                // can read the NaN once more from its delay line in the next one.
                assert!(after[128..].iter().all(|y| y.is_finite()), "{name}");
                let worst = after[192..]
                    .iter()
                    .map(|y| (y - settled).abs())
                    .fold(0.0, f32::max);
                assert!(worst < 1e-4, "{name}: {worst} from the settled output");
            }
        }
    }
}

#[test]
fn integer_latency_is_a_whole_number_of_samples_and_exact() {
    let frequency = 1_000.0 / 48_000.0;
    for filter in [OversamplingFilter::Fir, OversamplingFilter::Iir] {
        for quality in [
            OversamplingQuality::Nova,
            OversamplingQuality::Standard,
            OversamplingQuality::Maximum,
        ] {
            for stages in 1..=3 {
                let options = OversamplerOptions {
                    filter,
                    quality,
                    integer_latency: true,
                };
                let mut oversampler = Oversampler::with_options(stages, 128, options);
                assert!(oversampler.uses_integer_latency());
                let latency = oversampler.latency_exact();
                assert_eq!(latency.fract(), 0.0, "{filter:?} {quality:?} {stages}");
                assert_eq!(f64::from(oversampler.latency()), latency);
                let plain = Oversampler::with_options(
                    stages,
                    128,
                    OversamplerOptions {
                        integer_latency: false,
                        ..options
                    },
                )
                .latency_exact();
                // Rounded up, by less than 1.618 samples (the range a Thiran allpass covers).
                assert!(
                    latency >= plain && latency - plain < 1.62,
                    "{latency} vs {plain}"
                );
                let output = run(&mut oversampler, &sine(frequency, 8_192), 100);
                let error = delay_error(&output[..8_000], frequency, latency, 2_048);
                assert!(
                    error < 0.02,
                    "{filter:?} {quality:?} {stages}: error {error}, latency {latency}"
                );
                // Reset clears the compensation too.
                oversampler.reset();
                let mut silence = [0.0_f32; 64];
                oversampler.process_block(&mut silence, |_| {});
                assert!(silence.iter().all(|&x| x == 0.0));
            }
        }
    }
}

#[test]
fn custom_stages_mix_designs_and_none_is_a_pass_through() {
    // No stages: 1x, no latency, the callback sees the host block.
    let mut bypass = Oversampler::from_stages(&[], 64, true);
    assert_eq!((bypass.factor(), bypass.latency_exact()), (1, 0.0));
    let mut block: Vec<f32> = (0..64).map(|n| n as f32).collect();
    let mut seen = 0;
    bypass.process_block(&mut block, |inner| {
        seen = inner.len();
        for x in inner {
            *x *= 2.0;
        }
    });
    assert_eq!(seen, 64);
    assert_eq!(block[10], 20.0);
    assert_eq!(bypass.filter(), OversamplingFilter::Fir);
    // An equiripple way up, a polyphase IIR way down, then Nova's FIR.
    let designs = [
        StageDesign {
            up: HalfBand::Equiripple {
                transition: 0.06,
                attenuation_db: -80.0,
            },
            down: HalfBand::Polyphase {
                transition: 0.06,
                attenuation_db: 70.0,
            },
        },
        StageDesign::both(HalfBand::WindowedSinc),
    ];
    let mut mixed = Oversampler::from_stages(&designs, 128, false);
    assert_eq!(mixed.factor(), 4);
    assert_eq!(mixed.stages(), &designs);
    assert_eq!(mixed.filter(), OversamplingFilter::Fir);
    let frequency = 1_000.0 / 48_000.0;
    let latency = mixed.latency_exact();
    let output = run(&mut mixed, &sine(frequency, 6_000), 128);
    let error = delay_error(&output, frequency, latency, 2_000);
    assert!(error < 0.02, "error {error}, latency {latency}");
    // More than four stages: the rest are ignored.
    let many = [StageDesign::both(HalfBand::WindowedSinc); 6];
    assert_eq!(Oversampler::from_stages(&many, 16, false).factor(), 16);
    // Every stage IIR both ways reports Iir.
    let iir = StageDesign::for_quality(OversamplingFilter::Iir, OversamplingQuality::Maximum, 0);
    assert_eq!(
        Oversampler::from_stages(&[iir], 16, false).filter(),
        OversamplingFilter::Iir
    );
    // The first stage and a later one.
    assert_eq!(
        iir,
        StageDesign {
            up: HalfBand::Polyphase {
                transition: 0.05,
                attenuation_db: 90.0
            },
            down: HalfBand::Polyphase {
                transition: 0.06,
                attenuation_db: 75.0
            },
        }
    );
    assert_eq!(
        StageDesign::for_quality(OversamplingFilter::Fir, OversamplingQuality::Standard, 2),
        StageDesign {
            up: HalfBand::Equiripple {
                transition: 0.12,
                attenuation_db: 54.0
            },
            down: HalfBand::Equiripple {
                transition: 0.15,
                attenuation_db: 44.0
            },
        }
    );
}

#[test]
fn nonsense_designs_are_clamped_not_panics() {
    assert!(iir_coefficients(300.0, 1e-9).len() <= MAX_IIR_COEFFICIENTS);
    assert!(!iir_coefficients(f64::NAN, f64::NAN).is_empty());
    for half_band in [
        HalfBand::Equiripple {
            transition: f32::NAN,
            attenuation_db: f32::INFINITY,
        },
        HalfBand::Equiripple {
            transition: 0.0,
            attenuation_db: 0.0,
        },
        HalfBand::Polyphase {
            transition: -1.0,
            attenuation_db: f32::NAN,
        },
        HalfBand::Polyphase {
            transition: 0.0,
            attenuation_db: 1e9,
        },
    ] {
        let mut oversampler = Oversampler::from_stages(&[StageDesign::both(half_band)], 32, true);
        let mut block = sine(0.01, 32);
        oversampler.process_block(&mut block, |_| {});
        assert!(block.iter().all(|x| x.is_finite()), "{half_band:?}");
        assert!(oversampler.latency_exact().is_finite());
    }
}

#[test]
fn reset_to_starts_at_a_steady_level_without_a_step() {
    let level = 0.6_f32;
    let mut designs: Vec<Oversampler> = (1..=4)
        .flat_map(|stages| {
            [
                Oversampler::new(stages, 64),
                Oversampler::with_filter(stages, 64, OversamplingFilter::Iir),
                Oversampler::with_options(
                    stages,
                    64,
                    OversamplerOptions {
                        filter: OversamplingFilter::Iir,
                        quality: OversamplingQuality::Maximum,
                        integer_latency: true,
                    },
                ),
                Oversampler::with_options(
                    stages,
                    64,
                    OversamplerOptions {
                        quality: OversamplingQuality::Standard,
                        integer_latency: true,
                        ..OversamplerOptions::default()
                    },
                ),
            ]
        })
        .collect();
    designs.push(Oversampler::from_stages(&[], 64, false));
    for oversampler in &mut designs {
        // Run some signal first: reset_to must replace all of the old state.
        let mut noise = sine(3_000.0 / 48_000.0, 64);
        oversampler.process_block(&mut noise, |_| {});
        oversampler.reset_to(level);
        let mut first = [level; 64];
        oversampler.process_block(&mut first, |_| {});
        let mut settled = [level; 64];
        for _ in 0..20 {
            settled = [level; 64];
            oversampler.process_block(&mut settled, |_| {});
        }
        let settled = settled[63];
        // The windowed-sinc and polyphase halfbands pass DC exactly, so they start
        // exactly there; the equiripple stages pass it within their passband ripple, so
        // the primed state is off by about that much (1.4% at 16× Standard, whose last
        // stage has 36 dB of stopband), against a step from silence.
        let exact = oversampler.stages().iter().all(|design| {
            matches!(
                design.up,
                HalfBand::WindowedSinc | HalfBand::Polyphase { .. }
            ) && matches!(
                design.down,
                HalfBand::WindowedSinc | HalfBand::Polyphase { .. }
            )
        });
        let tolerance = if exact { 1e-5 } else { 2e-2 };
        let worst = first
            .iter()
            .fold(0.0_f32, |worst, y| worst.max((y - settled).abs()));
        assert!(
            worst < tolerance * level && (settled - level).abs() < tolerance * level,
            "{}x {:?}: {worst} away from the level",
            oversampler.factor(),
            oversampler.stages()
        );
        // A plain reset steps up from silence instead.
        oversampler.reset();
        let mut block = [level; 64];
        oversampler.process_block(&mut block, |_| {});
        if oversampler.factor() > 1 {
            assert!(block[0].abs() < 0.1 * level, "{}", block[0]);
        }
    }
    // A non-finite level is silence.
    let mut oversampler = Oversampler::new(2, 64);
    oversampler.reset_to(f32::NAN);
    let mut block = [0.0_f32; 64];
    oversampler.process_block(&mut block, |_| {});
    assert!(block.iter().all(|&y| y == 0.0));
}

/// Golden coefficients from Laurent de Soras' HIIR 1.40
/// (`hiir::PolyphaseIir2Designer::compute_coefs(coefs, attenuation_db, transition)`,
/// <https://ldesoras.fr/prod.html#src_hiir>, WTFPL), printed to full precision by a small
/// C++ driver. The first spec is the Nova default ([`IIR_ATTENUATION_DB`],
/// [`IIR_TRANSITION`]); the next two are the Standard-quality first stage up and down.
#[test]
fn iir_coefficients_match_hiir() {
    let golden: [(f64, f64, &[f64]); 6] = [
        (
            90.0,
            0.05,
            &[
                0.04572814801623312,
                0.16808754571240941,
                0.3325011117394731,
                0.5044857502829329,
                0.6632020224193995,
                0.8037808679111226,
                0.933855803744628,
            ],
        ),
        (
            70.0,
            0.06,
            &[
                0.07472297893323236,
                0.26194635525548315,
                0.4880179630612405,
                0.7023829512909282,
                0.8991664385623707,
            ],
        ),
        (
            60.0,
            0.075,
            &[
                0.09569437577228264,
                0.32696919849503764,
                0.5956373717869378,
                0.8596268314186788,
            ],
        ),
        (
            90.0,
            0.025,
            &[
                0.04173058285783572,
                0.1539888630482879,
                0.3059017215641127,
                0.4649869222797947,
                0.6090387740339553,
                0.7287161730104008,
                0.8242782377034151,
                0.9012940776815365,
                0.9677903045853713,
            ],
        ),
        (
            100.0,
            0.01,
            &[
                0.0366815021636479,
                0.13654762463195755,
                0.2746317593794539,
                0.4231386174365662,
                0.5610986978791945,
                0.677540049974161,
                0.7697418338632265,
                0.839889624849638,
                0.8922608180038789,
                0.9315419599631838,
                0.962094548378084,
                0.9878163707328981,
            ],
        ),
        (
            40.0,
            0.1,
            &[0.12845634944242793, 0.429566740739692, 0.7906755036496996],
        ),
    ];
    assert_eq!(
        (golden[0].0, golden[0].1),
        (IIR_ATTENUATION_DB, IIR_TRANSITION)
    );
    for (attenuation, transition, expected) in golden {
        let coefficients = iir_coefficients(attenuation, transition);
        assert_eq!(
            coefficients.len(),
            expected.len(),
            "{attenuation} dB, {transition}: order"
        );
        for (got, want) in coefficients.iter().zip(expected) {
            assert!(
                (got - want).abs() < 1e-12,
                "{attenuation} dB, {transition}: {got} vs {want}"
            );
        }
    }
}
