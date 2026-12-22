//! The same blocks through the CLAP backend and straight through the plugin core give the
//! same audio and the same output events.

use nova::plugin::testing::core::{
    HostNote, InputEvent, LoadedFormat, OutputEvent, ParamValueEvent,
};
use nova::plugin::testing::{NativeTestHost, TestEvent};
use nova_synth::nova_generated::{PLUGIN, param};

const BLOCK: u32 = 256;

/// One event in both encodings.
struct Both {
    clap: TestEvent,
    native: InputEvent<'static>,
}

fn note_on(time: u32, key: i16, note_id: i32) -> Both {
    Both {
        clap: TestEvent::note_on(time, key, 0.75, note_id),
        native: InputEvent::NoteOn(HostNote {
            time,
            note_id,
            port_index: 0,
            channel: 0,
            key,
            velocity: 0.75,
        }),
    }
}

fn note_off(time: u32, key: i16, note_id: i32) -> Both {
    Both {
        clap: TestEvent::note_off(time, key, note_id),
        native: InputEvent::NoteOff(HostNote {
            time,
            note_id,
            port_index: 0,
            channel: 0,
            key,
            velocity: 0.0,
        }),
    }
}

fn param(time: u32, param_id: u32, value: f64) -> Both {
    Both {
        clap: TestEvent::param(time, param_id, value),
        native: InputEvent::ParamValue(ParamValueEvent {
            time,
            param_id,
            value,
            note_id: -1,
            port_index: -1,
            channel: -1,
            key: -1,
        }),
    }
}

fn midi(time: u32, data: [u8; 3]) -> Both {
    Both {
        clap: TestEvent::Midi { time, data },
        // What every backend does with MIDI 1.0 input.
        native: InputEvent::from_midi1(time, 0, data),
    }
}

/// A chord, a parameter move mid-block, releases, MIDI notes and silence for the tails.
fn script() -> Vec<Vec<Both>> {
    let mut blocks: Vec<Vec<Both>> = (0..40).map(|_| Vec::new()).collect();
    blocks[0] = vec![param(0, param::RELEASE, 0.05), note_on(10, 60, 1)];
    blocks[1] = vec![note_on(0, 64, 2), note_on(128, 67, 3)];
    blocks[3] = vec![param(100, param::RELEASE, 0.2)];
    blocks[5] = vec![note_off(17, 60, 1), note_off(17, 64, 2)];
    blocks[6] = vec![note_off(255, -1, 3)];
    blocks[20] = vec![midi(3, [0x90, 72, 100]), midi(200, [0xb0, 1, 64])];
    blocks[24] = vec![midi(40, [0x80, 72, 0])];
    blocks
}

#[test]
fn clap_and_the_core_play_the_same_block_for_block() {
    let mut clap = nova::test_host!(nova_synth, BLOCK);
    let mut native = NativeTestHost::new(
        nova_synth::__nova_plugin_entry(),
        PLUGIN.id,
        LoadedFormat::Clap,
    )
    .expect("the plugin");
    native.activate(48_000.0, 1, BLOCK).expect("activates");

    let mut sounded = false;
    for (index, block) in script().into_iter().enumerate() {
        let clap_events: Vec<TestEvent> = block.iter().map(|both| both.clap).collect();
        let native_events: Vec<InputEvent<'_>> =
            block.iter().map(|both| both.native.clone()).collect();
        let through_clap = clap.process(BLOCK as usize, &[], &clap_events, None);
        let through_core = native
            .process(BLOCK, &[], &native_events, None)
            .expect("processes");
        assert_eq!(
            through_clap.ports, through_core.ports,
            "block {index}: the same audio"
        );
        sounded |= through_clap.audio[0].iter().any(|sample| *sample != 0.0);
        let core_ends: Vec<(u32, i16, i32)> = native
            .output_events()
            .filter_map(|event| match event {
                OutputEvent::NoteEnd(end) => Some((end.time, end.key, end.note_id)),
                _ => None,
            })
            .collect();
        assert_eq!(
            through_clap.note_ends, core_ends,
            "block {index}: the same note ends"
        );
    }
    assert!(sounded, "the script plays something");
}
