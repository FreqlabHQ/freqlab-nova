//! Hosting Nova's built example plugins through the library: parameters, state, ports,
//! processing (audio, notes, parameter changes from the main thread), latency, the
//! plugin's main-thread callbacks, and hosted plugins as nodes of a graph processing
//! without allocating.

#![expect(
    clippy::expect_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests)"
)]
#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use nova_alloc_check::{CheckingAllocator, assert_no_alloc};
use nova_graph::{
    Connection, Event, EventBuffer, EventKind, Graph, GraphConfig, Node, NodeId, NoteTarget,
};
use nova_plugin_host::{
    ClapInstance, ClapLibrary, HostError, HostInfo, HostRequest, ProcessStatus, Tail,
};

#[global_allocator]
static ALLOCATOR: CheckingAllocator = CheckingAllocator;

const GAIN: &str = "com.freqlab.nova-gain";
const SYNTH: &str = "com.freqlab.nova-synth";
const PROBE: &str = "com.freqlab.nova-latency-probe";
const BLOCK: usize = 256;

/// The example plugins, bundled once per test binary.
fn plugins() -> &'static (PathBuf, PathBuf, PathBuf) {
    static PLUGINS: OnceLock<(PathBuf, PathBuf, PathBuf)> = OnceLock::new();
    PLUGINS.get_or_init(|| {
        let dir = common::scratch("hosting");
        (
            common::gain(&dir),
            common::synth(&dir),
            common::latency_probe(&dir),
        )
    })
}

fn instance(path: &Path, id: &str) -> ClapInstance {
    ClapInstance::load(path, id, &HostInfo::default()).expect("load the plugin")
}

fn param_id(instance: &ClapInstance, name: &str) -> u32 {
    instance
        .params()
        .iter()
        .find(|param| param.name == name)
        .unwrap_or_else(|| panic!("no parameter {name}"))
        .id
}

fn ones(frames: usize) -> Vec<Vec<f32>> {
    vec![vec![1.0; frames]; 2]
}

#[test]
fn a_library_lists_its_plugins_and_refuses_unknown_ids() {
    let library = ClapLibrary::load(&plugins().0).unwrap();
    let descriptors = library.descriptors().unwrap();
    assert_eq!(descriptors.len(), 1);
    assert_eq!(descriptors[0].id, GAIN);
    assert!(descriptors[0].features.iter().any(|f| f == "audio-effect"));
    assert_eq!(library.clap_version().0, 1);
    // A second load of the same file shares the initialised library.
    let again = ClapLibrary::load(&plugins().0).unwrap();
    assert_eq!(again.path(), library.path());
    assert!(matches!(
        ClapInstance::new(&library, "com.example.nope", &HostInfo::default()),
        Err(HostError::UnknownPlugin(_))
    ));
}

#[test]
fn an_effects_ports_parameters_and_text_come_from_the_plugin() {
    let gain = instance(&plugins().0, GAIN);
    assert_eq!(gain.descriptor().name, "Nova Gain");
    let inputs = gain.audio_ports(true);
    let outputs = gain.audio_ports(false);
    assert_eq!(inputs[0].channels, 2);
    assert!(inputs[0].is_main && outputs[0].is_main);
    assert_eq!(outputs[0].channels, 2);
    let params = gain.params();
    let level = params.iter().find(|p| p.name == "Gain").expect("Gain");
    assert!(level.is_automatable());
    assert!(
        params.iter().any(|p| p.is_bypass()),
        "Nova's bypass parameter"
    );
    let minus_six = gain.text_to_param(level.id, "-6 dB").expect("parse -6 dB");
    let text = gain.param_to_text(level.id, minus_six).expect("format");
    assert!(text.contains("-6"), "{text}");
    assert!(gain.has_state());
    assert!(!gain.is_active());
    assert_eq!(
        gain.query_latency(),
        None,
        "latency is only asked of active plugins"
    );
}

