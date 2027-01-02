//! The rack's processor: a macro's value reaches its slot's plugin through the slot's own
//! parameter lane, not the graph's events; a learnt MIDI controller moves its macro; and
//! an empty rack passes the host's notes back out only where an effect would.

use std::sync::atomic::Ordering;

use nova_plugin_api::{
    ActiveProcessor, AudioPortBuffer, AudioProcessBuffer, EventBuffer, EventLists, HostNote,
    InputEvent, InputEvents, MidiEvent, OutputEvent, OutputEvents, ParamValueEvent, ProcessContext,
};

use super::RackProcessor;
use crate::rack::shared::{Shared, Start, Wanted};
use crate::rack::testing::{MACROS, SPEC, rack};
use crate::rack::{RackKind, RackSpec};
use crate::slot::Slot;
use crate::slot_graph::SlotId;
use crate::testing::{GAIN, example, helper, scratch};

/// The rack's first slot, the one it starts with.
const FIRST: SlotId = SlotId::FIRST;

const BLOCK: usize = 256;
/// Nova Gain's `gain`. Its CLAP value runs 0..1 over its taper.
const GAIN_DB: u32 = 0x1b54_26fe;

/// What the host heard from one block.
struct Heard {
    /// The parameter values the rack told of.
    params: Vec<(u32, f64)>,
    /// The notes (on or off) and MIDI messages it sent.
    notes: usize,
    /// The main output's left channel.
    left: Vec<f32>,
}

