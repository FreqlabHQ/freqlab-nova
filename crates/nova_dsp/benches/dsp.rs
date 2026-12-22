//! Kernel timings: the oversampler, the partitioned convolver, the SIMD reductions and
//! filters against their scalar forms.
//!
//! `cargo bench -p nova_dsp --bench dsp` (add a name to filter: `-- dot`). Fixed sample
//! counts and sizes, so a load spike during divan's calibration can't shrink a sample to
//! one iteration; read the median. Throughput columns are per sample processed.

use std::hint::black_box;

use divan::Bencher;
use divan::counter::ItemsCount;
use nova_dsp::simd::{self, Biquad4, scalar};
use nova_dsp::*;

fn main() {
    divan::main();
}

fn signal(len: usize, step: f32) -> Vec<f32> {
    (0..len).map(|n| (n as f32 * step).sin()).collect()
}

/// One 512-sample host block through 2x, 4x and 8x oversampling (up, nothing, down).
#[divan::bench(args = [1, 2, 3], sample_count = 100, sample_size = 50)]
fn oversampler(bencher: Bencher, stages: usize) {
    let mut oversampler = Oversampler::new(stages, 512);
    let mut block = signal(512, 0.01);
    bencher
        .counter(ItemsCount::new(512_usize))
        .bench_local(|| oversampler.process_block(black_box(&mut block), |_| {}));
}

/// As `oversampler`, through the polyphase IIR halfbands.
#[divan::bench(args = [1, 2, 3], sample_count = 100, sample_size = 50)]
fn oversampler_iir(bencher: Bencher, stages: usize) {
    let mut oversampler = Oversampler::with_filter(stages, 512, OversamplingFilter::Iir);
    let mut block = signal(512, 0.01);
    bencher
        .counter(ItemsCount::new(512_usize))
        .bench_local(|| oversampler.process_block(black_box(&mut block), |_| {}));
}

/// A 1 s impulse response, 64-sample blocks, by largest partition size.
#[divan::bench(
    args = [64, 1_024, convolution::DEFAULT_MAX_PARTITION, 16_384],
    sample_count = 100,
    sample_size = 20,
)]
fn convolver(bencher: Bencher, max_partition: usize) {
    let impulse: Vec<f32> = (0..48_000)
        .map(|n| ((n * 7919) % 101) as f32 / 101.0 - 0.5)
        .collect();
    let mut convolver = Convolver::with_max_partition(&impulse, 64, max_partition);
    let mut block = signal(64, 0.01);
    bencher
        .counter(ItemsCount::new(64_usize))
        .bench_local(|| convolver.process_block(black_box(&mut block)));
}

#[divan::bench(args = [32, 128, 512, 4_096], sample_count = 200, sample_size = 200)]
fn dot(bencher: Bencher, taps: usize) {
    let (a, b) = (signal(taps, 0.37), signal(taps, 0.11));
    bencher.bench_local(|| simd::dot(black_box(&a), black_box(&b)));
}

#[divan::bench_group(sample_count = 100, sample_size = 100)]
mod reductions {
    use super::*;

    const LEN: usize = 4_096;

    #[divan::bench(types = [Scalar, Simd])]
    fn peak<K: Kernel>(bencher: Bencher) {
        let block = signal(LEN, 0.37);
        bencher
            .counter(ItemsCount::new(LEN))
            .bench_local(|| K::peak(black_box(&block)));
    }

    #[divan::bench(types = [Scalar, Simd])]
    fn min_max<K: Kernel>(bencher: Bencher) {
        let block = signal(LEN, 0.37);
        bencher
            .counter(ItemsCount::new(LEN))
            .bench_local(|| K::min_max(black_box(&block)));
    }

    #[divan::bench(types = [Scalar, Simd])]
    fn sum_of_squares<K: Kernel>(bencher: Bencher) {
        let block = signal(LEN, 0.37);
        bencher
            .counter(ItemsCount::new(LEN))
            .bench_local(|| K::sum_of_squares(black_box(&block)));
    }

    #[divan::bench(types = [Scalar, Simd])]
    fn dot<K: Kernel>(bencher: Bencher) {
        let (a, b) = (signal(LEN, 0.37), signal(LEN, 0.11));
        bencher
            .counter(ItemsCount::new(LEN))
            .bench_local(|| K::dot(black_box(&a), black_box(&b)));
    }

    trait Kernel {
        fn peak(block: &[f32]) -> f32;
        fn min_max(block: &[f32]) -> (f32, f32);
        fn sum_of_squares(block: &[f32]) -> f64;
        fn dot(a: &[f32], b: &[f32]) -> f32;
    }

    struct Scalar;
    struct Simd;

    impl Kernel for Scalar {
        fn peak(block: &[f32]) -> f32 {
            scalar::peak(block)
        }
        fn min_max(block: &[f32]) -> (f32, f32) {
            scalar::min_max(block)
        }
        fn sum_of_squares(block: &[f32]) -> f64 {
            scalar::sum_of_squares(block)
        }
        fn dot(a: &[f32], b: &[f32]) -> f32 {
            scalar::dot(a, b)
        }
    }

    impl Kernel for Simd {
        fn peak(block: &[f32]) -> f32 {
            simd::peak(block)
        }
        fn min_max(block: &[f32]) -> (f32, f32) {
            simd::min_max(block)
        }
        fn sum_of_squares(block: &[f32]) -> f64 {
            simd::sum_of_squares(block)
        }
        fn dot(a: &[f32], b: &[f32]) -> f32 {
            simd::dot(a, b)
        }
    }
}

/// Four channels of one low-pass, 512 samples each: four scalar filters against one
/// four-lane filter.
#[divan::bench_group(sample_count = 100, sample_size = 50)]
mod four_channels {
    use super::*;

    fn channels() -> Vec<Vec<f32>> {
        vec![signal(512, 0.37); 4]
    }

    #[divan::bench]
    fn biquad_x4(bencher: Bencher) {
        let mut filters = [Biquad::new(BiquadKind::LowPass, 1_000.0, 0.707, 48_000.0); 4];
        let mut channels = channels();
        bencher
            .counter(ItemsCount::new(2_048_usize))
            .bench_local(|| {
                for (filter, channel) in filters.iter_mut().zip(channels.iter_mut()) {
                    filter.process_block(black_box(channel));
                }
            });
    }

    #[divan::bench]
    fn biquad4(bencher: Bencher) {
        let design = Biquad::new(BiquadKind::LowPass, 1_000.0, 0.707, 48_000.0);
        let mut lanes = Biquad4::splat(&design);
        let mut channels = channels();
        bencher
            .counter(ItemsCount::new(2_048_usize))
            .bench_local(|| lanes.process_channels(black_box(&mut channels)));
    }

    #[divan::bench]
    fn svf_x4(bencher: Bencher) {
        let mut filters = [Svf::new(1_000.0, 0.707, 48_000.0); 4];
        let mut channels = channels();
        bencher
            .counter(ItemsCount::new(2_048_usize))
            .bench_local(|| {
                for (filter, channel) in filters.iter_mut().zip(channels.iter_mut()) {
                    filter.process_block(black_box(channel), SvfMode::LowPass);
                }
            });
    }

    #[divan::bench]
    fn svf4(bencher: Bencher) {
        let mut lanes = Svf4::new(1_000.0, 0.707, 48_000.0);
        let mut channels = channels();
        bencher
            .counter(ItemsCount::new(2_048_usize))
            .bench_local(|| lanes.process_channels(black_box(&mut channels), SvfMode::LowPass));
    }
}
