//! The host's transport for a graph of hosted plugins.

use nova_graph::Transport;
use nova_plugin_api::TransportEvent;

/// The host's transport as a graph's; each field the host didn't fill is `None`. Real-time
/// safe.
pub fn graph_transport(event: TransportEvent) -> Transport {
    let flags = event.flags;
    let beats = flags.has_beats_timeline();
    Transport {
        playing: flags.is_playing(),
        recording: flags.is_recording(),
        looping: flags.is_loop_active(),
        tempo: flags.has_tempo().then_some(event.tempo),
        position_beats: beats.then_some(event.song_position_beats),
        position_seconds: flags
            .has_seconds_timeline()
            .then_some(event.song_position_seconds),
        time_signature: flags
            .has_time_signature()
            .then_some((event.tsig_num, event.tsig_denom)),
        bar_start_beats: beats.then_some(event.bar_start_beats),
        bar_number: beats.then_some(event.bar_number),
        loop_beats: (flags.is_loop_active() && beats)
            .then_some((event.loop_start_beats, event.loop_end_beats)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_plugin_api::TransportFlags;

    #[test]
    fn a_transport_carries_only_what_the_host_filled() {
        let event = TransportEvent {
            flags: TransportFlags::IS_PLAYING | TransportFlags::HAS_TEMPO,
            tempo: 128.0,
            song_position_beats: 9.0,
            loop_start_beats: 4.0,
            loop_end_beats: 8.0,
            ..TransportEvent::default()
        };
        assert_eq!(
            graph_transport(event),
            Transport {
                playing: true,
                tempo: Some(128.0),
                ..Transport::default()
            }
        );

        let looping = TransportEvent {
            flags: TransportFlags::HAS_BEATS_TIMELINE | TransportFlags::IS_LOOP_ACTIVE,
            bar_start_beats: 8.0,
            bar_number: 2,
            ..event
        };
        assert_eq!(
            graph_transport(looping),
            Transport {
                looping: true,
                position_beats: Some(9.0),
                bar_start_beats: Some(8.0),
                bar_number: Some(2),
                loop_beats: Some((4.0, 8.0)),
                ..Transport::default()
            }
        );
    }
}