/// One block of silence through `processor`, with `events` from the host; the parameter
/// values it told the host of.
fn run(processor: &mut RackProcessor, events: &[InputEvent<'_>]) -> Vec<(u32, f64)> {
    block(processor, events, 0.0).params
}

/// One block through `processor` with `input` on every input channel and `events` from
/// the host.
fn block(processor: &mut RackProcessor, events: &[InputEvent<'_>], input: f32) -> Heard {
    // The rack's main input and sidechain, two channels each, and its main output.
    let mut inputs = vec![vec![input; BLOCK]; 4];
    let mut outputs = vec![vec![0.0_f32; BLOCK]; 2];
    let mut input_channels: Vec<*mut f32> = inputs.iter_mut().map(|c| c.as_mut_ptr()).collect();
    let mut output_channels: Vec<*mut f32> = outputs.iter_mut().map(|c| c.as_mut_ptr()).collect();
    let port = |channels: &mut [*mut f32]| AudioPortBuffer {
        data32: channels.as_mut_ptr(),
        data64: std::ptr::null_mut(),
        channel_count: channels.len() as u32,
        latency: 0,
        constant_mask: 0,
    };
    let (main, sidechain) = input_channels.split_at_mut(2);
    let input_ports = [port(main), port(sidechain)];
    let mut output_ports = [port(&mut output_channels)];
    // SAFETY: every channel pointer points at a buffer of `BLOCK` samples owned by this
    // function and alive for the call, and no two buffers overlap.
    let audio = unsafe {
        AudioProcessBuffer::from_raw_buffers(&input_ports, &mut output_ports, BLOCK as u32)
    }
    .expect("valid buffers");
    let mut answered = EventBuffer::with_capacity(64, 0);
    let events = EventLists {
        input: InputEvents::from_slice(events),
        output: OutputEvents::from_buffer(&mut answered),
    };
    processor
        .process(ProcessContext::new(BLOCK as u32, audio, events, None))
        .expect("processed");
    let params = answered
        .iter()
        .filter_map(|event| match event {
            OutputEvent::ParamValue(change) => Some((change.param_id, change.value)),
            _ => None,
        })
        .collect();
    let notes = answered
        .iter()
        .filter(|event| {
            matches!(
                event,
                OutputEvent::NoteOn(_) | OutputEvent::NoteOff(_) | OutputEvent::Midi(_)
            )
        })
        .count();
    Heard {
        params,
        notes,
        left: outputs[0].clone(),
    }
}

/// Gain's `gain` as its plugin has it now.
fn gain(shared: &Shared) -> Option<f64> {
    shared
        .with_main(|main, _| {
            main.slot()
                .and_then(Slot::plugin)
                .and_then(|plugin| plugin.param_value(GAIN_DB))
        })
        .flatten()
}

/// A rack hosting Nova Gain with macro 0 mapped to its gain, active, and its processor.
fn gain_processor(test: &str) -> (std::sync::Arc<Shared>, RackProcessor) {
    let (shared, _, _) = rack(&SPEC, test);
    let described = example(&scratch(&format!("{test}-bundle")), &GAIN);
    shared
        .with_main(|main, shared| {
            main.slot_mut().unwrap().options_mut().helper = Ok(helper());
            main.installed.catalog_mut().add(described.clone());
            main.load(
                shared,
                FIRST,
                Wanted::plugin(&described.identifier(), None),
                Start::Pick,
            )
            .expect("loads");
            let slot = main.selected.expect("a slot");
            let info = main
                .slot()
                .and_then(Slot::plugin)
                .and_then(|plugin| plugin.params().into_iter().find(|p| p.id == GAIN_DB))
                .expect("Gain's gain");
            let current = main
                .slot()
                .and_then(Slot::plugin)
                .unwrap()
                .param_value(GAIN_DB);
            main.macros.map(0, slot, &info, current);
            main.sync_macros(shared);
        })
        .unwrap();
    let layout = shared.layout().clone();
    let (graph, _) = shared
        .try_main(|main, shared| main.activate(shared, &layout, 48_000.0, BLOCK as u32))
        .unwrap();
    shared.active.store(true, Ordering::Release);
    let processor = RackProcessor::new(shared.clone(), graph, None, &layout, BLOCK);
    (shared, processor)
}

#[test]
fn a_macro_reaches_its_slots_plugin_through_the_processor() {
    let (shared, mut processor) = gain_processor("processor-macro");

    let wanted = shared.macros[0]
        .plain_at(0.25)
        .expect("the macro drives Gain")
        .value;
    assert_ne!(gain(&shared), Some(wanted), "not there before the block");
    let macro_0 = InputEvent::ParamValue(ParamValueEvent {
        time: 10,
        param_id: MACROS[0],
        value: 0.25,
        note_id: -1,
        port_index: -1,
        channel: -1,
        key: -1,
    });
    run(&mut processor, &[macro_0]);
    for _ in 0..4 {
        run(&mut processor, &[]);
        shared.on_main_thread();
    }
    assert_eq!(gain(&shared), Some(wanted));

    drop(processor);
    shared.deactivate();
}

#[test]
fn a_learnt_controller_moves_its_macro_and_the_host_hears_of_it() {
    let (shared, mut processor) = gain_processor("processor-learn");
    let cc = |value| {
        InputEvent::Midi(MidiEvent {
            time: 5,
            port_index: 0,
            data: [0xB2, 74, value],
        })
    };
    // Not learnt yet: the controller goes on to the plugin, the macro stays.
    assert!(run(&mut processor, &[cc(127)]).is_empty());
    shared.midi_learn.learn(0);
    let told = run(&mut processor, &[cc(127)]);
    assert_eq!(told, [(MACROS[0], 1.0)]);
    assert_eq!(shared.macros[0].value.get(), 1.0);
    assert_eq!(shared.midi_learn.learning(), None);
    let told = run(&mut processor, &[cc(0)]);
    assert_eq!(told, [(MACROS[0], 0.0)]);
    let wanted = shared.macros[0].plain_at(0.0).expect("mapped").value;
    for _ in 0..4 {
        run(&mut processor, &[]);
        shared.on_main_thread();
    }
    assert_eq!(gain(&shared), Some(wanted), "the macro drove Gain");
    drop(processor);
    shared.deactivate();
}

static INSTRUMENT: RackSpec = RackSpec {
    kind: RackKind::Instrument,
    ..SPEC
};

static NOTE_EFFECT: RackSpec = RackSpec {
    kind: RackKind::NoteEffect,
    ..SPEC
};

#[test]
fn an_empty_instrument_rack_sends_nothing_where_an_empty_effect_passes_notes_through() {
    let note = [InputEvent::NoteOn(HostNote {
        time: 3,
        note_id: -1,
        port_index: 0,
        channel: 0,
        key: 60,
        velocity: 0.8,
    })];
    for (spec, through) in [(&INSTRUMENT, false), (&NOTE_EFFECT, true), (&SPEC, true)] {
        let (shared, _, _) = rack(spec, &format!("processor-empty-{:?}", spec.kind));
        let layout = shared.layout().clone();
        let (graph, _) = shared
            .try_main(|main, shared| main.activate(shared, &layout, 48_000.0, BLOCK as u32))
            .unwrap();
        shared.active.store(true, Ordering::Release);
        let mut processor = RackProcessor::new(shared.clone(), graph, None, &layout, BLOCK);
        let heard = block(&mut processor, &note, 0.5);
        assert_eq!(heard.notes, usize::from(through), "{:?}", spec.kind);
        if spec.kind == RackKind::Instrument {
            assert!(heard.left.iter().all(|s| *s == 0.0), "nor its audio input");
        }
        assert_eq!(block(&mut processor, &[], 0.5).notes, 0, "nothing after");
        drop(processor);
        shared.deactivate();
    }
}