#[test]
fn an_effect_processes_audio_and_follows_parameter_changes_from_the_main_thread() {
    let mut gain = instance(&plugins().0, GAIN);
    let level = param_id(&gain, "Gain");
    let minus_six = gain.text_to_param(level, "-6 dB").unwrap();
    // Inactive: flushed at once.
    gain.set_param(level, minus_six).unwrap();
    assert_eq!(gain.param_value(level), Some(minus_six));
    let mut processor = gain.activate(48_000.0, 1, BLOCK as u32).unwrap();
    assert!(gain.is_active());
    assert_eq!(gain.activation(), Some((48_000.0, 1, BLOCK as u32)));
    assert!(matches!(
        gain.activate(48_000.0, 1, 64),
        Err(HostError::Active)
    ));
    let mut out = vec![vec![0.0; BLOCK]; 2];
    let input = ones(BLOCK);
    let events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    let mut run = |processor: &mut nova_plugin_host::ClapProcessor, blocks: usize| {
        for _ in 0..blocks {
            events_out.clear();
            assert_no_alloc(|| {
                processor.process_block(
                    BLOCK,
                    &input,
                    &mut out,
                    (&events_in, &mut events_out),
                    None,
                )
            });
        }
        out[1][BLOCK - 1]
    };
    let level_now = run(&mut processor, 20);
    assert!((level_now - 0.501).abs() < 0.01, "-6 dB: {level_now}");
    // Active: queued, applied at the next block, then smoothed.
    let unity = gain.text_to_param(level, "0 dB").unwrap();
    gain.set_param(level, unity).unwrap();
    let level_now = run(&mut processor, 40);
    assert!((level_now - 1.0).abs() < 0.01, "0 dB: {level_now}");
    assert_ne!(processor.status(), ProcessStatus::Error);
    gain.deactivate(processor).unwrap();
    assert!(!gain.is_active());
    assert_eq!(gain.param_value(level), Some(unity));
}

#[test]
fn state_saved_from_one_instance_restores_another() {
    let mut first = instance(&plugins().0, GAIN);
    let level = param_id(&first, "Gain");
    let value = first.text_to_param(level, "-12 dB").unwrap();
    first.set_param(level, value).unwrap();
    let state = first.save_state().unwrap();
    assert!(!state.is_empty());
    let mut second = instance(&plugins().0, GAIN);
    assert_ne!(second.param_value(level), Some(value));
    second.load_state(&state).unwrap();
    assert_eq!(second.param_value(level), Some(value));
    assert!(
        second.load_state(b"garbage").is_err(),
        "the plugin refuses bad state"
    );
}

#[test]
fn an_instrument_plays_clap_notes_and_midi_and_reports_note_ends() {
    let mut synth = instance(&plugins().1, SYNTH);
    assert!(
        synth.audio_ports(true).is_empty(),
        "an instrument has no audio input"
    );
    assert!(!synth.note_ports(true).is_empty());
    assert!(synth.note_ports(true)[0].supported_dialects != 0);
    let mut processor = synth.activate(48_000.0, 1, BLOCK as u32).unwrap();
    let mut out = vec![vec![0.0; BLOCK]; 2];
    let mut events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    let mut peak_of = |processor: &mut nova_plugin_host::ClapProcessor,
                       events: &[Event],
                       blocks: usize,
                       note_ends: &mut usize| {
        let mut peak = 0.0_f32;
        for block in 0..blocks {
            events_in.clear();
            if block == 0 {
                events.iter().for_each(|event| {
                    events_in.push(*event);
                });
            }
            events_out.clear();
            assert_no_alloc(|| {
                processor.process_block(BLOCK, &[], &mut out, (&events_in, &mut events_out), None)
            });
            peak = out.iter().flatten().fold(peak, |peak, x| peak.max(x.abs()));
            *note_ends += events_out
                .iter()
                .filter(|event| matches!(event.kind, EventKind::NoteEnd { .. }))
                .count();
        }
        peak
    };
    let mut ends = 0;
    let note = NoteTarget {
        note_id: 42,
        ..NoteTarget::key(60)
    };
    let on = Event {
        time: 10,
        kind: EventKind::NoteOn {
            note,
            velocity: 0.9,
        },
    };
    assert!(
        peak_of(&mut processor, &[on], 8, &mut ends) > 0.01,
        "a CLAP note sounds"
    );
    let off = Event {
        time: 0,
        kind: EventKind::NoteOff {
            note,
            velocity: 0.0,
        },
    };
    // Long enough for the release to finish.
    peak_of(&mut processor, &[off], 400, &mut ends);
    assert!(ends >= 1, "the synth reported the voice's end");
    let quiet = peak_of(&mut processor, &[], 2, &mut ends);
    assert!(quiet < 1e-4, "silent after the release: {quiet}");
    let midi = Event {
        time: 0,
        kind: EventKind::Midi {
            port: 0,
            data: [0x90, 64, 100],
        },
    };
    assert!(
        peak_of(&mut processor, &[midi], 8, &mut ends) > 0.01,
        "a MIDI note sounds"
    );
    drop(processor);
    assert!(
        !synth.is_active(),
        "dropping the processor deactivated the plugin"
    );
}

