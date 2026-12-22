//! The optional CLAP extensions, host side, against Nova's built plugins: bus layouts
//! (audio-ports-config, configurable-audio-ports, surround, ambisonic), presets (discovery
//! and preset-load), remote controls, voice info, track info, parameter indication,
//! state contexts and transport requests.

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

use std::path::PathBuf;
use std::sync::OnceLock;

use nova_graph::EventBuffer;
use nova_plugin_host::{
    AutomationState, ClapInstance, ClapLibrary, HostError, HostInfo, HostRequest, HostedPlugin,
    PortLayout, PortRequest, PortShape, PresetLocation, StateContext, TrackInfo, TransportRequest,
};

fn plugins() -> &'static (PathBuf, PathBuf, PathBuf) {
    static PLUGINS: OnceLock<(PathBuf, PathBuf, PathBuf)> = OnceLock::new();
    PLUGINS.get_or_init(|| {
        let dir = common::scratch("extensions");
        (
            common::gain(&dir),
            common::synth(&dir),
            common::latency_probe(&dir),
        )
    })
}

fn gain() -> ClapInstance {
    ClapInstance::load(&plugins().0, "com.freqlab.nova-gain", &HostInfo::default()).unwrap()
}

fn synth() -> ClapInstance {
    ClapInstance::load(&plugins().1, "com.freqlab.nova-synth", &HostInfo::default()).unwrap()
}

fn channels(instance: &ClapInstance, input: bool) -> Vec<u32> {
    instance
        .audio_ports(input)
        .iter()
        .map(|port| port.channels)
        .collect()
}

#[test]
fn an_instrument_offers_named_output_sets_and_the_host_switches_between_them() {
    let mut synth = synth();
    let configs = synth.audio_port_configs();
    let names: Vec<(u32, &str)> = configs.iter().map(|c| (c.id, c.name.as_str())).collect();
    assert_eq!(names, [(0, "Main + Dry"), (1, "Main only")]);
    assert_eq!(configs[0].output_ports, 2);
    assert_eq!(configs[0].main_input, None, "an instrument");
    assert_eq!(configs[0].main_output.as_ref().map(|m| m.0), Some(2));
    assert_eq!(synth.current_audio_port_config(), Some(0));
    assert_eq!(channels(&synth, false), [2, 2]);
    synth.select_audio_port_config(1).unwrap();
    assert_eq!(synth.current_audio_port_config(), Some(1));
    assert_eq!(channels(&synth, false), [2], "the Dry Out port is gone");
    assert_eq!(
        synth.select_audio_port_config(7),
        Err(HostError::Refused("audio-ports-config.select"))
    );
    let processor = synth.activate(48_000.0, 1, 256).unwrap();
    assert_eq!(synth.select_audio_port_config(0), Err(HostError::Active));
    drop(processor);
    synth.select_audio_port_config(0).unwrap();
    assert_eq!(channels(&synth, false), [2, 2]);
}

#[test]
fn an_effect_is_configured_to_5_1_and_7_1_4_through_the_interface_every_format_shares() {
    let mut gain = gain();
    common::gain_takes_surround_layouts(&mut gain, true);
    // Speakers it doesn't declare, at a width it has (6.1's).
    let stereo = gain.port_shapes();
    assert_eq!(
        HostedPlugin::configure_ports(&mut gain, &common::surround(&common::SEVEN_ZERO)),
        Err(HostError::Refused(
            "configurable-audio-ports.apply_configuration"
        ))
    );
    assert_eq!(gain.port_shapes(), stereo);
    // Ambisonics read back with the ambisonic extension's configuration.
    use clap_sys::ext::ambisonic::{
        CLAP_AMBISONIC_NORMALIZATION_SN3D, CLAP_AMBISONIC_ORDERING_ACN,
    };
    let ambix = PortLayout::Ambisonic {
        ordering: CLAP_AMBISONIC_ORDERING_ACN,
        normalization: CLAP_AMBISONIC_NORMALIZATION_SN3D,
    };
    HostedPlugin::configure_ports(&mut gain, &common::main_ports(16, ambix.clone())).unwrap();
    let third_order = PortShape {
        channels: 16,
        layout: ambix,
    };
    assert_eq!(gain.port_shapes().outputs, [third_order]);
    // What no plugin could take is refused before it is asked.
    let mut twice = common::main_ports(2, PortLayout::Stereo);
    twice.push(twice[0].clone());
    assert!(matches!(
        HostedPlugin::configure_ports(&mut gain, &twice),
        Err(HostError::InvalidArgument(_))
    ));
    assert!(matches!(
        HostedPlugin::configure_ports(&mut gain, &common::main_ports(3, PortLayout::Stereo)),
        Err(HostError::InvalidArgument(_))
    ));
}

