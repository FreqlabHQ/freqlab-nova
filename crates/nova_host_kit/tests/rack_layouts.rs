//! The rack's buses as a host negotiates them, with no plugin loaded. An empty slot passes
//! the main audio (adapted between layouts) and the events through, bypassed or not.

#![expect(
    clippy::expect_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests)"
)]

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use nova_host_kit::plugin::Isolation;
use nova_host_kit::rack::{RackAudio, RackEntry, RackKind, RackNetwork, RackSpec, UiSource};
use nova_host_kit::slot::LatencyMode;
use nova_plugin_api::layout::{
    BusDecl, BusDirection, ChannelLayout, IoConfig, LayoutKind, SpeakerMask, speaker::*,
};
use nova_plugin_api::testing::NativeTestHost;
use nova_plugin_api::{
    AudioPortConfigRequest, AudioPortType, HostNote, InputEvent, LoadedFormat, LogConfig,
    OutputEvent, ParamValueEvent, PluginDescriptor, PluginFeature,
};

// Every guarded block (the graph's processing) runs without allocating, or the test
// binary aborts.
#[global_allocator]
static ALLOCATOR: nova_alloc_check::CheckingAllocator = nova_alloc_check::CheckingAllocator;

const FX: &str = "com.freqlab.test.rack-layouts.fx";
const INSTRUMENT: &str = "com.freqlab.test.rack-layouts.instrument";
const NOTES: &str = "com.freqlab.test.rack-layouts.notes";
const BYPASS: u32 = 1;
const MACROS: [u32; 1] = [10];
const BLOCK: u32 = 64;
/// Blocks past the slot's 30 ms fade at 48 kHz.
const SETTLE: usize = 30;

static MONO: ChannelLayout = ChannelLayout::MONO;
static STEREO: ChannelLayout = ChannelLayout::STEREO;
const FIVE_ONE_POSITIONS: [u8; 6] = [
    FRONT_LEFT,
    FRONT_RIGHT,
    FRONT_CENTER,
    LOW_FREQUENCY,
    BACK_LEFT,
    BACK_RIGHT,
];
static FIVE_ONE: ChannelLayout = ChannelLayout {
    name: "5.1",
    channels: 6,
    kind: LayoutKind::Surround(&FIVE_ONE_POSITIONS),
};
const SEVEN_ONE_FOUR_POSITIONS: [u8; 12] = [
    FRONT_LEFT,
    FRONT_RIGHT,
    FRONT_CENTER,
    LOW_FREQUENCY,
    BACK_LEFT,
    BACK_RIGHT,
    SIDE_LEFT,
    SIDE_RIGHT,
    TOP_FRONT_LEFT,
    TOP_FRONT_RIGHT,
    TOP_BACK_LEFT,
    TOP_BACK_RIGHT,
];
static SEVEN_ONE_FOUR: ChannelLayout = ChannelLayout {
    name: "7.1.4",
    channels: 12,
    kind: LayoutKind::Surround(&SEVEN_ONE_FOUR_POSITIONS),
};

const fn symmetric(layout: &'static ChannelLayout) -> IoConfig {
    IoConfig {
        input: Some(layout),
        output: layout,
    }
}

const fn stereo_bus(name: &'static str, direction: BusDirection, active: bool) -> BusDecl {
    BusDecl {
        key: name,
        name,
        direction,
        channels: 2,
        layout: &STEREO,
        default_active: active,
    }
}

static FX_CONFIGS: [IoConfig; 4] = [
    symmetric(&STEREO),
    symmetric(&MONO),
    symmetric(&FIVE_ONE),
    symmetric(&SEVEN_ONE_FOUR),
];
static FX_BUSES: [BusDecl; 2] = [
    stereo_bus("Sidechain 1", BusDirection::Input, true),
    stereo_bus("Sidechain 2", BusDirection::Input, false),
];

static INSTRUMENT_CONFIGS: [IoConfig; 1] = [IoConfig {
    input: None,
    output: &STEREO,
}];
/// An audio input, then 31 stereo aux outputs: 32 stereo outputs with the main one.
static INSTRUMENT_BUSES: [BusDecl; 32] = {
    let mut buses = [stereo_bus("Aux", BusDirection::Output, true); 32];
    buses[0] = stereo_bus("Audio In", BusDirection::Input, true);
    buses
};

const fn descriptor(id: &'static str, features: &'static [PluginFeature]) -> PluginDescriptor {
    PluginDescriptor {
        id,
        name: id,
        vendor: "Freqlab",
        url: "",
        manual_url: "",
        support_url: "",
        version: "0.1.0",
        description: "",
        features,
        auv2: None,
        vst3: None,
        lv2: None,
        aax: None,
    }
}

