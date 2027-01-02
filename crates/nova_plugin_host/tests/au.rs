//! Hosting Nova's own Audio Unit builds (Gain and Synth, from `nova build`) through
//! AudioToolbox, registered for this process only (nothing is installed): the bundle's
//! Info.plist, scanning in a child process, parameters, state, MIDI, factory presets, and
//! an AU as a graph node rendering without the host side allocating. Skipped (with a
//! note) when the bundles haven't been built.

#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]
#![cfg(target_os = "macos")]

mod common;

use nova_alloc_check::{CheckingAllocator, assert_no_alloc};
use nova_graph::{Event, EventBuffer, EventKind, Graph, GraphConfig, Node, NodeId};
use nova_plugin_host::au::{AuDescription, AuInstance, bundle_components, registered_components};
use nova_plugin_host::{HostError, PluginFormat, Scanner};

#[global_allocator]
static ALLOCATOR: CheckingAllocator = CheckingAllocator;

const BLOCK: usize = 256;

fn gain_bundle() -> Option<std::path::PathBuf> {
    common::wrapped_bundle("gain", "Nova Gain", "component")
}

fn synth_bundle() -> Option<std::path::PathBuf> {
    common::wrapped_bundle("synth", "Nova Synth", "component")
}

fn widener_bundle() -> Option<std::path::PathBuf> {
    common::wrapped_bundle("widener", "Nova Widener", "component")
}

/// Nova Gain's host value for a level (its range is -60..12 dB).
fn db(level: f32) -> f32 {
    (level + 60.0) / 72.0
}

fn param(instance: &AuInstance, name: &str) -> u32 {
    instance
        .params()
        .into_iter()
        .find(|p| p.name == name)
        .unwrap_or_else(|| panic!("no parameter {name}: {:?}", instance.params()))
        .id
}

