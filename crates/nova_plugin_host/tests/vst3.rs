//! Hosting Nova's own VST3 builds (Gain and Synth, from `nova build`) through the VST3
//! SDK's hosting helpers: scanning in a child process, parameters and their text, state,
//! buses, programs, notes, and a VST3 plugin as a graph node processing without the host
//! side allocating. Skipped (with a note) when the bundles haven't been built.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests)"
)]
#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

mod common;

use nova_alloc_check::{CheckingAllocator, assert_no_alloc};
use nova_graph::{
    Connection, Event, EventBuffer, EventKind, Graph, GraphConfig, Node, NodeId, NoteTarget,
};
use nova_plugin_host::vst3::{Vst3Instance, Vst3Module};
use nova_plugin_host::{HostError, PluginFormat, Precision, Scanner};

#[global_allocator]
static ALLOCATOR: CheckingAllocator = CheckingAllocator;

const BLOCK: usize = 256;

fn gain_bundle() -> Option<std::path::PathBuf> {
    common::wrapped_bundle("gain", "Nova Gain", "vst3")
}

fn synth_bundle() -> Option<std::path::PathBuf> {
    common::wrapped_bundle("synth", "Nova Synth", "vst3")
}

fn param(instance: &Vst3Instance, name: &str) -> u32 {
    instance
        .params()
        .into_iter()
        .find(|p| p.name == name)
        .unwrap_or_else(|| panic!("no parameter {name}"))
        .id
}

#[test]
fn a_vst3_module_lists_its_class_and_the_scanner_child_describes_it() {
    let Some(path) = gain_bundle() else { return };
    let module = Vst3Module::load(&path).unwrap();
    let classes = module.classes();
    assert_eq!(classes.len(), 1);
    assert_eq!(classes[0].name, "Nova Gain");
    assert_eq!(classes[0].vendor, "Freqlab");
    assert!(
        classes[0].subcategories.iter().any(|c| c == "Fx"),
        "{:?}",
        classes[0].subcategories
    );
    assert_eq!(classes[0].id().len(), 32);
    let found = common::scanner().scan(&path).expect("scan in the child");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].format, PluginFormat::Vst3);
    assert_eq!(found[0].id, classes[0].id());
    let ports = found[0].ports.as_ref().expect("instantiated");
    assert_eq!(ports.audio_inputs.first(), Some(&2));
    assert_eq!(ports.audio_outputs.first(), Some(&2));
    assert!(ports.params >= 2);
}

#[test]
fn a_vst3_effect_processes_audio_with_parameters_text_and_state() {
    let Some(path) = gain_bundle() else { return };
    let mut gain = Vst3Instance::load(&path, None).unwrap();
    assert_eq!(gain.bus_channels(true), [2]);
    assert_eq!(gain.bus_channels(false), [2]);
    assert!(gain.buses(false)[0].is_main);
    assert_eq!(gain.bus_arrangement(false, 0), Some(0b11), "stereo");
    let level = param(&gain, "Gain");
    let minus_six = gain.text_to_param(level, "-6 dB").expect("parse");
    let text = gain.param_to_text(level, minus_six).expect("format");
    assert!(text.contains("-6"), "{text}");
    // Plain values are whatever units the plugin's controller uses; they round-trip.
    let plain = gain.param_to_plain(level, minus_six);
    assert!((gain.param_to_normalized(level, plain) - minus_six).abs() < 1e-6);
    gain.set_param(level, minus_six).unwrap();
    assert!((gain.param_value(level) - minus_six).abs() < 1e-9);
    if !gain.supports_double_precision() {
        assert!(matches!(
            gain.set_precision(Precision::F64),
            Err(HostError::Unsupported(_))
        ));
    }
    assert!(gain.has_gui());

    let mut processor = gain.activate(48_000.0, BLOCK as u32).unwrap();
    assert!(matches!(
        gain.activate(48_000.0, BLOCK as u32),
        Err(HostError::Active)
    ));
    assert_eq!(processor.latency(), 0);
    let input = vec![vec![1.0_f32; BLOCK]; 2];
    let mut output = vec![vec![0.0_f32; BLOCK]; 2];
    let events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    for _ in 0..40 {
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
    }
    assert_eq!(processor.process_errors(), 0);
    let level_now = output[1][BLOCK - 1];
    assert!((level_now - 0.501).abs() < 0.01, "-6 dB: {level_now}");
    gain.poll();
    let state = gain.save_state().unwrap();
    drop(processor);
    assert!(!gain.is_active());

    let mut other = Vst3Instance::load(&path, None).unwrap();
    assert!((other.param_value(level) - minus_six).abs() > 0.01);
    other.load_state(&state).unwrap();
    assert!((other.param_value(level) - minus_six).abs() < 1e-6);
    assert!(other.load_state(b"garbage").is_err());
}

