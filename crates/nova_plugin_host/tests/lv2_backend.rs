//! Nova's own plugins built as LV2 (`--cfg nova_format_lv2`, with the Turtle the build
//! writes), loaded through Nova's LV2 host: the scan, parameters as control ports in
//! their plain units, audio, state moving between instances and sample rates, MIDI in and
//! out, the host's transport, a plugin per layout, and factory presets.

#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

mod common;

use nova_graph::{Event, EventBuffer, EventKind, Node, NoteTarget, ProcessContext, Transport};
use nova_plugin_host::{PluginFormat, create_instance, scan_file};

const BLOCK: usize = 256;
const RATE: f64 = 48_000.0;

/// `blocks` blocks of `input` through `node` on `channels` in and stereo out, with
/// `events` in the first; the last block's output and every event the plugin sent.
fn render(
    node: &mut dyn Node,
    channels: usize,
    input: f32,
    blocks: usize,
    events: &EventBuffer,
    transport: Option<&Transport>,
) -> (Vec<Vec<f32>>, Vec<Event>) {
    render_to(node, (channels, 2), input, blocks, events, transport)
}

/// [`render`] with `channels` (in, out).
fn render_to(
    node: &mut dyn Node,
    channels: (usize, usize),
    input: f32,
    blocks: usize,
    events: &EventBuffer,
    transport: Option<&Transport>,
) -> (Vec<Vec<f32>>, Vec<Event>) {
    let inputs = vec![vec![input; BLOCK]; channels.0];
    let mut outputs = vec![vec![0.0; BLOCK]; channels.1];
    let mut sent = Vec::new();
    let empty = EventBuffer::default();
    for index in 0..blocks {
        let mut events_out = EventBuffer::default();
        let mut context = ProcessContext::new(
            BLOCK,
            &inputs,
            &mut outputs,
            if index == 0 { events } else { &empty },
            &mut events_out,
            transport,
        );
        node.process(&mut context);
        sent.extend(events_out.iter().map(|event| Event {
            time: event.time + (index * BLOCK) as u32,
            kind: event.kind,
        }));
    }
    (outputs, sent)
}

fn param(plugin: &dyn nova_plugin_host::HostedPlugin, name: &str) -> u32 {
    plugin
        .params()
        .iter()
        .find(|param| param.name == name)
        .unwrap_or_else(|| panic!("no parameter {name:?}"))
        .id
}

#[test]
fn the_gain_example_is_scanned_set_in_decibels_run_and_its_state_moves() {
    let dir = common::scratch("lv2-backend-gain");
    let bundle = common::lv2_example(&dir, "gain", "nova_gain", "nova-gain");
    let found = scan_file(&bundle, false).unwrap();
    // The plugin's own URI first, then a plugin per other layout.
    let description = &found[0];
    assert_eq!(description.format, PluginFormat::Lv2);
    assert_eq!(description.id, "https://freqlab.com/plugins/nova-gain");
    assert_eq!(description.name, "Nova Gain");
    let ports = description.ports.as_ref().unwrap();
    assert_eq!(ports.audio_inputs, [2]);
    assert_eq!(ports.audio_outputs, [2]);

    let mut plugin = create_instance(description, &Default::default()).unwrap();
    let gain = param(plugin.as_ref(), "Gain");
    let info = plugin
        .params()
        .into_iter()
        .find(|info| info.id == gain)
        .unwrap();
    assert_eq!(
        (info.min, info.max, info.default),
        (-60.0, 12.0, 0.0),
        "plain dB"
    );
    // Set while inactive: it reaches the plugin at the first block, through the host's
    // own save and restore when it makes the instance again for the block size.
    plugin.set_param(gain, -6.0).unwrap();
    let mut node = plugin.activate(RATE, BLOCK as u32).unwrap();
    let (out, _) = render(node.as_mut(), 2, 1.0, 20, &EventBuffer::default(), None);

    let expected = 10f32.powf(-6.0 / 20.0);
    assert!(
        (out[0][BLOCK - 1] - expected).abs() < 1e-3,
        "{}",
        out[0][BLOCK - 1]
    );
    assert!((out[1][BLOCK - 1] - expected).abs() < 1e-3);
    assert_eq!(node.latency(), 0);

    plugin.set_param(gain, -12.0).unwrap();
    render(node.as_mut(), 2, 1.0, 20, &EventBuffer::default(), None);
    let state = plugin.save_state().unwrap();
    drop(node);

    // Another instance at another rate takes the state: the plugin's own value, not only
    // the port's, as its output shows.
    let mut other = create_instance(description, &Default::default()).unwrap();
    other.load_state(&state).unwrap();
    assert_eq!(other.param_value(gain), Some(-12.0));
    let mut node = other.activate(44_100.0, BLOCK as u32).unwrap();
    let (out, _) = render(node.as_mut(), 2, 1.0, 20, &EventBuffer::default(), None);
    let expected = 10f32.powf(-12.0 / 20.0);
    assert!(
        (out[0][BLOCK - 1] - expected).abs() < 1e-3,
        "{}",
        out[0][BLOCK - 1]
    );
}

