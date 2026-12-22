//! Audio and sample-accurate parameter changes through the CLAP backend and straight through
//! the plugin core give the same output, block for block.

use nova::plugin::testing::core::{InputEvent, LoadedFormat, ParamValueEvent};
use nova::plugin::testing::{NativeTestHost, TestEvent};
use nova_gain::nova_generated::{PLUGIN, param};

const BLOCK: u32 = 128;

/// A deterministic stereo signal, different in each channel and block.
fn input(block: usize) -> Vec<Vec<f32>> {
    (0..2)
        .map(|channel| {
            (0..BLOCK as usize)
                .map(|frame| {
                    let n = (block * BLOCK as usize + frame) as f32;
                    (n * 0.05 + channel as f32).sin() * 0.5
                })
                .collect()
        })
        .collect()
}

#[test]
fn gain_changes_land_on_the_same_samples_through_clap_and_the_core() {
    let mut clap = nova::test_host!(nova_gain, BLOCK);
    let mut native = NativeTestHost::new(
        nova_gain::__nova_plugin_entry(),
        PLUGIN.id,
        LoadedFormat::Clap,
    )
    .expect("the plugin");
    native.activate(48_000.0, 1, BLOCK).expect("activates");

    // Gain moves at the start, mid-block twice in one block, and at the last sample.
    let moves: [&[(u32, f64)]; 6] = [
        &[(0, -6.0)],
        &[],
        &[(17, 3.0), (90, -12.0)],
        &[],
        &[(127, 0.0)],
        &[],
    ];
    for (index, moves) in moves.iter().enumerate() {
        let clap_events: Vec<TestEvent> = moves
            .iter()
            .map(|&(time, value)| TestEvent::param(time, param::GAIN, value))
            .collect();
        let native_events: Vec<InputEvent<'_>> = moves
            .iter()
            .map(|&(time, value)| {
                InputEvent::ParamValue(ParamValueEvent {
                    time,
                    param_id: param::GAIN,
                    value,
                    note_id: -1,
                    port_index: -1,
                    channel: -1,
                    key: -1,
                })
            })
            .collect();
        let audio = input(index);
        let through_clap = clap.process(BLOCK as usize, &audio, &clap_events, None);
        let through_core = native
            .process(BLOCK, &[audio], &native_events, None)
            .expect("processes");
        assert_eq!(
            through_clap.ports, through_core.ports,
            "block {index}: the same audio"
        );
        assert!(through_core.ports[0][0].iter().any(|sample| *sample != 0.0));
    }
}