/// Polls until `done` holds for everything that has arrived, for up to two seconds:
/// AudioToolbox delivers parameter listener events asynchronously, as a host polling from
/// a timer sees them.
fn poll_until(
    instance: &mut AuInstance,
    done: impl Fn(&[nova_plugin_host::HostRequest]) -> bool,
) -> Vec<nova_plugin_host::HostRequest> {
    let mut requests = Vec::new();
    let start = std::time::Instant::now();
    loop {
        requests.extend(instance.poll());
        if done(&requests) || start.elapsed() > std::time::Duration::from_secs(2) {
            return requests;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn a_bundles_components_are_read_without_running_it_and_scanned_in_a_child() {
    let Some(path) = gain_bundle() else { return };
    let components = bundle_components(&path).unwrap();
    assert_eq!(components.len(), 1);
    let gain = &components[0];
    assert_eq!(
        gain.description,
        AuDescription::new("aufx", "NvGn", "Frql").unwrap()
    );
    assert_eq!(
        gain.vendor_and_name(),
        ("Freqlab".into(), "Nova Gain".into())
    );
    assert!(gain.factory_function.is_some());
    let found = common::scanner().scan(&path).expect("scan in the child");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].format, PluginFormat::Au);
    assert_eq!(found[0].id, "aufx:NvGn:Frql");
    let ports = found[0].ports.as_ref().expect("instantiated in the child");
    assert_eq!(ports.audio_inputs, [2]);
    assert_eq!(ports.audio_outputs, [2]);
    assert!(ports.has_gui);
}

#[test]
fn an_au_effect_renders_with_parameters_and_state() {
    let Some(path) = gain_bundle() else { return };
    let mut gain = AuInstance::from_bundle(&path, None).unwrap();
    assert!(
        registered_components()
            .iter()
            .any(|c| c.description == gain.description()),
        "registered for this process"
    );
    assert_eq!(gain.bus_channels(true), [2]);
    assert_eq!(gain.bus_channels(false), [2]);
    let level = param(&gain, "Gain");
    let info = gain.params().into_iter().find(|p| p.id == level).unwrap();
    assert!(info.is_automatable());
    // The wrapper exposes CLAP's host values (0..1 here: -60..12 dB) and formats them,
    // but doesn't parse text (kAudioUnitProperty_ParameterValueFromString): the host finds
    // the value whose text shows the number.
    assert_eq!((info.min, info.max), (0.0, 1.0));
    let minus_six = db(-6.0);
    assert_eq!(
        gain.param_to_text(level, minus_six).as_deref(),
        Some("-6.0 dB")
    );
    let parsed = gain
        .text_to_param(level, "-6 dB")
        .expect("parsed through the display");
    assert!(
        (parsed - minus_six).abs() < 1e-4,
        "{parsed} for {minus_six}"
    );
    assert_eq!(gain.text_to_param(level, "+40 dB"), Some(1.0), "clamped");
    assert_eq!(gain.text_to_param(level, "loud"), None);
    gain.set_param(level, minus_six).unwrap();
    assert!((gain.param_value(level).unwrap() - minus_six).abs() < 1e-4);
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
    assert_eq!(processor.render_errors(), 0);
    let level_now = output[1][BLOCK - 1];
    assert!((level_now - 0.501).abs() < 0.01, "-6 dB: {level_now}");
    let state = gain.save_state().unwrap();
    drop(processor);
    assert!(!gain.is_active());

    let mut other = AuInstance::from_bundle(&path, None).unwrap();
    other.load_state(&state).unwrap();
    assert!((other.param_value(level).unwrap() - minus_six).abs() < 1e-3);
    assert!(other.load_state(b"not a plist").is_err());
}

#[test]
fn an_au_effect_is_configured_to_5_1_and_7_1_4_by_stream_format_and_channel_layout() {
    let Some(path) = gain_bundle() else { return };
    let mut gain = AuInstance::from_bundle(&path, None).unwrap();
    // No tag has 7.1.4 in CLAP's order: a unit that takes no channel descriptions gets a
    // 7.1.4 tag, in that tag's order.
    common::gain_takes_surround_layouts(&mut gain, false);
    // 7.0 is a width it takes (6.1's) with speakers it doesn't: the stream formats it took
    // are put back when the layout is refused.
    let stereo = gain.port_shapes();
    assert!(matches!(
        gain.configure_ports(&common::surround(&common::SEVEN_ZERO)),
        Err(HostError::Status { .. })
    ));
    assert_eq!(gain.port_shapes(), stereo);
    assert_eq!(gain.bus_channels(false), [2]);
}

#[test]
fn an_au_instrument_plays_midi_and_lists_its_factory_presets() {
    let Some(path) = synth_bundle() else { return };
    let mut synth = AuInstance::from_bundle(&path, None).unwrap();
    assert!(synth.description().is_instrument());
    assert!(synth.bus_channels(true).is_empty());
    let presets: Vec<String> = synth
        .factory_presets()
        .into_iter()
        .map(|(_, name)| name)
        .collect();
    assert_eq!(presets, ["Warm Pad", "Pluck", "Sub Bass"]);
    synth.load_factory_preset(2).unwrap();
    let state = String::from_utf8_lossy(&synth.save_state().unwrap()).into_owned();
    assert!(state.contains("03-sub-bass"), "the preset loaded: {state}");
    let outputs: usize = synth.bus_channels(false).iter().map(|&c| c as usize).sum();
    let mut processor = synth.activate(48_000.0, BLOCK as u32).unwrap();
    let mut output = vec![vec![0.0_f32; BLOCK]; outputs];
    let mut events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    let mut peak = 0.0_f32;
    for block in 0..8 {
        events_in.clear();
        if block == 0 {
            events_in.push(Event {
                time: 0,
                kind: EventKind::Midi {
                    port: 0,
                    data: [0x90, 60, 110],
                },
            });
        }
        events_out.clear();
        assert_no_alloc(|| {
            processor.process_block(BLOCK, &[], &mut output, (&events_in, &mut events_out), None)
        });
        peak = output.iter().flatten().fold(peak, |p, x| p.max(x.abs()));
    }
    assert_eq!(processor.render_errors(), 0);
    assert!(peak > 0.01, "the synth sounds: {peak}");
}

#[test]
fn an_au_runs_as_a_graph_node() {
    let Some(path) = gain_bundle() else { return };
    let mut gain = AuInstance::from_bundle(&path, None).unwrap();
    let level = param(&gain, "Gain");
    gain.set_param(level, db(-12.0)).unwrap();
    let (mut graph, mut processor) = Graph::new(GraphConfig::new(48_000.0, BLOCK));
    let node = graph.add_node(gain.activate(48_000.0, BLOCK as u32).unwrap());
    graph.connect_audio(NodeId::INPUT, node).unwrap();
    graph.connect_audio(node, NodeId::OUTPUT).unwrap();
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
}

#[test]
fn property_changes_reach_the_host_through_its_listeners() {
    use nova_plugin_host::{HostRequest, PresetLocation};
    let Some(path) = synth_bundle() else { return };
    let mut synth = AuInstance::from_bundle(&path, None).unwrap();
    synth.poll();
    synth.load_factory_preset(2).unwrap();
    let requests = synth.poll();
    assert!(
        requests.contains(&HostRequest::PresetLoaded {
            location: PresetLocation::Plugin,
            load_key: "Sub Bass".into()
        }),
        "{requests:?}"
    );
    assert_eq!(synth.current_preset(), Some((2, "Sub Bass".into())));
    // The preset's parameter values may follow (as listener events); the preset itself is
    // reported once.
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(
        !synth
            .poll()
            .iter()
            .any(|r| matches!(r, HostRequest::PresetLoaded { .. })),
        "reported once"
    );
    // The host's own probing and activation don't count as changes.
    let _ = synth.supports_double_precision();
    drop(synth.activate(48_000.0, BLOCK as u32).unwrap());
    assert!(!synth.poll().contains(&HostRequest::AudioPortsRescan(4)));
}

#[test]
fn midi_an_au_sends_comes_out_as_events() {
    let Some(path) = common::wrapped_bundle("arp", "Nova Arp", "component") else {
        return;
    };
    let mut arp = AuInstance::from_bundle(&path, None).unwrap();
    assert!(arp.description().takes_midi());
    let mut processor = arp.activate(48_000.0, 512).unwrap();
    let mut events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    let mut notes = Vec::new();
    let mut controller = false;
    for block in 0..60 {
        events_in.clear();
        if block == 0 {
            for (time, data) in [
                (4, [0xB0, 1, 100]),
                (10, [0x90, 60, 100]),
                (10, [0x90, 64, 100]),
            ] {
                events_in.push(Event {
                    time,
                    kind: EventKind::Midi { port: 0, data },
                });
            }
        }
        events_out.clear();
        assert_no_alloc(|| {
            processor.process_block(512, &[], &mut [], (&events_in, &mut events_out), None)
        });
        for event in &events_out {
            if let EventKind::Midi { data, .. } = event.kind {
                assert!(event.time < 512, "times within the block");
                match data[0] & 0xF0 {
                    0x90 if data[2] > 0 => notes.push(data[1]),
                    0xB0 if data[1] == 1 => controller = true,
                    _ => {}
                }
            }
        }
    }
    assert!(controller, "CC 1 passed through the arpeggiator");
    assert!(notes.len() >= 3, "{notes:?}");
    assert!(notes.contains(&60) && notes.contains(&64), "{notes:?}");
    // Offered both, the unit sent its MIDI as Universal MIDI Packets
    // (kAudioUnitProperty_MIDIOutputEventListCallback).
    assert!(processor.midi_output_is_ump());
    assert!(processor.midi_event_lists() > 0);
}

#[test]
fn an_au_takes_the_hosts_midi_2_protocol_for_its_ump_output() {
    use nova_plugin_host::au::MidiProtocol;
    let Some(path) = common::wrapped_bundle("arp", "Nova Arp", "component") else {
        return;
    };
    let mut arp = AuInstance::from_bundle(&path, None).unwrap();
    arp.set_host_midi_protocol(MidiProtocol::Midi2).unwrap();
    assert!(
        arp.midi_protocol().is_some(),
        "the unit names its own protocol"
    );
    let mut processor = arp.activate(48_000.0, 512).unwrap();
    assert!(matches!(
        arp.set_host_midi_protocol(MidiProtocol::Midi1),
        Err(HostError::Active)
    ));
    let mut events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    let mut notes = 0;
    for block in 0..40 {
        events_in.clear();
        if block == 0 {
            events_in.push(Event {
                time: 0,
                kind: EventKind::Midi {
                    port: 0,
                    data: [0x90, 60, 100],
                },
            });
        }
        events_out.clear();
        assert_no_alloc(|| {
            processor.process_block(512, &[], &mut [], (&events_in, &mut events_out), None)
        });
        notes += events_out
            .iter()
            .filter(|event| match event.kind {
                EventKind::Midi { data, .. } => data[0] & 0xF0 == 0x90 && data[2] > 0,
                // A MIDI 2.0 note on (message type 4, status 9).
                EventKind::Midi2 { data, .. } => data[0] >> 28 == 4 && (data[0] >> 20) & 0xF == 9,
                _ => false,
            })
            .count();
    }
    assert!(processor.midi_event_lists() > 0);
    assert!(notes >= 2, "{notes}");
}

#[test]
fn parameter_changes_made_in_the_units_own_editor_reach_the_host() {
    use nova_plugin_host::HostRequest;
    let Some(path) = gain_bundle() else { return };
    let mut gain = AuInstance::from_bundle(&path, None).unwrap();
    let level = param(&gain, "Gain");
    gain.poll();
    // What an AU's Cocoa view does when the user drags a control.
    gain.notify_param_gesture(level, true).unwrap();
    gain.set_param_notifying(level, db(-6.0)).unwrap();
    gain.notify_param_gesture(level, false).unwrap();
    let requests = poll_until(&mut gain, |r| r.len() >= 3);
    assert_eq!(
        requests,
        [
            HostRequest::ParamGesture {
                id: level,
                begin: true
            },
            HostRequest::ParamChanged {
                id: level,
                value: f64::from(db(-6.0))
            },
            HostRequest::ParamGesture {
                id: level,
                begin: false
            },
        ]
    );
    assert!((gain.param_value(level).unwrap() - db(-6.0)).abs() < 1e-6);
    // The host's own changes aren't echoed back.
    gain.set_param(level, db(-12.0)).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(gain.poll().is_empty());
}

#[test]
fn a_parameter_the_unit_changes_itself_reaches_the_host() {
    use nova_plugin_host::HostRequest;
    let Some(path) = common::wrapped_bundle("arp", "Nova Arp", "component") else {
        return;
    };
    let mut arp = AuInstance::from_bundle(&path, None).unwrap();
    let mode = param(&arp, "Mode");
    arp.poll();
    let mut processor = arp.activate(48_000.0, 512).unwrap();
    let mut events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    // A program change picks the arpeggiator's mode and sets its Mode parameter, which
    // the wrapper reports to the host's listeners from the render thread.
    for block in 0..4 {
        events_in.clear();
        if block == 0 {
            events_in.push(Event {
                time: 0,
                kind: EventKind::Midi {
                    port: 0,
                    data: [0xC0, 2, 0],
                },
            });
        }
        events_out.clear();
        assert_no_alloc(|| {
            processor.process_block(512, &[], &mut [], (&events_in, &mut events_out), None)
        });
    }
    let info = arp.params().into_iter().find(|p| p.id == mode).unwrap();
    // Mode is a choice of four: index 2 (Up/Down), in whatever range the unit shows.
    let expected = info.min + (info.max - info.min) * 2.0 / 3.0;
    let is_change = |request: &HostRequest| {
        matches!(request, HostRequest::ParamChanged { id, value }
            if *id == mode && (value - expected).abs() < 1e-3)
    };
    let changes: Vec<f64> = poll_until(&mut arp, |r| r.iter().any(is_change))
        .into_iter()
        .filter_map(|request| match request {
            HostRequest::ParamChanged { id, value } if id == mode => Some(value),
            _ => None,
        })
        .collect();
    assert!(
        changes.iter().any(|value| (value - expected).abs() < 1e-3),
        "{changes:?}, expected {expected} in {}..{}",
        info.min,
        info.max
    );
}

#[test]
fn parameter_clumps_become_parameter_groups() {
    let Some(path) = synth_bundle() else { return };
    let synth = AuInstance::from_bundle(&path, None).unwrap();
    let params = synth.params();
    let module = |name: &str| {
        params
            .iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("no {name}: {params:?}"))
            .module
            .clone()
    };
    assert_eq!(module("Wave"), "Oscillator");
    assert_eq!(module("Cutoff"), "Filter");
}

