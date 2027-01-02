//! Translations between VST3's units and the core's: speaker arrangements, note
//! expression values, the transport and MIDI 2.0 output.
//!
//! The arithmetic is clap-wrapper's wherever its builds defined behaviour that sessions or
//! plugins could depend on (note expression scaling, the transport's fixed-point
//! positions), so a block renders the same through either build.

use nova_plugin_api::layout::{AmbisonicConfig, AmbisonicOrdering, SpeakerMask};
use nova_plugin_api::{
    AudioPortConfigRequest, AudioPortInfo, AudioPortType, Chord, FrameRate, NoteExpression,
    PitchSet, Timecode, TransportEvent, TransportFlags,
};
pub(crate) use nova_speakers::vst3::channel_count;
use nova_speakers::vst3::{
    ambisonic_arrangement, arrangement_for_channels, arrangement_from_map, channel_map,
    is_ambisonic,
};
use vst3::Steinberg::Vst::SpeakerArr::{kMono, kStereo};
use vst3::Steinberg::Vst::{NoteExpressionTypeIDs_, ProcessContext, SpeakerArrangement};

use crate::buses::PortSources;

/// The arrangement a port offers: mono and stereo by type, a surround port's channel map,
/// an ambisonic port's ACN order, else one from its channel count.
pub(crate) fn arrangement_for_port(
    sources: &PortSources,
    info: &AudioPortInfo,
    is_input: bool,
    index: u32,
) -> SpeakerArrangement {
    let channels = info.channel_count;
    if channels > 0 {
        match info.port_type {
            AudioPortType::Mono if channels == 1 => return kMono,
            AudioPortType::Stereo if channels == 2 => return kStereo,
            AudioPortType::Surround => {
                if let Some(map) = sources
                    .surround
                    .as_ref()
                    .and_then(|surround| surround.channel_map(is_input, index))
                    .filter(|map| map.len() == channels as usize)
                {
                    if let Some(arrangement) = arrangement_from_map(map) {
                        return arrangement;
                    }
                    log::info!(
                        "vst3: the channel map of {} port {index} has no VST3 arrangement; using its channel count",
                        if is_input { "input" } else { "output" }
                    );
                }
            }
            AudioPortType::Ambisonic => {
                if let Some(config) = sources
                    .surround
                    .as_ref()
                    .and_then(|surround| surround.ambisonic_config(is_input, index))
                    && config.ordering == AmbisonicOrdering::Acn
                    && let Some(arrangement) = ambisonic_arrangement(channels)
                {
                    return arrangement;
                }
            }
            _ => {}
        }
    }
    arrangement_for_channels(channels)
}

/// What a host's `setBusArrangements` asks of one port, with the layout described where
/// VST3 says it (mono, stereo, a surround map or ambisonics), and the same request with
/// only the channel count, which the backend tries when the described one is refused.
pub(crate) fn port_requests(
    arrangement: SpeakerArrangement,
    is_input: bool,
    port_index: u32,
) -> (AudioPortConfigRequest, AudioPortConfigRequest) {
    let plain_type = match arrangement {
        a if a == kMono => AudioPortType::Mono,
        a if a == kStereo => AudioPortType::Stereo,
        _ => AudioPortType::Unspecified,
    };
    let undescribed = AudioPortConfigRequest {
        is_input,
        port_index,
        channel_count: channel_count(arrangement),
        port_type: plain_type,
        speakers: SpeakerMask::empty(),
        ambisonic: None,
    };
    let mut described = undescribed;
    if plain_type == AudioPortType::Unspecified {
        if is_ambisonic(arrangement) {
            described.port_type = AudioPortType::Ambisonic;
            described.ambisonic = Some(AmbisonicConfig::ACN_SN3D);
        } else if let Some(map) = channel_map(arrangement) {
            described.port_type = AudioPortType::Surround;
            described.speakers = SpeakerMask::from_positions(&map);
        }
    }
    (described, undescribed)
}

pub(crate) fn expression_from_vst3(type_id: u32) -> Option<NoteExpression> {
    use NoteExpressionTypeIDs_::*;
    Some(match type_id {
        id if id == kVolumeTypeID as u32 => NoteExpression::Volume,
        id if id == kPanTypeID as u32 => NoteExpression::Pan,
        id if id == kTuningTypeID as u32 => NoteExpression::Tuning,
        id if id == kVibratoTypeID as u32 => NoteExpression::Vibrato,
        id if id == kExpressionTypeID as u32 => NoteExpression::Expression,
        id if id == kBrightnessTypeID as u32 => NoteExpression::Brightness,
        _ => return None,
    })
}