static DESCRIPTORS: [PluginDescriptor; 3] = [
    descriptor(FX, &[PluginFeature::AudioEffect]),
    descriptor(INSTRUMENT, &[PluginFeature::Instrument]),
    descriptor(NOTES, &[PluginFeature::NoteEffect]),
];

const fn spec(plugin_id: &'static str, kind: RackKind, audio: RackAudio) -> RackSpec {
    RackSpec {
        plugin_id,
        name: plugin_id,
        kind,
        audio,
        macro_ids: &MACROS,
        bypass_id: BYPASS,
        ui: UiSource::DevServer("http://127.0.0.1:1"),
        editor_helper: &[],
        product: "Nova Rack Layouts Test",
        setup: None,
        network: RackNetwork::OFFLINE,
        isolation: Isolation::InProcess,
        latency: LatencyMode::Exact,
    }
}

static SPECS: [RackSpec; 3] = [
    spec(
        FX,
        RackKind::Effect,
        RackAudio::new(&FX_CONFIGS, &FX_BUSES).with_any_pair(),
    ),
    spec(
        INSTRUMENT,
        RackKind::Instrument,
        RackAudio::new(&INSTRUMENT_CONFIGS, &INSTRUMENT_BUSES),
    ),
    spec(NOTES, RackKind::NoteEffect, RackAudio::NONE),
];

static ENTRY: RackEntry = RackEntry::new(
    &DESCRIPTORS,
    &SPECS,
    LogConfig::new("nova-rack-layouts-test", None),
);

/// The tests one at a time, each with the rack's files in a fresh folder of its own.
static SERIAL: Mutex<()> = Mutex::new(());

struct Rack {
    host: NativeTestHost,
    data: PathBuf,
    _serial: MutexGuard<'static, ()>,
}

impl Drop for Rack {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.data);
    }
}

fn rack(id: &str, test: &str) -> Rack {
    let serial = SERIAL.lock().unwrap_or_else(|poison| poison.into_inner());
    let data =
        std::env::temp_dir().join(format!("nova-rack-layouts-{test}-{}", std::process::id()));
    // SAFETY: the tests in this binary run one at a time (`SERIAL`) and set it before the
    // rack reads it; nothing else in the binary reads the environment.
    unsafe { std::env::set_var(nova_host_kit::rack::DATA_ENV, &data) };
    let host = NativeTestHost::new(&ENTRY, id, LoadedFormat::Clap).expect("the rack");
    Rack {
        host,
        data,
        _serial: serial,
    }
}

fn surround(is_input: bool, positions: &[u8]) -> AudioPortConfigRequest {
    AudioPortConfigRequest {
        is_input,
        port_index: 0,
        channel_count: positions.len() as u32,
        port_type: AudioPortType::Surround,
        speakers: SpeakerMask::from_positions(positions),
        ambisonic: None,
    }
}

fn count(is_input: bool, port_index: u32, channels: u32) -> AudioPortConfigRequest {
    AudioPortConfigRequest {
        is_input,
        port_index,
        channel_count: channels,
        port_type: AudioPortType::Unspecified,
        speakers: SpeakerMask::empty(),
        ambisonic: None,
    }
}

fn apply(host: &NativeTestHost, requests: &[AudioPortConfigRequest]) {
    host.instance()
        .configurable_audio_ports()
        .expect("configurable ports")
        .apply_audio_port_configuration(requests)
        .expect("the layout");
}

/// `channels` channels each holding its own level, `(channel + 1) / 10`.
fn numbered(channels: usize) -> Vec<Vec<f32>> {
    (0..channels)
        .map(|channel| vec![(channel + 1) as f32 / 10.0; BLOCK as usize])
        .collect()
}

/// Each channel's last sample.
fn levels(port: &[Vec<f32>]) -> Vec<f32> {
    port.iter()
        .map(|channel| channel.last().copied().unwrap_or(0.0))
        .collect()
}

#[test]
fn an_effect_takes_7_1_4_and_passes_every_channel_through() {
    let mut rack = rack(FX, "seven-one-four");
    let ports = rack.host.instance().audio_ports().expect("audio ports");
    let names: Vec<String> = (0..ports.audio_port_count(true))
        .filter_map(|index| ports.audio_port_info(index, true))
        .map(|info| format!("{} {}", info.name, info.default_active))
        .collect();
    assert_eq!(
        names,
        ["Input true", "Sidechain 1 true", "Sidechain 2 false"]
    );

    apply(
        &rack.host,
        &[
            surround(true, &SEVEN_ONE_FOUR_POSITIONS),
            surround(false, &SEVEN_ONE_FOUR_POSITIONS),
        ],
    );
    let main = ports.audio_port_info(0, false).expect("the main output");
    assert_eq!(
        (main.channel_count, main.port_type),
        (12, AudioPortType::Surround)
    );
    let surround_ext = rack
        .host
        .instance()
        .surround()
        .expect("a surround extension");
    assert_eq!(
        surround_ext.channel_map(false, 0),
        Some(&SEVEN_ONE_FOUR_POSITIONS[..])
    );

    rack.host.activate(48_000.0, 1, BLOCK).expect("activate");
    let input = numbered(12);
    let mut output = None;
    for _ in 0..SETTLE {
        output = Some(
            rack.host
                .process(BLOCK, &[input.clone(), numbered(2), numbered(2)], &[], None)
                .expect("process"),
        );
    }
    let output = output.expect("a block");
    assert_eq!(levels(&output.ports[0]), levels(&input));
}