#[test]
fn an_au_without_64_bit_formats_takes_f64_buffers_converted() {
    use nova_plugin_host::Precision;
    let Some(path) = gain_bundle() else { return };
    let mut gain = AuInstance::from_bundle(&path, None).unwrap();
    if !gain.supports_double_precision() {
        assert!(matches!(
            gain.set_precision(Precision::F64),
            Err(HostError::Unsupported(_))
        ));
    }
    let level = param(&gain, "Gain");
    gain.set_param(level, db(-6.0)).unwrap();
    let mut processor = gain.activate(48_000.0, BLOCK as u32).unwrap();
    let input = vec![vec![1.0_f64; BLOCK]; 2];
    let mut output = vec![vec![0.0_f64; BLOCK]; 2];
    let events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    for _ in 0..40 {
        events_out.clear();
        assert_no_alloc(|| {
            processor.process_block_f64(
                BLOCK,
                &input,
                &mut output,
                (&events_in, &mut events_out),
                None,
            )
        });
    }
    assert!(
        (output[1][BLOCK - 1] - 0.501).abs() < 0.01,
        "{}",
        output[1][BLOCK - 1]
    );
}

#[test]
fn only_the_native_au_takes_64_bit_formats_and_renders_them_unrounded() {
    use nova_plugin_host::Precision;
    // Nova Widener processes f64 samples. The native AU offers 64-bit formats; the
    // wrapper's AU takes Float32 only, so the host converts at its end. At the default
    // full width, equal channels come out as they went in.
    let Some(path) = widener_bundle() else { return };
    let native = common::native_backend("NOVA_AU_BACKEND");
    let mut widener = AuInstance::from_bundle(&path, None).unwrap();
    assert_eq!(widener.supports_double_precision(), native);
    if native {
        widener.set_precision(Precision::F64).unwrap();
    }
    let mut processor = widener.activate(48_000.0, BLOCK as u32).unwrap();
    // Past f32's precision: a round trip through 32-bit samples rounds it to 0.5.
    let level = 0.5 + f64::powi(2.0, -40);
    let expected = if native { level } else { 0.5 };
    let input = vec![vec![level; BLOCK]; 2];
    let mut output = vec![vec![f64::NAN; BLOCK]; 2];
    let events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    for _ in 0..4 {
        events_out.clear();
        assert_no_alloc(|| {
            processor.process_block_f64(
                BLOCK,
                &input,
                &mut output,
                (&events_in, &mut events_out),
                None,
            )
        });
    }
    assert_eq!(processor.render_errors(), 0);
    assert!(
        output.iter().flatten().all(|x| *x == expected),
        "expected {expected}: {:?}",
        &output[0][..4]
    );
}

