use nova_plugin_api::layout::{SpeakerMask, speaker::*};
use nova_plugin_api::{AudioPortConfigRequest, AudioPortType};

use super::*;

static MONO: ChannelLayout = ChannelLayout::MONO;
static STEREO: ChannelLayout = ChannelLayout::STEREO;
static FIVE_ONE: ChannelLayout = ChannelLayout {
    name: "5.1",
    channels: 6,
    kind: LayoutKind::Surround(&[
        FRONT_LEFT,
        FRONT_RIGHT,
        FRONT_CENTER,
        LOW_FREQUENCY,
        BACK_LEFT,
        BACK_RIGHT,
    ]),
};
static DISCRETE_6: ChannelLayout = ChannelLayout {
    name: "discrete-6",
    channels: 6,
    kind: LayoutKind::Discrete,
};
static AMBISONIC_7: ChannelLayout = ChannelLayout {
    name: "ambisonic-7",
    channels: 64,
    kind: LayoutKind::Ambisonic(7),
};

const fn symmetric(layout: &'static ChannelLayout) -> IoConfig {
    IoConfig {
        input: Some(layout),
        output: layout,
    }
}

static EFFECT_CONFIGS: [IoConfig; 5] = [
    symmetric(&STEREO),
    symmetric(&MONO),
    symmetric(&FIVE_ONE),
    symmetric(&DISCRETE_6),
    symmetric(&AMBISONIC_7),
];

const fn sidechain(key: &'static str) -> BusDecl {
    BusDecl {
        key,
        name: key,
        direction: BusDirection::Input,
        channels: 2,
        layout: &STEREO,
        default_active: true,
    }
}

static SIDECHAINS: [BusDecl; 2] = [sidechain("sidechain_1"), sidechain("sidechain_2")];

static INSTRUMENT_CONFIGS: [IoConfig; 2] = [
    IoConfig {
        input: None,
        output: &STEREO,
    },
    IoConfig {
        input: None,
        output: &FIVE_ONE,
    },
];

static INSTRUMENT_BUSES: [BusDecl; 2] = [
    sidechain("audio_in"),
    BusDecl {
        key: "aux_1",
        name: "Aux 1",
        direction: BusDirection::Output,
        channels: 2,
        layout: &STEREO,
        default_active: true,
    },
];

fn effect(any_pair: bool) -> RackAudio {
    let audio = RackAudio::new(&EFFECT_CONFIGS, &SIDECHAINS);
    if any_pair {
        audio.with_any_pair()
    } else {
        audio
    }
}

fn request(is_input: bool, port_index: u32, channels: u32) -> AudioPortConfigRequest {
    AudioPortConfigRequest {
        is_input,
        port_index,
        channel_count: channels,
        port_type: AudioPortType::Unspecified,
        speakers: SpeakerMask::empty(),
        ambisonic: None,
    }
}

fn surround(is_input: bool, port_index: u32, positions: &[u8]) -> AudioPortConfigRequest {
    AudioPortConfigRequest {
        port_type: AudioPortType::Surround,
        speakers: SpeakerMask::from_positions(positions),
        ..request(is_input, port_index, positions.len() as u32)
    }
}

fn names(buses: &[&ChannelLayout]) -> Vec<&'static str> {
    buses.iter().map(|bus| bus.name).collect()
}

#[test]
fn an_effect_starts_with_its_first_layout_and_declared_sidechains() {
    let layout = RackLayout::declared(RackKind::Effect, &effect(true));
    assert_eq!(names(&layout.inputs), ["stereo", "stereo", "stereo"]);
    assert_eq!(names(&layout.outputs), ["stereo"]);
}

#[test]
fn any_pair_takes_each_main_bus_on_its_own() {
    let audio = effect(true);
    let layout = RackLayout::declared(RackKind::Effect, &audio);
    let mono_to_five_one = layout
        .requested(
            RackKind::Effect,
            &audio,
            &[request(true, 0, 1), surround(false, 0, FIVE_ONE_POSITIONS)],
        )
        .unwrap();
    assert_eq!(names(&mono_to_five_one.inputs)[0], "mono");
    assert_eq!(names(&mono_to_five_one.outputs), ["5.1"]);
    // No declared layout has three channels.
    assert!(
        layout
            .requested(RackKind::Effect, &audio, &[request(true, 0, 3)])
            .is_none()
    );
}

const FIVE_ONE_POSITIONS: &[u8] = &[
    FRONT_LEFT,
    FRONT_RIGHT,
    FRONT_CENTER,
    LOW_FREQUENCY,
    BACK_LEFT,
    BACK_RIGHT,
];