#[test]
fn a_vst3_effect_is_configured_to_5_1_and_7_1_4_by_speaker_arrangement() {
    let Some(path) = gain_bundle() else { return };
    let mut gain = Vst3Instance::load(&path, None).unwrap();
    common::gain_takes_surround_layouts(&mut gain, true);
    // A map out of VST3's speaker order (Logic's 7.1, side pair first) has no arrangement.
    let logic = nova_plugin_host::PortLayout::Surround(vec![0, 1, 2, 3, 9, 10, 4, 5]);
    assert!(matches!(
        gain.configure_ports(&common::main_ports(8, logic)),
        Err(HostError::InvalidArgument(_))
    ));
    assert_eq!(gain.bus_arrangement(false, 0), Some(0b11), "still stereo");
}

#[test]
fn a_vst3_instrument_plays_notes_and_lists_its_programs() {
    let Some(path) = synth_bundle() else { return };
    let mut synth = Vst3Instance::load(&path, None).unwrap();
    assert!(synth.info().is_instrument());
    assert!(synth.bus_channels(true).is_empty());
    assert_eq!(synth.programs(), ["Warm Pad", "Pluck", "Sub Bass"]);
    synth.select_program(2).unwrap();
    assert!(synth.select_program(9).is_err());
    let mut processor = synth.activate(48_000.0, BLOCK as u32).unwrap();
    let mut output = vec![vec![0.0_f32; BLOCK]; 4];
    let mut events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    let mut peak = 0.0_f32;
    for block in 0..8 {
        events_in.clear();
        if block == 0 {
            events_in.push(Event {
                time: 0,
                kind: EventKind::NoteOn {
                    note: NoteTarget::key(60),
                    velocity: 0.9,
                },
            });
        }
        events_out.clear();
        assert_no_alloc(|| {
            processor.process_block(BLOCK, &[], &mut output, (&events_in, &mut events_out), None)
        });
        peak = output.iter().flatten().fold(peak, |p, x| p.max(x.abs()));
    }
    assert!(peak > 0.01, "the synth sounds: {peak}");
    // Loading the selected program happens on the wrapper's main-thread timer: the
    // `editor` test (on the main thread) checks it.
}

#[test]
fn resetting_a_vst3_node_ends_the_notes_it_holds() {
    let Some(path) = synth_bundle() else { return };
    let mut synth = Vst3Instance::load(&path, None).unwrap();
    let mut processor = synth.activate(48_000.0, BLOCK as u32).unwrap();
    let mut output = vec![vec![0.0_f32; BLOCK]; 4];
    let mut events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    // Before any block there is nothing to end.
    Node::reset(&mut processor);
    events_in.push(Event {
        time: 0,
        kind: EventKind::NoteOn {
            note: NoteTarget::key(60),
            velocity: 0.9,
        },
    });
    let mut peak = |processor: &mut nova_plugin_host::vst3::Vst3Processor, events: &EventBuffer| {
        let mut peak = 0.0_f32;
        for _ in 0..8 {
            events_out.clear();
            processor.process_block(BLOCK, &[], &mut output, (events, &mut events_out), None);
            peak = output.iter().flatten().fold(peak, |p, x| p.max(x.abs()));
        }
        peak
    };
    let held = peak(&mut processor, &events_in);
    assert!(held > 0.01, "the held note sounds: {held}");
    events_in.clear();
    let still_held = peak(&mut processor, &events_in);
    assert!(still_held > 0.01, "and goes on sounding: {still_held}");

    assert_no_alloc(|| Node::reset(&mut processor));
    let after = peak(&mut processor, &events_in);
    assert!(after < 1e-4, "the note ended with the reset: {after}");
}

