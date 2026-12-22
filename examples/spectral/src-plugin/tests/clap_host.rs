//! Nova Spectral through its real CLAP entry: it reports the STFT's latency, passes a
//! loud tone delayed by exactly that, gates quiet ones, and its cutoff removes a tone
//! above it.

use nova::plugin::testing::{ClapTestHost, TestEvent, peak};
use nova_spectral::nova_generated::param;

fn host() -> ClapTestHost {
    nova::plugin::test_host!(nova_spectral)
}

fn tone(hz: f32, amplitude: f32, start: usize, len: usize) -> Vec<f32> {
    (start..start + len)
        .map(|n| amplitude * (std::f32::consts::TAU * hz * n as f32 / 48_000.0).sin())
        .collect()
}

/// Runs `blocks` blocks of 512 of `hz` at `amplitude` on both channels, with `events`
/// in the first block; returns the left output.
fn run(
    host: &mut ClapTestHost,
    hz: f32,
    amplitude: f32,
    blocks: usize,
    events: &[TestEvent],
) -> Vec<f32> {
    let mut out = Vec::new();
    for b in 0..blocks {
        let input = tone(hz, amplitude, b * 512, 512);
        let block = host.process(
            512,
            &[input.clone(), input],
            if b == 0 { events } else { &[] },
            None,
        );
        out.extend_from_slice(&block.audio[0]);
    }
    out
}

#[test]
fn reports_its_latency_and_passes_a_loud_tone_delayed_by_it() {
    let mut host = host();
    assert_eq!(host.latency(), Some(2048));
    // 1500 Hz at -6 dB, well above the -60 dB threshold.
    let out = run(&mut host, 1_500.0, 0.5, 24, &[]);
    let expected = tone(1_500.0, 0.5, 0, out.len());
    for n in 6_000..out.len() {
        assert!(
            (out[n] - expected[n - 2048]).abs() < 2e-3,
            "sample {n}: {} vs {}",
            out[n],
            expected[n - 2048]
        );
    }
}

#[test]
fn quiet_tones_are_gated_and_the_cutoff_removes_high_ones() {
    let mut first = host();
    // -70 dB is under the -60 dB threshold.
    let quiet = run(&mut first, 1_500.0, 10f32.powf(-70.0 / 20.0), 16, &[]);
    assert!(quiet[6_000..].iter().all(|x| x.abs() < 1e-5), "gated");
    // A loud 8 kHz tone with the cutoff at 2 kHz is removed. The test host sends
    // normalised values: 2 kHz is halfway along the 200 Hz..20 kHz log taper.
    let mut host = host();
    let high = run(
        &mut host,
        8_000.0,
        0.5,
        16,
        &[TestEvent::param(0, param::CUTOFF, 0.5)],
    );
    let level = peak(&high[6_000..]);
    assert!(level < 1e-3, "8 kHz above a 2 kHz cutoff: {level}");
}