/// A VST3 note expression value (0..1) in the core's units. Volume is VST3's 0..1 with
/// 0.25 at 0 dB, so ×4 gives the core's linear gain; tuning is ±120 semitones around 0.5.
pub(crate) fn expression_value_in(expression: NoteExpression, value: f64) -> f64 {
    match expression {
        NoteExpression::Volume => value * 4.0,
        NoteExpression::Tuning => (value - 0.5) * 2.0 * 120.0,
        _ => value,
    }
}

/// A core note expression as a VST3 type and value; pressure goes out as poly pressure
/// instead, so it has none.
pub(crate) fn expression_out(expression: NoteExpression, value: f64) -> Option<(u32, f64)> {
    use NoteExpressionTypeIDs_::*;
    let (type_id, value) = match expression {
        NoteExpression::Volume => (kVolumeTypeID, value / 4.0),
        NoteExpression::Pan => (kPanTypeID, value),
        NoteExpression::Tuning => (kTuningTypeID, 0.5 + value / 240.0),
        NoteExpression::Vibrato => (kVibratoTypeID, value),
        NoteExpression::Expression => (kExpressionTypeID, value),
        NoteExpression::Brightness => (kBrightnessTypeID, value),
        NoteExpression::Pressure => return None,
    };
    Some((type_id as u32, value.clamp(0.0, 1.0)))
}

/// The factor of CLAP's fixed-point beat and second positions.
const FIXED_POINT: f64 = (1_i64 << 31) as f64;

/// A position rounded to CLAP's fixed point, as the wrapper builds handed it to the
/// plugin, so positions (and anything a plugin derives from them) are bit-identical.
fn fixed(value: f64) -> f64 {
    (value * FIXED_POINT).round() / FIXED_POINT
}

/// Updates the block's transport from the host's process context as clap-wrapper did:
/// seconds always, beats when the host says it filled them, 120 bpm and 4/4 when it
/// didn't, the loop in beats only. Without a context, only the flags are cleared and the
/// positions keep their last values.
pub(crate) fn update_transport(transport: &mut TransportEvent, context: Option<&ProcessContext>) {
    use vst3::Steinberg::Vst::ProcessContext_::StatesAndFlags_::*;
    transport.time = 0;
    transport.flags = TransportFlags::empty();
    let Some(context) = context else {
        return;
    };
    let state = context.state;
    let has = |flag: u32| state & flag != 0;
    let mut flags = TransportFlags::HAS_SECONDS_TIMELINE;
    if has(kPlaying as u32) {
        flags |= TransportFlags::IS_PLAYING;
    }
    if has(kRecording as u32) {
        flags |= TransportFlags::IS_RECORDING;
    }
    if has(kCycleActive as u32) {
        flags |= TransportFlags::IS_LOOP_ACTIVE;
    }
    if has(kTempoValid as u32) {
        flags |= TransportFlags::HAS_TEMPO;
    }
    if has(kBarPositionValid as u32) || has(kProjectTimeMusicValid as u32) {
        flags |= TransportFlags::HAS_BEATS_TIMELINE;
    }
    if has(kTimeSigValid as u32) {
        flags |= TransportFlags::HAS_TIME_SIGNATURE;
    }
    transport.flags = flags;
    transport.song_position_seconds = fixed(context.projectTimeSamples as f64 / context.sampleRate);
    transport.song_position_beats = if has(kProjectTimeMusicValid as u32) {
        fixed(context.projectTimeMusic)
    } else {
        0.0
    };
    transport.tempo = if has(kTempoValid as u32) {
        context.tempo
    } else {
        120.0
    };
    transport.tempo_inc = 0.0;
    (transport.loop_start_beats, transport.loop_end_beats) = if has(kCycleValid as u32) {
        (fixed(context.cycleStartMusic), fixed(context.cycleEndMusic))
    } else {
        (0.0, 0.0)
    };
    transport.loop_start_seconds = 0.0;
    transport.loop_end_seconds = 0.0;
    (transport.tsig_num, transport.tsig_denom) = if has(kTimeSigValid as u32) {
        (
            context.timeSigNumerator as u16,
            context.timeSigDenominator as u16,
        )
    } else {
        (4, 4)
    };
    // Truncated to fixed point, not rounded, as the wrapper builds did.
    transport.bar_start_beats = if has(kBarPositionValid as u32) {
        ((context.barPositionMusic * FIXED_POINT) as i64) as f64 / FIXED_POINT
    } else {
        0.0
    };
    transport.bar_number = if has(kBarPositionValid as u32) {
        TransportEvent::bar_number_at(
            context.barPositionMusic,
            transport.tsig_num,
            transport.tsig_denom,
        )
    } else {
        0
    };
    transport.steady_time = has(kContTimeValid as u32).then_some(context.continousTimeSamples);
    transport.system_time_ns = has(kSystemTimeValid as u32)
        .then_some(context.systemTime)
        .and_then(|time| u64::try_from(time).ok());
    transport.timecode = has(kSmpteValid as u32)
        .then_some(context.frameRate)
        .filter(|rate| rate.framesPerSecond > 0)
        .map(|rate| {
            use vst3::Steinberg::Vst::FrameRate_::FrameRateFlags_::{kDropRate, kPullDownRate};
            Timecode {
                frame_rate: FrameRate {
                    frames_per_second: rate.framesPerSecond,
                    pull_down: rate.flags & kPullDownRate as u32 != 0,
                    drop_frame: rate.flags & kDropRate as u32 != 0,
                },
                offset_subframes: context.smpteOffsetSubframes,
            }
        });
    if has(kChordValid as u32) {
        transport.chord = Some(chord_of_context(&context.chord));
    }
    transport.samples_to_next_clock = has(kClockValid as u32)
        .then_some(context.samplesToNextClock)
        .and_then(|samples| u32::try_from(samples).ok());
}