#[test]
fn a_vst3_plugin_runs_as_a_graph_node() {
    let Some(path) = gain_bundle() else { return };
    let mut gain = Vst3Instance::load(&path, None).unwrap();
    let level = param(&gain, "Gain");
    let value = gain.text_to_param(level, "-12 dB").unwrap();
    gain.set_param(level, value).unwrap();
    let (mut graph, mut processor) = Graph::new(GraphConfig::new(48_000.0, BLOCK));
    let node = graph.add_node(gain.activate(48_000.0, BLOCK as u32).unwrap());
    assert_eq!(graph.node_info(node).unwrap().name, "Nova Gain");
    graph.connect_audio(NodeId::INPUT, node).unwrap();
    graph.connect_audio(node, NodeId::OUTPUT).unwrap();
    graph
        .connect(Connection::events(NodeId::INPUT, node))
        .unwrap();
    graph.commit();
    let input = vec![vec![1.0_f32; BLOCK]; 2];
    let mut output = vec![vec![0.0_f32; BLOCK]; 2];
    let events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    for _ in 0..40 {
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
    }
    assert!(
        (output[0][BLOCK - 1] - 0.251).abs() < 0.01,
        "{}",
        output[0][BLOCK - 1]
    );
    drop(processor);
    drop(graph);
    assert!(!gain.is_active());
}

/// Zero crossings of channel 0 over `blocks` blocks after a note, with `controls` sent
/// first as MIDI 1.0 (a stand-in for pitch, as the VST3 regression host measures it).
fn crossings(path: &std::path::Path, controls: &[[u8; 3]], blocks: usize) -> usize {
    let mut synth = Vst3Instance::load(path, None).unwrap();
    let mut processor = synth.activate(48_000.0, BLOCK as u32).unwrap();
    let mut output = vec![vec![0.0_f32; BLOCK]; 4];
    let mut events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    let mut count = 0;
    let mut last = 0.0_f32;
    for block in 0..blocks {
        events_in.clear();
        if block == 0 {
            for data in controls {
                events_in.push(Event {
                    time: 0,
                    kind: EventKind::Midi {
                        port: 0,
                        data: *data,
                    },
                });
            }
            events_in.push(Event {
                time: 0,
                kind: EventKind::Midi {
                    port: 0,
                    data: [0x90, 57, 100],
                },
            });
        }
        events_out.clear();
        assert_no_alloc(|| {
            processor.process_block(BLOCK, &[], &mut output, (&events_in, &mut events_out), None)
        });
        for &x in &output[0] {
            if (last < 0.0 && x >= 0.0) || (last >= 0.0 && x < 0.0) {
                count += 1;
            }
            if x != 0.0 {
                last = x;
            }
        }
    }
    count
}

#[test]
fn midi_controllers_and_pitch_bend_reach_a_vst3_through_its_midi_mapping() {
    use nova_plugin_host::vst3::{CHANNEL_PRESSURE, PITCH_BEND};
    let Some(path) = synth_bundle() else { return };
    let synth = Vst3Instance::load(&path, None).unwrap();
    assert!(
        synth.midi_mapping(0, PITCH_BEND).is_some(),
        "pitch bend is mapped"
    );
    assert!(
        synth.midi_mapping(0, 1).is_some(),
        "the mod wheel is mapped"
    );
    assert!(
        synth.midi_mapping(0, CHANNEL_PRESSURE).is_some(),
        "pressure is mapped"
    );
    let plain = crossings(&path, &[], 48);
    // Full bend up on channel 0 (14-bit 0x3FFF).
    let bent = crossings(&path, &[[0xE0, 0x7F, 0x7F]], 48);
    assert!(bent > plain + plain / 20, "{plain} plain, {bent} bent");
}

fn arp_bundle() -> Option<std::path::PathBuf> {
    common::wrapped_bundle("arp", "Nova Arp", "vst3")
}

