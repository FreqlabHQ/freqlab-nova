//! Nova Spectral offline, on the layouts its plugin.toml takes.

use nova::plugin::offline::OfflineRunner;
use nova::plugin::testing::peak;
use nova_spectral::{Spectral, nova_generated::PLUGIN};

#[test]
fn a_mono_instance_is_processed_and_delayed_by_the_reported_latency() {
    let mut runner = OfflineRunner::<Spectral>::new(&PLUGIN, 48_000.0, 512, 1);
    let latency = 2048;
    let tone: Vec<f32> = (0..latency * 3)
        .map(|n| 0.5 * (std::f32::consts::TAU * 1_000.0 * n as f32 / 48_000.0).sin())
        .collect();
    let (output, _) = runner.render(std::slice::from_ref(&tone), &[], false);
    // Nothing comes out before the STFT's delay has passed: the dry tone would.
    assert!(peak(&output[0][..latency - 512]) < 1e-3);
    // After it, the loud tone is back, late by exactly the latency.
    let (late, dry) = (&output[0][latency * 2..], &tone[latency..latency * 2]);
    let error = late
        .iter()
        .zip(dry)
        .fold(0.0_f32, |most, (a, b)| most.max((a - b).abs()));
    assert!(error < 0.01, "{error}");
}
