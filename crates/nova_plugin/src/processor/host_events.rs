//! Host events as the DSP sees them (transport) and DSP output as the host takes it (UMP).

use nova_plugin_api::{Midi2Event, MidiEvent, OutputEvent, TransportEvent};

use crate::plugin_dsp::Transport;

pub(super) fn transport_from(event: TransportEvent) -> Transport {
    let flags = event.flags;
    let looping = flags.is_loop_active();
    Transport {
        playing: flags.is_playing(),
        tempo: flags.has_tempo().then_some(event.tempo),
        position_beats: flags
            .has_beats_timeline()
            .then_some(event.song_position_beats),
        position_seconds: flags
            .has_seconds_timeline()
            .then_some(event.song_position_seconds),
        time_signature: flags
            .has_time_signature()
            .then_some((event.tsig_num, event.tsig_denom)),
        bar_start_beats: flags.has_beats_timeline().then_some(event.bar_start_beats),
        bar_number: flags.has_beats_timeline().then_some(event.bar_number),
        loop_beats: (looping && flags.has_beats_timeline())
            .then_some((event.loop_start_beats, event.loop_end_beats)),
        loop_seconds: (looping && flags.has_seconds_timeline())
            .then_some((event.loop_start_seconds, event.loop_end_seconds)),
        recording: flags.is_recording(),
        pre_roll: flags.is_within_pre_roll(),
        tempo_increment: if flags.has_tempo() {
            event.tempo_inc
        } else {
            0.0
        },
        steady_time: event.steady_time,
        system_time_ns: event.system_time_ns,
        timecode: event.timecode,
        chord: event.chord,
        scale: event.scale,
        samples_to_next_clock: event.samples_to_next_clock,
    }
}

/// A packet from `Block::send_ump` as the host gets it: MIDI 2.0 when the host takes it,
/// else the MIDI 1.0 message it amounts to, if there is one.
pub(super) fn ump_output(
    time: u32,
    packet: [u32; 4],
    host_midi2: bool,
) -> Option<OutputEvent<'static>> {
    if host_midi2 {
        return Some(OutputEvent::Midi2(Midi2Event {
            time,
            port_index: 0,
            data: packet,
        }));
    }
    let data = crate::midi::ump::ump_to_midi1(packet[0])
        .or_else(|| crate::midi::ump::midi2_to_midi1([packet[0], packet[1]]))?;
    Some(OutputEvent::Midi(MidiEvent {
        time,
        port_index: 0,
        data,
    }))
}