/// Runs `blocks` blocks of `processor` with `first` sent in the first, collecting what it
/// sends back.
fn run_events(
    processor: &mut nova_plugin_host::vst3::Vst3Processor,
    first: &[[u8; 3]],
    blocks: usize,
) -> Vec<Event> {
    let mut events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    let mut sent = Vec::new();
    for block in 0..blocks {
        events_in.clear();
        if block == 0 {
            for (time, data) in first.iter().enumerate() {
                events_in.push(Event {
                    time: time as u32,
                    kind: EventKind::Midi {
                        port: 0,
                        data: *data,
                    },
                });
            }
        }
        events_out.clear();
        assert_no_alloc(|| {
            processor.process_block(BLOCK, &[], &mut [], (&events_in, &mut events_out), None)
        });
        sent.extend(events_out.iter().copied());
    }
    sent
}

#[test]
fn units_name_parameter_groups_and_own_program_lists() {
    let Some(path) = synth_bundle() else { return };
    let synth = Vst3Instance::load(&path, None).unwrap();
    let units = synth.units();
    assert!(units.iter().any(|u| u.id == 0), "a root unit: {units:?}");
    let params = synth.params();
    let module = |name: &str| {
        params
            .iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("no {name}"))
            .module
            .clone()
    };
    assert_eq!(module("Wave"), "Oscillator");
    assert_eq!(module("Cutoff"), "Filter");
    let lists = synth.program_lists();
    let root = units.iter().find(|u| u.id == 0).unwrap().program_list;
    let presets = lists
        .iter()
        .find(|list| Some(list.id) == root)
        .expect("the root unit's list");
    assert_eq!(presets.programs, ["Warm Pad", "Pluck", "Sub Bass"]);
    // clap-wrapper gives each MIDI channel a unit with a list for program changes, which
    // the channel's unit names (IUnitInfo::getUnitByBus).
    let (id, steps) = synth
        .program_change_param(0, 0)
        .expect("channel 1 has a program-change parameter");
    assert_eq!(steps, 127);
    let channel_list = lists
        .iter()
        .find(|list| list.id == id as i32)
        .expect("its list");
    assert_eq!(channel_list.programs.len(), 128);
}

#[test]
fn midi_program_changes_select_through_the_channels_program_list() {
    use nova_plugin_host::HostRequest;
    let Some(path) = arp_bundle() else { return };
    let mut arp = Vst3Instance::load(&path, None).unwrap();
    let mode = param(&arp, "Mode");
    let mut processor = arp.activate(48_000.0, BLOCK as u32).unwrap();
    // The arpeggiator takes program 2 as its Up/Down mode and sets Mode to it.
    let sent = run_events(&mut processor, &[[0xC0, 2, 0]], 4);
    let changes: Vec<f64> = sent
        .iter()
        .filter_map(|event| match event.kind {
            EventKind::ParamValue {
                param_id, value, ..
            } if param_id == mode => Some(value),
            _ => None,
        })
        .collect();
    assert!(
        changes.iter().any(|v| (v - 2.0 / 3.0).abs() < 1e-6),
        "{changes:?}"
    );
    let requests = arp.poll();
    assert!(
        requests.iter().any(|r| matches!(r,
            HostRequest::ParamChanged { id, value } if *id == mode && (value - 2.0 / 3.0).abs() < 1e-6)),
        "{requests:?}"
    );
    assert!(
        (arp.param_value(mode) - 2.0 / 3.0).abs() < 1e-6,
        "the controller follows"
    );
}

#[test]
fn controllers_a_vst3_sends_come_back_as_midi() {
    let Some(path) = arp_bundle() else { return };
    let mut arp = Vst3Instance::load(&path, None).unwrap();
    assert!(arp.midi_mapping(0, 1).is_some());
    assert_eq!(arp.event_buses(true).len(), 1);
    assert_eq!(arp.event_buses(false).len(), 1);
    let mut processor = arp.activate(48_000.0, BLOCK as u32).unwrap();
    let sent = run_events(&mut processor, &[[0xB0, 1, 100], [0x90, 60, 100]], 40);
    // The mod wheel passes through the arpeggiator, which VST3 can only send as a legacy
    // MIDI CC event.
    assert!(
        sent.iter().any(|e| e.kind
            == EventKind::Midi {
                port: 0,
                data: [0xB0, 1, 100]
            }),
        "{sent:?}"
    );
    assert!(
        sent.iter()
            .any(|e| matches!(e.kind, EventKind::NoteOn { note, .. } if note.key == 60))
    );
}