#[test]
fn the_synth_example_plays_the_notes_it_is_sent() {
    let dir = common::scratch("lv2-backend-synth");
    let bundle = common::lv2_example(&dir, "synth", "nova_synth", "nova-synth");
    let description = scan_file(&bundle, false).unwrap().remove(0);
    assert!(description.has_feature("instrument"));
    let ports = description.ports.as_ref().unwrap();
    assert!(ports.audio_inputs.is_empty(), "{ports:?}");
    let mut plugin = create_instance(&description, &Default::default()).unwrap();
    let wave = param(plugin.as_ref(), "Wave");
    assert_eq!(plugin.param_value(wave), Some(1.0), "the choice's index");
    let mut node = plugin.activate(RATE, BLOCK as u32).unwrap();
    let (silent, _) = render(node.as_mut(), 0, 0.0, 4, &EventBuffer::default(), None);
    assert!(silent.iter().flatten().all(|sample| *sample == 0.0));
    let mut notes = EventBuffer::default();
    notes.push(Event {
        time: 10,
        kind: EventKind::NoteOn {
            note: NoteTarget {
                note_id: -1,
                port: 0,
                channel: 0,
                key: 60,
            },
            velocity: 1.0,
        },
    });
    let (out, _) = render(node.as_mut(), 0, 0.0, 8, &notes, None);
    let peak = out[0]
        .iter()
        .fold(0f32, |peak, sample| peak.max(sample.abs()));
    assert!(peak > 0.01, "a note sounds: {peak}");
}

#[test]
fn the_arp_example_follows_the_hosts_tempo_and_passes_sysex_through() {
    let dir = common::scratch("lv2-backend-arp");
    let bundle = common::lv2_example(&dir, "arp", "nova_arp", "nova-arp");
    let description = scan_file(&bundle, false).unwrap().remove(0);
    let ports = description.ports.as_ref().unwrap();
    assert!(ports.audio_outputs.is_empty(), "a note effect: {ports:?}");
    let mut plugin = create_instance(&description, &Default::default()).unwrap();
    let mut node = plugin.activate(RATE, BLOCK as u32).unwrap();
    let mut held = EventBuffer::default();
    held.push(Event {
        time: 0,
        kind: EventKind::NoteOn {
            note: NoteTarget {
                note_id: -1,
                port: 0,
                channel: 0,
                key: 60,
            },
            velocity: 0.8,
        },
    });
    held.push_sysex(1, 0, &[0xF0, 0x7D, 1, 2, 0xF7]);
    let transport = |tempo: f64| Transport {
        playing: true,
        tempo: Some(tempo),
        position_beats: Some(0.0),
        position_seconds: Some(0.0),
        time_signature: Some((4, 4)),
        ..Transport::default()
    };
    let note_ons = |events: &[Event]| {
        events
            .iter()
            .filter(|event| matches!(event.kind, EventKind::Midi { data: [0x90..=0x9F, _, v], .. } if v > 0))
            .count()
    };
    // Sixteenths for a second: 8 at 120 beats a minute.
    let (_, sent) = render(node.as_mut(), 0, 0.0, 187, &held, Some(&transport(120.0)));
    let slow = note_ons(&sent);
    assert!(
        sent.iter()
            .any(|event| matches!(event.kind, EventKind::SysEx { .. })),
        "SysEx passes through: {sent:?}"
    );
    drop(node);
    let mut node = plugin.activate(RATE, BLOCK as u32).unwrap();
    let (_, sent) = render(node.as_mut(), 0, 0.0, 187, &held, Some(&transport(240.0)));
    let fast = note_ons(&sent);
    assert!((7..=9).contains(&slow), "{slow} steps at 120");
    assert!((15..=17).contains(&fast), "{fast} steps at 240");
}

const GAIN_URI: &str = "https://freqlab.com/plugins/nova-gain";