#[test]
fn mono_in_and_5_1_out_meet_in_the_front_pair() {
    let mut rack = rack(FX, "mono-five-one");
    apply(
        &rack.host,
        &[count(true, 0, 1), surround(false, &FIVE_ONE_POSITIONS)],
    );
    rack.host.activate(48_000.0, 1, BLOCK).expect("activate");
    let mut out = Vec::new();
    for _ in 0..SETTLE {
        out = rack
            .host
            .process(BLOCK, &[vec![vec![0.5; BLOCK as usize]]], &[], None)
            .expect("process")
            .ports;
    }
    let levels = levels(&out[0]);
    assert_eq!(levels.len(), 6);
    assert!(levels[0] > 0.0 && levels[0] == levels[1], "{levels:?}");
    assert!(levels[2..].iter().all(|&level| level == 0.0), "{levels:?}");
}

#[test]
fn a_layout_the_rack_does_not_declare_is_refused() {
    let rack = rack(FX, "refused");
    let ports = rack
        .host
        .instance()
        .configurable_audio_ports()
        .expect("configurable ports");
    assert!(!ports.can_apply_audio_port_configuration(&[count(true, 0, 3)]));
    // A sidechain takes any main layout; a port past the last doesn't exist.
    assert!(ports.can_apply_audio_port_configuration(&[surround(true, &FIVE_ONE_POSITIONS)]));
    assert!(ports.can_apply_audio_port_configuration(&[count(true, 2, 12)]));
    assert!(!ports.can_apply_audio_port_configuration(&[count(true, 3, 2)]));
}

#[test]
fn an_instrument_has_32_stereo_outputs() {
    let mut rack = rack(INSTRUMENT, "instrument");
    let ports = rack.host.instance().audio_ports().expect("audio ports");
    assert_eq!(ports.audio_port_count(false), 32);
    assert_eq!(ports.audio_port_count(true), 1);
    let input = ports.audio_port_info(0, true).expect("the audio input");
    assert!(
        !input.flags.is_main,
        "an instrument's audio input is an extra bus"
    );
    assert!(ports.audio_port_info(0, false).expect("main").flags.is_main);
    assert!(
        !ports
            .audio_port_info(31, false)
            .expect("aux 31")
            .flags
            .is_main
    );

    rack.host.activate(48_000.0, 1, BLOCK).expect("activate");
    let output = rack
        .host
        .process(BLOCK, &[numbered(2)], &[], None)
        .expect("process");
    assert_eq!(output.ports.len(), 32);
    assert!(output.ports.iter().all(|port| port.len() == 2));
}

fn note_on(time: u32) -> InputEvent<'static> {
    InputEvent::NoteOn(HostNote {
        time,
        note_id: 7,
        port_index: 0,
        channel: 0,
        key: 60,
        velocity: 0.8,
    })
}

/// When the block's notes leave the rack, by their time.
fn note_times(host: &NativeTestHost) -> Vec<u32> {
    host.output_events()
        .filter_map(|event| match event {
            OutputEvent::NoteOn(note) => Some(note.time),
            OutputEvent::Midi(midi) => Some(midi.time),
            _ => None,
        })
        .collect()
}

#[test]
fn a_note_effect_has_no_audio_and_passes_notes_on_time() {
    let mut rack = rack(NOTES, "notes");
    let ports = rack.host.instance().audio_ports().expect("audio ports");
    assert_eq!(
        (ports.audio_port_count(true), ports.audio_port_count(false)),
        (0, 0)
    );
    rack.host.activate(48_000.0, 1, BLOCK).expect("activate");
    rack.host
        .process(BLOCK, &[], &[note_on(10)], None)
        .expect("process");
    assert_eq!(note_times(&rack.host), [10], "the note, at its time");

    // Bypassed, the notes still go through.
    let bypass = InputEvent::ParamValue(ParamValueEvent {
        time: 0,
        param_id: BYPASS,
        value: 1.0,
        note_id: -1,
        port_index: -1,
        channel: -1,
        key: -1,
    });
    rack.host
        .process(BLOCK, &[], &[bypass], None)
        .expect("process");
    rack.host.run_main_thread();
    rack.host
        .process(BLOCK, &[], &[note_on(20)], None)
        .expect("process");
    assert_eq!(note_times(&rack.host), [20], "the note, bypassed");
}