#[test]
fn declared_pairs_move_together() {
    let audio = effect(false);
    let layout = RackLayout::declared(RackKind::Effect, &audio);
    assert!(
        layout
            .requested(
                RackKind::Effect,
                &audio,
                &[request(true, 0, 1), request(false, 0, 2)]
            )
            .is_none()
    );
    // One side asked: the other follows to the pair that fits.
    let mono = layout
        .requested(RackKind::Effect, &audio, &[request(true, 0, 1)])
        .unwrap();
    assert_eq!(
        (mono.inputs[0].name, mono.outputs[0].name),
        ("mono", "mono")
    );
}

#[test]
fn a_count_alone_takes_the_first_layout_of_that_width_and_speakers_pick_theirs() {
    let audio = effect(true);
    let layout = RackLayout::declared(RackKind::Effect, &audio);
    let by_count = layout
        .requested(RackKind::Effect, &audio, &[request(true, 1, 6)])
        .unwrap();
    assert_eq!(by_count.inputs[1].name, "5.1");
    // Six channels as speakers 5.1 doesn't have: the discrete layout of that width.
    let side = [
        FRONT_LEFT,
        FRONT_RIGHT,
        FRONT_CENTER,
        LOW_FREQUENCY,
        SIDE_LEFT,
        SIDE_RIGHT,
    ];
    let discrete = layout
        .requested(RackKind::Effect, &audio, &[surround(true, 1, &side)])
        .unwrap();
    assert_eq!(discrete.inputs[1].name, "discrete-6");
}

#[test]
fn sidechains_take_any_main_layout_and_aux_outputs_keep_theirs() {
    let audio = RackAudio::new(&INSTRUMENT_CONFIGS, &INSTRUMENT_BUSES);
    let layout = RackLayout::declared(RackKind::Instrument, &audio);
    assert_eq!(names(&layout.inputs), ["stereo"]);
    assert_eq!(names(&layout.outputs), ["stereo", "stereo"]);
    // The instrument's audio input is an extra bus: it takes the outputs' layouts.
    let surround_in = layout
        .requested(
            RackKind::Instrument,
            &audio,
            &[surround(true, 0, FIVE_ONE_POSITIONS)],
        )
        .unwrap();
    assert_eq!(surround_in.inputs[0].name, "5.1");
    assert!(
        layout
            .requested(RackKind::Instrument, &audio, &[request(false, 1, 2)])
            .is_some()
    );
    assert!(
        layout
            .requested(RackKind::Instrument, &audio, &[request(false, 1, 6)])
            .is_none()
    );
    assert!(
        layout
            .requested(RackKind::Instrument, &audio, &[request(false, 2, 2)])
            .is_none()
    );
}

#[test]
fn a_side_past_the_matrix_ceiling_is_refused() {
    let audio = effect(true);
    let layout = RackLayout::declared(RackKind::Effect, &audio);
    // 64 + 6 + 2 channels fit; 64 + 64 + 2 is past the 128 the matrix maps.
    assert!(
        layout
            .requested(
                RackKind::Effect,
                &audio,
                &[request(true, 0, 64), request(true, 1, 6)]
            )
            .is_some()
    );
    assert!(
        layout
            .requested(
                RackKind::Effect,
                &audio,
                &[request(true, 0, 64), request(true, 1, 64)]
            )
            .is_none()
    );
    assert_eq!(MAX_MATRIX_CHANNELS, 128);
}

#[test]
fn a_note_effect_has_no_buses_and_takes_no_request() {
    let audio = RackAudio::NONE;
    let layout = RackLayout::declared(RackKind::NoteEffect, &audio);
    assert!(layout.inputs.is_empty() && layout.outputs.is_empty());
    assert!(
        layout
            .requested(RackKind::NoteEffect, &audio, &[request(false, 0, 2)])
            .is_none()
    );
}

#[test]
fn layouts_become_port_shapes() {
    assert_eq!(shape(&STEREO), PortShape::of_channels(2));
    assert_eq!(
        shape(&FIVE_ONE).layout,
        PortLayout::Surround(FIVE_ONE_POSITIONS.to_vec())
    );
    assert_eq!(shape(&DISCRETE_6).layout, PortLayout::Channels);
    assert_eq!(
        shape(&AMBISONIC_7).layout.ambisonic_config(),
        Some(AmbisonicConfig::ACN_SN3D)
    );
}