#[test]
fn buses_are_switched_off_before_activation_and_the_processor_follows() {
    let Some(path) = synth_bundle() else { return };
    let mut synth = Vst3Instance::load(&path, None).unwrap();
    let outputs = synth.buses(false);
    assert_eq!(outputs.len(), 2, "{outputs:?}");
    assert!(outputs[0].is_main && outputs[0].default_active);
    assert_eq!(outputs[1].name, "Dry Out");
    assert!(!outputs[1].default_active, "plugin.toml: active = false");
    assert!(outputs.iter().all(|bus| bus.active), "all on until asked");
    synth.use_default_bus_activation().unwrap();
    assert_eq!(synth.active_bus_channels(false), [2, 0]);
    assert_eq!(synth.bus_channels(false), [2, 2]);
    assert!(synth.set_bus_active(false, 9, true).is_err());
    assert!(!synth.event_buses(true).is_empty());
    synth.set_event_bus_active(true, 0, true).unwrap();
    let mut processor = synth.activate(48_000.0, BLOCK as u32).unwrap();
    use nova_graph::Node;
    assert_eq!(processor.layout().audio_outputs, 2);
    assert!(matches!(
        synth.set_bus_active(false, 1, true),
        Err(HostError::Active)
    ));
    let mut output = vec![vec![0.0_f32; BLOCK]; 2];
    let mut events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    let mut peak = 0.0_f32;
    for block in 0..8 {
        events_in.clear();
        if block == 0 {
            events_in.push(Event {
                time: 0,
                kind: EventKind::NoteOn {
                    note: NoteTarget::key(60),
                    velocity: 0.9,
                },
            });
        }
        events_out.clear();
        assert_no_alloc(|| {
            processor.process_block(BLOCK, &[], &mut output, (&events_in, &mut events_out), None)
        });
        peak = output.iter().flatten().fold(peak, |p, x| p.max(x.abs()));
    }
    assert_eq!(processor.process_errors(), 0);
    assert!(peak > 0.01, "the main bus plays: {peak}");
    drop(processor);
    // Back on: four channels again.
    synth.set_bus_active(false, 1, true).unwrap();
    let processor = synth.activate(48_000.0, BLOCK as u32).unwrap();
    assert_eq!(processor.layout().audio_outputs, 4);
}

#[test]
fn a_sidechain_input_can_be_left_out() {
    let Some(path) = common::wrapped_bundle("ducker", "Nova Ducker", "vst3") else {
        return;
    };
    let mut ducker = Vst3Instance::load(&path, None).unwrap();
    let inputs = ducker.buses(true);
    assert_eq!(inputs.len(), 2, "{inputs:?}");
    assert_eq!(inputs[1].name, "Sidechain");
    ducker.set_bus_active(true, 1, false).unwrap();
    let mut processor = ducker.activate(48_000.0, BLOCK as u32).unwrap();
    use nova_graph::Node;
    assert_eq!(processor.layout().audio_inputs, 2);
    let input = vec![vec![0.5_f32; BLOCK]; 2];
    let mut output = vec![vec![0.0_f32; BLOCK]; 2];
    let events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    for _ in 0..20 {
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
    }
    assert_eq!(processor.process_errors(), 0);
    assert!(
        output[0][BLOCK - 1].abs() > 0.1,
        "the music passes without a sidechain: {}",
        output[0][BLOCK - 1]
    );
}