#[test]
fn each_layout_of_the_gain_example_is_a_plugin_with_its_own_channels() {
    let dir = common::scratch("lv2-backend-layouts");
    let bundle = common::lv2_example(&dir, "gain", "nova_gain", "nova-gain");
    let found = scan_file(&bundle, false).unwrap();
    assert_eq!(found.len(), 12, "a plugin per declared layout");
    let variant = |suffix: &str| {
        let uri = format!("{GAIN_URI}{suffix}");
        found
            .iter()
            .find(|description| description.id == uri)
            .unwrap_or_else(|| panic!("no {uri}"))
    };
    let mono = variant("#mono");
    assert_eq!(mono.name, "Nova Gain (Mono)");
    let ports = mono.ports.as_ref().unwrap();
    assert_eq!(
        (&ports.audio_inputs[..], &ports.audio_outputs[..]),
        (&[1][..], &[1][..])
    );
    let surround = variant("#5.1");
    let ports = surround.ports.as_ref().unwrap();
    assert_eq!(
        (&ports.audio_inputs[..], &ports.audio_outputs[..]),
        (&[6][..], &[6][..])
    );

    // The 5.1 plugin's instances are made with that layout: six channels through.
    let mut plugin = create_instance(surround, &Default::default()).unwrap();
    let gain = param(plugin.as_ref(), "Gain");
    plugin.set_param(gain, -6.0).unwrap();
    let mut node = plugin.activate(RATE, BLOCK as u32).unwrap();
    let (out, _) = render_to(
        node.as_mut(),
        (6, 6),
        1.0,
        20,
        &EventBuffer::default(),
        None,
    );
    let expected = 10f32.powf(-6.0 / 20.0);
    for channel in &out {
        assert!(
            (channel[BLOCK - 1] - expected).abs() < 1e-3,
            "{}",
            channel[BLOCK - 1]
        );
    }
}

/// The plugin's state property in the host's saved state: the plugin's own chunk.
#[expect(
    clippy::unwrap_used,
    reason = "a test helper fails by panicking, as the tests calling it do"
)]
fn plugin_state(saved: &[u8]) -> serde_json::Value {
    use base64::Engine as _;
    let saved: serde_json::Value = serde_json::from_slice(saved).unwrap();
    let key = format!("{GAIN_URI}#state");
    let property = saved["properties"]
        .as_array()
        .unwrap()
        .iter()
        .find(|property| property["key"] == key.as_str())
        .unwrap_or_else(|| panic!("no {key}: {saved}"));
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(property["value"].as_str().unwrap())
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[test]
fn a_factory_preset_loads_its_ports_and_state_in_every_layout() {
    use nova_plugin_host::FormatInstance;
    let dir = common::scratch("lv2-backend-presets");
    let bundle = common::lv2_example(&dir, "gain", "nova_gain", "nova-gain");
    for uri in [GAIN_URI.to_string(), format!("{GAIN_URI}#mono")] {
        let description = scan_file(&bundle, false)
            .unwrap()
            .into_iter()
            .find(|description| description.id == uri)
            .unwrap();
        let FormatInstance::Lv2(mut plugin) =
            FormatInstance::load(&description, &Default::default()).unwrap()
        else {
            panic!("an LV2 instance")
        };
        // Only the bundle's own presets, none of the user's.
        plugin.set_preset_folder(dir.join("no-user-presets"));
        let presets = plugin.presets();
        let names: Vec<&str> = presets.iter().map(|preset| preset.name.as_str()).collect();
        assert_eq!(names.len(), 3, "{names:?}");
        let pad = presets
            .iter()
            .find(|preset| preset.name == "Pad -12 dB")
            .unwrap();
        assert!(pad.factory);
        let nova_plugin_host::PresetRef::Lv2 { uri: preset } = &pad.preset else {
            panic!("{pad:?}")
        };
        assert_eq!(preset, &format!("{GAIN_URI}#preset-02-pad"));
        plugin.load_preset(preset).unwrap();
        let gain = param(&plugin, "Gain");
        assert_eq!(plugin.param_value(gain), Some(-12.0), "the port value");
        // The state came too: the editor's current preset is only in the chunk.
        let state = plugin_state(&plugin.save_state().unwrap());
        assert_eq!(state["editor"]["nova"]["preset"], "02-pad", "{state}");
    }
}

#[test]
fn the_midnam_interface_names_the_keys_of_a_plugin_that_names_them() {
    let dir = common::scratch("lv2-backend-midnam");
    let probe = common::lv2_example(
        &dir,
        "latency-probe",
        "nova_latency_probe",
        "nova-latency-probe",
    );
    let (document, model) =
        common::lv2_ffi::midnam(&probe, "https://freqlab.com/plugins/nova-latency-probe")
            .expect("the probe names its keys");
    assert!(document.starts_with("<?xml"), "{document}");
    assert!(
        document.contains(&format!("<Model>{model}</Model>")),
        "{document}"
    );
    assert!(document.contains("<Note Number=\"36\" Name=\"Kick\"/>"));
    assert!(document.contains("<ChannelNameSetAssign Channel=\"10\" NameSet=\"Names 2\"/>"));
    assert!(document.contains("<Note Number=\"38\" Name=\"Snare\"/>"));
    assert!(
        model.starts_with("Nova Latency Probe "),
        "unique per instance: {model}"
    );

    let gain = common::lv2_example(&dir, "gain", "nova_gain", "nova-gain");
    assert!(
        common::lv2_ffi::midnam(&gain, GAIN_URI).is_none(),
        "a plugin without key names offers no MIDNAM"
    );
}
