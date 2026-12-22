//! Nova Drive offline: the curves, the mix and the output level.

use nova::plugin::offline::OfflineRunner;
use nova_drive::{Drive, Mode};

const SR: f64 = 48_000.0;
const BLOCK: usize = 256;

fn run(setup: impl Fn(&mut OfflineRunner<Drive>), input: f32) -> f32 {
    let mut runner = OfflineRunner::<Drive>::new(&nova_drive::nova_generated::PLUGIN, SR, BLOCK, 2);
    setup(&mut runner);
    let mut last = 0.0;
    // A constant input settles the tone filter.
    for _ in 0..40 {
        let mut main = vec![vec![input; BLOCK]; 2];
        runner.process_block(&mut main, &[]);
        last = main[0][BLOCK - 1];
    }
    last
}

#[test]
fn every_curve_is_bounded_and_odd() {
    for mode in [Mode::Soft, Mode::Hard, Mode::Fold] {
        for x in [-4.0f32, -1.0, -0.25, 0.0, 0.25, 1.0, 4.0] {
            let y = mode.shape(x);
            assert!((-1.0..=1.0).contains(&y), "{mode:?}({x}) = {y}");
            assert!((y + mode.shape(-x)).abs() < 1e-6, "{mode:?} is odd");
        }
        assert!(
            (mode.shape(0.01) / 0.01 - 1.0).abs() < 0.01,
            "{mode:?} has unit slope at 0"
        );
    }
}

#[test]
fn drive_saturates_and_output_sets_the_level() {
    let loud = run(
        |r| {
            r.set_param("drive", 36.0);
            r.set_param("output", 0.0);
        },
        0.5,
    );
    // tanh of a large input is 1; the tone filter passes DC.
    assert!((loud - 1.0).abs() < 0.01, "{loud}");
    let quiet = run(
        |r| {
            r.set_param("drive", 36.0);
            r.set_param("output", -6.0);
        },
        0.5,
    );
    assert!((quiet - 10f32.powf(-6.0 / 20.0)).abs() < 0.01, "{quiet}");
}

#[test]
fn a_dry_mix_passes_the_input_through() {
    let dry = run(
        |r| {
            r.set_param("mix", 0.0);
            r.set_param("output", 0.0);
        },
        0.3,
    );
    assert!((dry - 0.3).abs() < 1e-5, "{dry}");
}