#[cfg(feature = "vst3-test-support")]
#[test]
fn the_host_puts_its_items_in_a_plugins_context_menu() {
    use nova_plugin_host::{ContextMenuTarget, HostRequest, MenuItem};
    let Some(path) = gain_bundle() else { return };
    let mut gain = Vst3Instance::load(&path, None).unwrap();
    let level = param(&gain, "Gain");
    gain.set_context_menu_items(&[
        MenuItem::Entry {
            label: "Learn MIDI".into(),
            enabled: true,
            action: 7,
        },
        MenuItem::Submenu {
            label: "Automation".into(),
            enabled: true,
            items: vec![MenuItem::Check {
                label: "Show".into(),
                enabled: true,
                checked: false,
                action: 8,
            }],
        },
    ]);
    assert!(gain.context_menu().is_none());
    // A plugin's editor asks for the host's menu (it sees the host's four flat items),
    // adds its own and pops it up.
    let host_items = gain.emulate_plugin_context_menu(ContextMenuTarget::Param(level), 10, 20);
    assert_eq!(host_items, 4);
    let requests = gain.poll();
    assert!(
        requests.contains(&HostRequest::ContextMenu {
            target: ContextMenuTarget::Param(level),
            screen: 0,
            x: 10,
            y: 20
        }),
        "{requests:?}"
    );
    let menu = gain.context_menu().expect("popped up");
    assert_eq!(menu.target, ContextMenuTarget::Param(level));
    assert_eq!(
        menu.items,
        [
            MenuItem::Entry {
                label: "Learn MIDI".into(),
                enabled: true,
                action: 0
            },
            MenuItem::Submenu {
                label: "Automation".into(),
                enabled: true,
                items: vec![MenuItem::Entry {
                    label: "Show".into(),
                    enabled: true,
                    action: 2
                }]
            },
            MenuItem::Entry {
                label: "Plugin Item".into(),
                enabled: true,
                action: 4
            },
        ]
    );
    // The host's item comes back to the host with its own action.
    gain.perform_context_menu_item(2).unwrap();
    assert!(gain.context_menu().is_none(), "closed");
    assert_eq!(
        gain.poll(),
        [HostRequest::ContextMenuAction {
            target: ContextMenuTarget::Param(level),
            action: 8
        }]
    );
    // The plugin's item reaches the plugin.
    gain.emulate_plugin_context_menu(ContextMenuTarget::Global, 0, 0);
    gain.poll();
    gain.perform_context_menu_item(4).unwrap();
    assert_eq!(Vst3Instance::emulated_plugin_menu_executed(), Some(42));
    assert!(gain.perform_context_menu_item(0).is_err(), "no menu open");
    gain.emulate_plugin_context_menu(ContextMenuTarget::Global, 0, 0);
    gain.poll();
    gain.close_context_menu();
    assert!(gain.context_menu().is_none());
    // The same through the interface every format has: the host's items, then the
    // plugin's, and each choice where it belongs.
    use nova_plugin_host::{HostedPlugin, MenuChoice};
    let hosted: &mut dyn HostedPlugin = &mut gain;
    hosted.set_context_menu_items(&[MenuItem::Entry {
        label: "Learn MIDI".into(),
        enabled: true,
        action: 7,
    }]);
    let target = ContextMenuTarget::Param(level);
    assert!(hosted.popup_menu(target).is_none(), "nothing popped up");
    gain.emulate_plugin_context_menu(target, 0, 0);
    let hosted: &mut dyn HostedPlugin = &mut gain;
    hosted.poll();
    let menu = hosted.popup_menu(target).unwrap();
    assert_eq!(menu.host.len(), 1);
    assert_eq!(
        menu.plugin,
        [MenuItem::Entry {
            label: "Plugin Item".into(),
            enabled: true,
            action: 1
        }]
    );
    let MenuItem::Entry { action, .. } = menu.host[0] else {
        panic!("{:?}", menu.host)
    };
    hosted
        .choose_context_menu_item(target, MenuChoice::Host(action))
        .unwrap();
    assert_eq!(
        hosted.poll(),
        [HostRequest::ContextMenuAction { target, action: 7 }]
    );
    gain.emulate_plugin_context_menu(target, 0, 0);
    let hosted: &mut dyn HostedPlugin = &mut gain;
    hosted.poll();
    hosted
        .choose_context_menu_item(target, MenuChoice::Plugin(1))
        .unwrap();
    assert_eq!(Vst3Instance::emulated_plugin_menu_executed(), Some(42));
    gain.emulate_plugin_context_menu(target, 0, 0);
    let hosted: &mut dyn HostedPlugin = &mut gain;
    hosted.poll();
    hosted
        .choose_context_menu_item(target, MenuChoice::Dismissed)
        .unwrap();
    assert!(gain.context_menu().is_none());
}