#[test]
fn a_plugin_without_configurable_audio_ports_cant_be_configured() {
    let dir = common::scratch("extensions-unconfigurable");
    let (bundle, _) = common::misbehaving(&dir);
    let mut plugin =
        ClapInstance::load(&bundle, &common::misbehave_id("good"), &HostInfo::default()).unwrap();
    assert_eq!(
        HostedPlugin::configure_ports(&mut plugin, &common::main_ports(2, PortLayout::Stereo)),
        Err(HostError::Unsupported("clap.configurable-audio-ports"))
    );
}

#[test]
fn an_effect_takes_surround_and_ambisonic_layouts() {
    let mut gain = gain();
    let main = |channels: u32, layout: PortLayout| {
        [true, false].map(|is_input| PortRequest {
            is_input,
            port_index: 0,
            channels,
            layout: layout.clone(),
        })
    };
    let five_one = main(6, PortLayout::Surround(vec![0, 1, 2, 3, 4, 5]));
    assert!(gain.can_configure_audio_ports(&five_one));
    gain.configure_audio_ports(&five_one).unwrap();
    assert_eq!(channels(&gain, true), [6]);
    assert_eq!(channels(&gain, false), [6]);
    assert_eq!(gain.audio_ports(false)[0].port_type, "surround");
    assert_eq!(gain.channel_map(false, 0), Some(vec![0, 1, 2, 3, 4, 5]));
    // Speakers the plugin doesn't offer are refused, and a map must fit the count.
    let odd = main(6, PortLayout::Surround(vec![0, 1, 2, 3, 9, 10]));
    assert!(!gain.can_configure_audio_ports(&odd));
    assert!(gain.configure_audio_ports(&odd).is_err());
    assert!(matches!(
        gain.configure_audio_ports(&main(4, PortLayout::Surround(vec![0, 1]))),
        Err(HostError::InvalidArgument(_))
    ));
    // First-order ambisonics, ACN/SN3D.
    use clap_sys::ext::ambisonic::{
        CLAP_AMBISONIC_NORMALIZATION_SN3D, CLAP_AMBISONIC_ORDERING_ACN,
    };
    let ambix = main(
        4,
        PortLayout::Ambisonic {
            ordering: CLAP_AMBISONIC_ORDERING_ACN,
            normalization: CLAP_AMBISONIC_NORMALIZATION_SN3D,
        },
    );
    gain.configure_audio_ports(&ambix).unwrap();
    assert_eq!(channels(&gain, false), [4]);
    assert_eq!(
        gain.ambisonic_config(false, 0),
        Some((
            CLAP_AMBISONIC_ORDERING_ACN,
            CLAP_AMBISONIC_NORMALIZATION_SN3D
        ))
    );
    gain.configure_audio_ports(&main(2, PortLayout::Stereo))
        .unwrap();
    assert_eq!(channels(&gain, false), [2]);
    // The new layout is what activation and processing use.
    gain.configure_audio_ports(&main(6, PortLayout::Channels))
        .unwrap();
    let mut processor = gain.activate(48_000.0, 1, 128).unwrap();
    let input = vec![vec![0.5_f32; 128]; 6];
    let mut output = vec![vec![0.0_f32; 128]; 6];
    let events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    processor.process_block(
        128,
        &input,
        &mut output,
        (&events_in, &mut events_out),
        None,
    );
    assert!(
        output
            .iter()
            .all(|channel| (channel[127] - 0.5).abs() < 1e-4)
    );
}