/// The process context's chord: the key note, its intervals (bit 0 a minor second, no bit
/// for the key note) and the lowest note.
fn chord_of_context(chord: &vst3::Steinberg::Vst::Chord) -> Chord {
    let intervals = (chord.chordMask as u16) & 0x07FF;
    let root = chord.keyNote % 12;
    let bass = chord.rootNote % 12;
    Chord {
        notes: PitchSet {
            root,
            mask: 1 | intervals << 1,
        },
        bass: (bass != root).then_some(bass),
    }
}

/// A chord track's chord event: MIDI notes for the root and bass, the mask from the root.
pub(crate) fn chord_of_event(event: &vst3::Steinberg::Vst::ChordEvent) -> Chord {
    let root = event.root.rem_euclid(12) as u8;
    let bass = event.bassNote.rem_euclid(12) as u8;
    Chord {
        notes: PitchSet {
            root,
            mask: (event.mask as u16) & 0x0FFF,
        },
        bass: (bass != root).then_some(bass),
    }
}

/// A scale event: the root and the scale's notes from it.
pub(crate) fn scale_of_event(event: &vst3::Steinberg::Vst::ScaleEvent) -> PitchSet {
    PitchSet {
        root: event.root.rem_euclid(12) as u8,
        mask: (event.mask as u16) & 0x0FFF,
    }
}