#[test]
fn track_info_reaches_a_vst3_through_its_info_listener() {
    use nova_plugin_host::TrackInfo;
    let Some(path) = gain_bundle() else { return };
    let mut gain = Vst3Instance::load(&path, None).unwrap();
    let info = TrackInfo {
        name: Some("Vocals".into()),
        color: Some([200, 40, 40, 255]),
        ..TrackInfo::default()
    };
    gain.set_track_info(&info, Some(3)).unwrap();
    assert!(gain.set_track_info(&TrackInfo::default(), None).is_ok());
}

/// Set in the child processes of `a_host_process_ends_cleanly_with_or_without_unloading`:
/// the bundle to load, and whether to unload it before the process ends.
const EXIT_CHILD: &str = "NOVA_TEST_VST3_EXIT_CHILD";
const EXIT_CHILD_UNLOADS: &str = "NOVA_TEST_VST3_EXIT_CHILD_UNLOADS";

/// What each child does: load the bundle and run an instance, then either end the process
/// with the module loaded, or unload it (its exit function runs), load it again and unload
/// it again, as a host rescanning and then quitting does.
fn exit_child(path: &std::path::Path, unload: bool) {
    let run = || {
        drop(
            Vst3Instance::load(path, None)
                .unwrap()
                .activate(48_000.0, BLOCK as u32)
                .unwrap(),
        )
    };
    run();
    if !unload {
        return;
    }
    nova_plugin_host::vst3::unload_modules();
    run();
    nova_plugin_host::vst3::unload_modules();
}

/// A host process ends cleanly whether or not it unloads its VST3 modules. Unloading
/// (`unload_modules`) calls each module's exit function while everything is alive, as a
/// host quitting does; without it, the module's statics are destroyed with its exit never
/// called, which clap-wrapper's Linux VST3 used to answer with `std::terminate` (its idle
/// thread, joined in `ModuleExit`, destroyed joinable: SIGABRT after `main` returned).
/// Each case is this test binary again, running only this test.
#[test]
fn a_host_process_ends_cleanly_with_or_without_unloading() {
    if let Some(path) = std::env::var_os(EXIT_CHILD) {
        exit_child(
            std::path::Path::new(&path),
            std::env::var_os(EXIT_CHILD_UNLOADS).is_some(),
        );
        return;
    }
    // The native build, or clap-wrapper's with NOVA_VST3_BACKEND=wrapper.
    let Some(path) = common::wrapped_bundle("gain", "Nova Gain", "vst3") else {
        return;
    };
    for unload in [false, true] {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "a_host_process_ends_cleanly_with_or_without_unloading",
                "--test-threads=1",
            ])
            .env(EXIT_CHILD, &path);
        if unload {
            child.env(EXIT_CHILD_UNLOADS, "1");
        }
        let output = child.output().unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{} (unloading: {unload}): the process ended with {:?}\n{}",
            path.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn a_plugins_key_names_come_from_its_program_lists() {
    let Some(path) = common::native_bundle("latency-probe", "Nova Latency Probe", "vst3") else {
        return;
    };
    let probe = Vst3Instance::load(&path, None).unwrap();
    // plugin.toml names key 36 on every channel and key 38 on channel 10. Without presets
    // or MIDI, the plugin's one list carries them, and VST3 keeps no channel for them.
    let names = probe.note_names();
    let names: Vec<(i16, &str, i16)> = names
        .iter()
        .map(|name| (name.key, name.name.as_str(), name.channel))
        .collect();
    assert_eq!(names, [(36, "Kick", -1), (38, "Snare", -1)]);
    assert!(
        probe.programs().is_empty(),
        "a list no parameter selects holds no presets"
    );
}