#[test]
fn latency_is_reported_at_activation_and_the_main_thread_side_runs() {
    let mut probe = instance(&plugins().2, PROBE);
    assert!(!probe.has_gui(), "the probe has no editor");
    let frames = param_id(&probe, "Latency");
    let value = probe.text_to_param(frames, "100").unwrap();
    probe.set_param(frames, value).unwrap();
    let processor = probe.activate(48_000.0, 1, BLOCK as u32).unwrap();
    assert_eq!(processor.latency(), 100);
    assert_eq!(probe.query_latency(), Some(100));
    // The probe reports no tail: CLAP's 0 samples.
    assert_eq!(probe.tail(), Some(Tail::None));
    // Nova's main-thread side idles through host.request_callback; poll serves it.
    for _ in 0..10 {
        let requests = probe.poll();
        assert!(!requests.contains(&HostRequest::Restart), "{requests:?}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    drop(processor);
}

#[test]
fn hosted_plugins_run_as_graph_nodes_with_their_latency_compensated() {
    // input ─┬─ Latency Probe (100) ─ Gain (-6 dB) ─┬─ output L
    //        └─────────────────────────────────────┴─ output R (compensated by 100)
    // and events ─ Synth ─ output L.
    let mut probe = instance(&plugins().2, PROBE);
    let frames = param_id(&probe, "Latency");
    let value = probe.text_to_param(frames, "100").unwrap();
    probe.set_param(frames, value).unwrap();
    let mut gain = instance(&plugins().0, GAIN);
    let level = param_id(&gain, "Gain");
    let minus_six = gain.text_to_param(level, "-6 dB").unwrap();
    gain.set_param(level, minus_six).unwrap();
    let mut synth = instance(&plugins().1, SYNTH);

    let (mut graph, mut processor) = Graph::new(GraphConfig::new(48_000.0, BLOCK));
    let probe_node = graph.add_node(probe.activate(48_000.0, 1, BLOCK as u32).unwrap());
    let gain_node = graph.add_node(gain.activate(48_000.0, 1, BLOCK as u32).unwrap());
    let synth_node = graph.add_node(synth.activate(48_000.0, 1, BLOCK as u32).unwrap());
    assert_eq!(graph.node_info(probe_node).unwrap().latency, 100);
    assert_eq!(graph.node_info(gain_node).unwrap().name, "Nova Gain");
    graph.connect_audio(NodeId::INPUT, probe_node).unwrap();
    graph.connect_audio(probe_node, gain_node).unwrap();
    graph
        .connect(Connection::audio(gain_node, 0, NodeId::OUTPUT, 0))
        .unwrap();
    graph
        .connect(Connection::audio(NodeId::INPUT, 0, NodeId::OUTPUT, 1))
        .unwrap();
    graph
        .connect(Connection::events(NodeId::INPUT, synth_node))
        .unwrap();
    assert_eq!(graph.commit(), 100);

    let total = BLOCK * 8;
    let mut impulse = vec![vec![0.0_f32; total]; 2];
    impulse[0][300] = 1.0;
    let mut left = Vec::new();
    let mut right = Vec::new();
    let mut input = vec![vec![0.0; BLOCK]; 2];
    let mut output = vec![vec![0.0; BLOCK]; 2];
    let events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    for block in 0..total / BLOCK {
        for (to, from) in input.iter_mut().zip(&impulse) {
            to.copy_from_slice(&from[block * BLOCK..(block + 1) * BLOCK]);
        }
        events_out.clear();
        assert_no_alloc(|| {
            processor.process_block(
                BLOCK,
                &input,
                &mut output,
                (&events_in, &mut events_out),
                None,
            )
        });
        left.extend_from_slice(&output[0]);
        right.extend_from_slice(&output[1]);
    }
    let peak = |samples: &[f32]| {
        samples
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
            .map(|(index, value)| (index, *value))
            .unwrap()
    };
    let (at, value) = peak(&left);
    assert_eq!(at, 400, "through the probe's 100 samples");
    assert!((value - 0.501).abs() < 0.01, "and the gain: {value}");
    assert_eq!(peak(&right), (400, 1.0), "the dry path is delayed to match");

    // Removing a node hands its processor back to be dropped here, which deactivates it.
    graph.remove_node(synth_node).unwrap();
    graph.commit();
    events_out.clear();
    processor.process_block(
        BLOCK,
        &input,
        &mut output,
        (&events_in, &mut events_out),
        None,
    );
    graph.poll();
    assert!(!synth.is_active());
    assert!(gain.is_active());
    drop(processor);
    drop(graph);
    assert!(!gain.is_active() && !probe.is_active());
}

#[test]
fn a_plugin_that_answers_tail_sleeps_once_its_tail_has_rung_out() {
    let mut synth = instance(&plugins().1, SYNTH);
    let mut processor = synth.activate(48_000.0, 1, BLOCK as u32).unwrap();
    let outputs: usize = synth
        .audio_ports(false)
        .iter()
        .map(|port| port.channels as usize)
        .sum();
    let mut out = vec![vec![0.0_f32; BLOCK]; outputs];
    let mut events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    let mut statuses = Vec::new();
    for block in 0..400 {
        events_in.clear();
        let key = NoteTarget::key(60);
        match block {
            0 => events_in.push(Event {
                time: 0,
                kind: EventKind::NoteOn {
                    note: key,
                    velocity: 1.0,
                },
            }),
            4 => events_in.push(Event {
                time: 0,
                kind: EventKind::NoteOff {
                    note: key,
                    velocity: 0.0,
                },
            }),
            _ => true,
        };
        events_out.clear();
        assert_no_alloc(|| {
            processor.process_block(BLOCK, &[], &mut out, (&events_in, &mut events_out), None)
        });
        statuses.push(processor.status());
    }
    let tail = match synth.tail() {
        Some(Tail::Samples(samples)) => samples as usize,
        other => panic!("the synth reports a finite tail: {other:?}"),
    };
    assert!(tail > 0);
    let first_sleep = statuses
        .iter()
        .position(|status| *status == ProcessStatus::Sleep)
        .expect("it went to sleep");
    assert!(
        statuses[5..first_sleep].contains(&ProcessStatus::Tail),
        "{statuses:?}"
    );
    // Not before the tail after the last event (the note off at block 4) had elapsed.
    assert!(
        (first_sleep - 4) * BLOCK >= tail,
        "slept at block {first_sleep}, tail {tail} samples"
    );
    assert!(
        statuses[first_sleep..]
            .iter()
            .all(|s| *s == ProcessStatus::Sleep)
    );
    // A note wakes it.
    events_in.clear();
    events_in.push(Event {
        time: 0,
        kind: EventKind::NoteOn {
            note: NoteTarget::key(64),
            velocity: 1.0,
        },
    });
    events_out.clear();
    processor.process_block(BLOCK, &[], &mut out, (&events_in, &mut events_out), None);
    assert_ne!(processor.status(), ProcessStatus::Sleep);
}
