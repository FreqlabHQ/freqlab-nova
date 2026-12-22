//! Nova Ducker offline: the sidechain bus drives the gain reduction.

use nova::plugin::offline::OfflineRunner;
use nova_ducker::{
    Ducker,
    nova_generated::{PLUGIN, bus},
};

const SR: f64 = 48_000.0;
const BLOCK: usize = 256;

fn runner() -> OfflineRunner<Ducker> {
    let mut runner = OfflineRunner::<Ducker>::new(&PLUGIN, SR, BLOCK, 2);
    runner.set_param("attack", 1.0);
    runner.set_param("release", 50.0);
    runner
}

/// Runs `blocks` blocks of a constant main signal with `side` on the sidechain; returns
/// the last block's left channel.
fn run(runner: &mut OfflineRunner<Ducker>, blocks: usize, side: f32) -> Vec<f32> {
    let mut main = vec![vec![0.5; BLOCK]; 2];
    for _ in 0..blocks {
        main = vec![vec![0.5; BLOCK]; 2];
        runner.set_aux_input(bus::SIDECHAIN, &[vec![side; BLOCK], vec![side; BLOCK]]);
        runner.process_block(&mut main, &[]);
    }
    main.swap_remove(0)
}

#[test]
fn declares_one_stereo_sidechain_input() {
    assert_eq!(bus::SIDECHAIN, 0);
    assert_eq!(PLUGIN.buses.len(), 1);
    assert_eq!(PLUGIN.buses[0].channels, 2);
}

#[test]
fn a_silent_sidechain_leaves_the_signal_alone() {
    let mut runner = runner();
    let out = run(&mut runner, 20, 0.0);
    assert!(out.iter().all(|s| (s - 0.5).abs() < 1e-6));
}

#[test]
fn a_loud_sidechain_ducks_by_the_ratio_and_recovers() {
    let mut runner = runner();
    // Sidechain at 0 dBFS, threshold -24 dB, ratio 4: 24 dB over → 18 dB of reduction.
    let ducked = run(&mut runner, 40, 1.0);
    let expected = 0.5 * 10f32.powf(-18.0 / 20.0);
    assert!(
        (ducked[BLOCK - 1] - expected).abs() < 0.01,
        "{} vs {expected}",
        ducked[BLOCK - 1]
    );
    assert!((runner.dsp().reduction_db() + 18.0).abs() < 0.2);
    let recovered = run(&mut runner, 200, 0.0);
    assert!(
        (recovered[BLOCK - 1] - 0.5).abs() < 0.01,
        "recovers after release"
    );
}

#[test]
fn listen_outputs_the_sidechain() {
    let mut runner = runner();
    runner.set_param("listen", 1.0);
    let out = run(&mut runner, 2, 0.25);
    assert!(out.iter().all(|s| (s - 0.25).abs() < 1e-6));
}