/// A MIDI 2.0 channel voice packet (or a MIDI 1.0 one inside UMP) as MIDI 1.0, values
/// scaled down; `None` for anything else.
pub(crate) fn midi2_to_midi1(words: [u32; 4]) -> Option<[u8; 3]> {
    let w0 = words[0];
    let w1 = words[1];
    match w0 >> 28 {
        0x2 => Some([
            (w0 >> 16) as u8,
            ((w0 >> 8) & 0x7f) as u8,
            (w0 & 0x7f) as u8,
        ]),
        0x4 => {
            let status = ((w0 >> 16) & 0xf0) as u8;
            let channel = ((w0 >> 16) & 0x0f) as u8;
            let index = ((w0 >> 8) & 0x7f) as u8;
            Some(match status {
                0x80 | 0x90 => {
                    let mut velocity = ((w1 >> 16) >> 9) as u8;
                    // A quiet MIDI 2.0 note on must not become a MIDI 1.0 note off.
                    if status == 0x90 && velocity == 0 {
                        velocity = 1;
                    }
                    [status | channel, index, velocity]
                }
                0xa0 | 0xb0 => [status | channel, index, (w1 >> 25) as u8],
                0xc0 => [status | channel, ((w1 >> 24) & 0x7f) as u8, 0],
                0xd0 => [status | channel, (w1 >> 25) as u8, 0],
                0xe0 => {
                    let value = w1 >> 18;
                    [
                        status | channel,
                        (value & 0x7f) as u8,
                        ((value >> 7) & 0x7f) as u8,
                    ]
                }
                _ => return None,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_plugin_api::layout::speaker;
    use vst3::Steinberg::Vst::SpeakerArr::{
        k50, k51, k70Cine, k71Cine, k91_6_W, kAmbi1stOrderACN, kAmbi2cdOrderACN, kAmbi3rdOrderACN,
        kAmbi4thOrderACN, kAmbi5thOrderACN, kAmbi6thOrderACN, kAmbi7thOrderACN,
    };
    use vst3::Steinberg::Vst::{
        kSpeakerC, kSpeakerCs, kSpeakerL, kSpeakerLc, kSpeakerLfe, kSpeakerLs, kSpeakerLw,
        kSpeakerR, kSpeakerRc, kSpeakerRs, kSpeakerRw, kSpeakerSl, kSpeakerSr, kSpeakerTc,
        kSpeakerTfc, kSpeakerTfl, kSpeakerTfr, kSpeakerTrc, kSpeakerTrl, kSpeakerTrr, kSpeakerTsl,
        kSpeakerTsr,
    };

    /// The shared table (nova_speakers) holds the SDK's own values.
    #[test]
    fn the_speaker_tables_are_the_sdks() {
        let speakers = [
            (speaker::FRONT_LEFT, kSpeakerL),
            (speaker::FRONT_RIGHT, kSpeakerR),
            (speaker::FRONT_CENTER, kSpeakerC),
            (speaker::LOW_FREQUENCY, kSpeakerLfe),
            (speaker::BACK_LEFT, kSpeakerLs),
            (speaker::BACK_RIGHT, kSpeakerRs),
            (speaker::FRONT_LEFT_OF_CENTER, kSpeakerLc),
            (speaker::FRONT_RIGHT_OF_CENTER, kSpeakerRc),
            (speaker::BACK_CENTER, kSpeakerCs),
            (speaker::SIDE_LEFT, kSpeakerSl),
            (speaker::SIDE_RIGHT, kSpeakerSr),
            (speaker::TOP_CENTER, kSpeakerTc),
            (speaker::TOP_FRONT_LEFT, kSpeakerTfl),
            (speaker::TOP_FRONT_CENTER, kSpeakerTfc),
            (speaker::TOP_FRONT_RIGHT, kSpeakerTfr),
            (speaker::TOP_BACK_LEFT, kSpeakerTrl),
            (speaker::TOP_BACK_CENTER, kSpeakerTrc),
            (speaker::TOP_BACK_RIGHT, kSpeakerTrr),
            (speaker::TOP_SIDE_LEFT, kSpeakerTsl),
            (speaker::TOP_SIDE_RIGHT, kSpeakerTsr),
            (speaker::WIDE_LEFT, kSpeakerLw),
            (speaker::WIDE_RIGHT, kSpeakerRw),
        ];
        for (position, vst3) in speakers {
            assert_eq!(arrangement_from_map(&[position]), Some(vst3), "{position}");
        }
        let ambisonic = [
            kAmbi1stOrderACN,
            kAmbi2cdOrderACN,
            kAmbi3rdOrderACN,
            kAmbi4thOrderACN,
            kAmbi5thOrderACN,
            kAmbi6thOrderACN,
            kAmbi7thOrderACN,
        ];
        for (order, arrangement) in (1..).zip(ambisonic) {
            assert_eq!(
                ambisonic_arrangement((order + 1) * (order + 1)),
                Some(arrangement)
            );
        }
        let usual = [
            (1, kMono),
            (2, kStereo),
            (5, k50),
            (6, k51),
            (7, k70Cine),
            (8, k71Cine),
        ];
        for (channels, arrangement) in usual {
            assert_eq!(arrangement_for_channels(channels), arrangement);
        }
        assert_eq!(nova_speakers::vst3::MONO, kMono);
        assert_eq!(nova_speakers::vst3::STEREO, kStereo);
        assert!(is_ambisonic(kAmbi1stOrderACN) && !is_ambisonic(kStereo));
        assert_eq!(channel_map(k51).map(|map| map.len()), Some(6));
        // Dolby 9.1.6: the wide pair is its last two channels.
        let nine_one_six = channel_map(k91_6_W).expect("every speaker has a position");
        assert_eq!(nine_one_six.len(), 16);
        assert_eq!(
            nine_one_six[14..],
            [speaker::WIDE_LEFT, speaker::WIDE_RIGHT]
        );
        assert_eq!(arrangement_from_map(&nine_one_six), Some(k91_6_W));
    }

    #[test]
    fn port_requests_describe_what_vst3_says() {
        let (described, plain) = port_requests(k51, false, 0);
        assert_eq!(described.port_type, AudioPortType::Surround);
        assert_eq!(described.speakers.bits(), 0b11_1111);
        assert_eq!(plain.port_type, AudioPortType::Unspecified);
        assert_eq!(plain.channel_count, 6);
        let (described, _) = port_requests(kAmbi1stOrderACN, true, 1);
        assert_eq!(described.ambisonic, Some(AmbisonicConfig::ACN_SN3D));
        assert_eq!(
            port_requests(kStereo, true, 0).0.port_type,
            AudioPortType::Stereo
        );
    }

    #[test]
    fn note_expression_values_scale_as_the_wrapper_builds_did() {
        // Volume: 0.25 is 0 dB (unity gain).
        assert_eq!(expression_value_in(NoteExpression::Volume, 0.25), 1.0);
        assert_eq!(
            expression_out(NoteExpression::Volume, 1.0).map(|(_, value)| value),
            Some(0.25)
        );
        // Tuning: +12 semitones.
        let tuning = 0.5 + 12.0 / 240.0;
        assert!((expression_value_in(NoteExpression::Tuning, tuning) - 12.0).abs() < 1e-9);
        assert!((expression_out(NoteExpression::Tuning, 12.0).unwrap().1 - tuning).abs() < 1e-12);
        assert_eq!(expression_out(NoteExpression::Pressure, 0.5), None);
    }

    #[test]
    fn midi2_scales_down_to_midi1() {
        // MIDI 2.0 note on, channel 3, key 60, velocity 0x8000 -> 64.
        assert_eq!(
            midi2_to_midi1([0x4093_3c00, 0x8000_0000, 0, 0]),
            Some([0x93, 60, 64])
        );
        // Pitch bend centre.
        assert_eq!(
            midi2_to_midi1([0x40e0_0000, 0x8000_0000, 0, 0]),
            Some([0xe0, 0, 64])
        );
        // A MIDI 1.0 packet passes through.
        assert_eq!(midi2_to_midi1([0x20b0_0740, 0, 0, 0]), Some([0xb0, 7, 64]));
        assert_eq!(midi2_to_midi1([0x1000_0000, 0, 0, 0]), None);
    }

    #[test]
    fn transport_positions_are_the_wrapper_builds_fixed_point() {
        use vst3::Steinberg::Vst::ProcessContext_::StatesAndFlags_::*;
        // SAFETY: ProcessContext is plain data.
        let mut context: ProcessContext = unsafe { std::mem::zeroed() };
        context.state = (kTempoValid | kProjectTimeMusicValid | kTimeSigValid) as u32;
        context.sampleRate = 48000.0;
        context.projectTimeSamples = 48000;
        context.projectTimeMusic = 1.0 / 3.0;
        context.tempo = 97.5;
        context.timeSigNumerator = 7;
        context.timeSigDenominator = 8;
        let mut transport = TransportEvent::default();
        update_transport(&mut transport, Some(&context));
        assert_eq!(transport.song_position_seconds, 1.0);
        assert_eq!(
            transport.song_position_beats,
            ((1.0 / 3.0) * FIXED_POINT).round() / FIXED_POINT
        );
        assert_eq!(
            (transport.tempo, transport.tsig_num, transport.tsig_denom),
            (97.5, 7, 8)
        );
        assert!(transport.flags.has_beats_timeline() && !transport.flags.is_playing());
        update_transport(&mut transport, None);
        assert!(transport.flags.is_empty());
        assert_eq!(transport.tempo, 97.5);
    }
}