#[test]
fn factory_presets_are_listed_without_an_instance_and_load_by_key() {
    let library = ClapLibrary::load(&plugins().1).unwrap();
    let discovery = library.discover_presets();
    assert_eq!(discovery.locations[0].location, PresetLocation::Plugin);
    let names: Vec<&str> = discovery
        .presets
        .iter()
        .filter(|p| p.location == PresetLocation::Plugin)
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(names, ["Warm Pad", "Pluck", "Sub Bass"]);
    let pad = &discovery.presets[0];
    assert_eq!(pad.load_key, "01-warm-pad");
    assert_eq!(pad.plugin_ids, ["com.freqlab.nova-synth"]);
    // The category, then the preset's character tags.
    assert_eq!(pad.features, ["pad", "Warm", "Analog", "Slow Attack"]);
    assert_eq!(pad.description, "Slow saw pad with a soft filter");

    let mut synth = synth();
    synth
        .load_preset(&PresetLocation::Plugin, "03-sub-bass")
        .unwrap();
    let state = String::from_utf8(synth.save_state().unwrap()).unwrap();
    assert!(state.contains("\"cutoff\":600.0"), "{state}");
    let requests = synth.poll();
    assert!(
        requests.contains(&HostRequest::PresetLoaded {
            location: PresetLocation::Plugin,
            load_key: "03-sub-bass".into()
        }),
        "{requests:?}"
    );
    assert!(
        synth
            .load_preset(&PresetLocation::Plugin, "no-such-preset")
            .is_err()
    );
    assert!(gain().load_preset(&PresetLocation::Plugin, "x").is_err());
}

#[test]
fn remote_control_pages_and_voice_info_come_from_the_instrument() {
    let mut synth = synth();
    let pages = synth.remote_control_pages();
    let names: Vec<&str> = pages.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["Tone", "Envelope"]);
    let attack = synth
        .params()
        .into_iter()
        .find(|p| p.name == "Attack")
        .unwrap()
        .id;
    assert_eq!(pages[1].params[0], attack);
    let voices = synth
        .params()
        .into_iter()
        .find(|p| p.name == "Voices")
        .unwrap()
        .id;
    assert_eq!(pages[0].params[6], voices);
    let info = synth.voice_info().unwrap();
    assert_eq!(info.voice_capacity, 16);
    assert!(info.supports_overlapping_notes);
    assert!(synth.note_names().is_empty(), "the synth names no notes");
    // Track info and parameter indication reach a plugin that listens.
    assert!(synth.set_track_info(TrackInfo {
        name: Some("Lead".into()),
        color: Some([0, 128, 255, 255]),
        channels: Some((2, "stereo".into())),
        ..TrackInfo::default()
    }));
    assert!(synth.indicate_mapping(
        attack,
        Some((Some([255, 0, 0, 255]), "Knob 1", "MIDI CC 21"))
    ));
    assert!(synth.indicate_mapping(attack, None));
    assert!(synth.indicate_automation(attack, AutomationState::Playing, None));
    // Nova saves the same state for every context (no state-context extension).
    let project = synth.save_state_for(StateContext::Project).unwrap();
    assert_eq!(project, synth.save_state().unwrap());
    synth
        .load_state_for(StateContext::Preset, &project)
        .unwrap();
}

#[test]
fn a_plugin_asks_the_host_to_move_and_start_its_transport() {
    let mut probe = ClapInstance::load(
        &plugins().2,
        "com.freqlab.nova-latency-probe",
        &HostInfo::default(),
    )
    .unwrap();
    let request = probe
        .params()
        .into_iter()
        .find(|p| p.name.to_lowercase().contains("transport"))
        .expect("the probe's transport switch")
        .id;
    let mut processor = probe.activate(48_000.0, 1, 256).unwrap();
    probe.set_param(request, 1.0).unwrap();
    let input = vec![vec![0.0_f32; 256]; 2];
    let mut output = vec![vec![0.0_f32; 256]; 2];
    let mut events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    let mut transport = Vec::new();
    for _ in 0..50 {
        events_in.clear();
        events_out.clear();
        processor.process_block(
            256,
            &input,
            &mut output,
            (&events_in, &mut events_out),
            None,
        );
        for request in probe.poll() {
            if let HostRequest::Transport(wanted) = request {
                transport.push(wanted);
            }
        }
        if transport.len() >= 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(
        transport,
        [TransportRequest::Jump(4.0), TransportRequest::Continue]
    );
}