#[test]
fn apples_synth_takes_midi_2_packets_and_says_which_dialects_it_takes() {
    use nova_plugin_host::au::MidiProtocol;
    let dls = AuDescription::new("aumu", "dls ", "appl").unwrap();
    let mut synth = AuInstance::new(dls).unwrap();
    let (dialects_in, dialects_out) = synth.note_dialects();
    // CLAP_NOTE_DIALECT_MIDI; MIDI 2.0 only when it is the unit's own protocol.
    assert_ne!(dialects_in & (1 << 1), 0, "{dialects_in:#x}");
    assert_eq!(
        dialects_in & (1 << 3) != 0,
        synth.midi_protocol() == Some(MidiProtocol::Midi2)
    );
    assert_eq!((synth.midi_outputs(), dialects_out), (0, 0));
    let ports = nova_plugin_host::HostedPlugin::note_ports(&synth);
    assert_eq!((ports.inputs, ports.outputs), (1, 0));
    assert_eq!((ports.dialects_in, ports.dialects_out), (dialects_in, 0));
    let outputs: usize = synth.bus_channels(false).iter().map(|&c| c as usize).sum();
    let mut processor = synth.activate(48_000.0, BLOCK as u32).unwrap();
    let mut output = vec![vec![0.0_f32; BLOCK]; outputs];
    let mut events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    let mut peak = 0.0_f32;
    for block in 0..8 {
        events_in.clear();
        if block == 0 {
            // A MIDI 2.0 note on: middle C at three quarters velocity.
            events_in.push(Event {
                time: 0,
                kind: EventKind::Midi2 {
                    port: 0,
                    data: [0x4090_3C00, 0xC000_0000, 0, 0],
                },
            });
        }
        events_out.clear();
        assert_no_alloc(|| {
            processor.process_block(BLOCK, &[], &mut output, (&events_in, &mut events_out), None)
        });
        peak = output.iter().flatten().fold(peak, |p, x| p.max(x.abs()));
    }
    assert!(peak > 0.001, "the note sounds: {peak}");
}
