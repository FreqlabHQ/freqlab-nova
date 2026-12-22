use super::{
    EventBuffer, HostNote, InputEvent, InputEventList, InputEvents, MidiEvent, OutputEvent,
    OutputEvents, TransportEvent, TransportFlags,
};
use crate::ParamValueEvent;

fn param(time: u32, param_id: u32, value: f64) -> InputEvent<'static> {
    InputEvent::ParamValue(ParamValueEvent {
        time,
        param_id,
        value,
        note_id: -1,
        port_index: -1,
        channel: -1,
        key: -1,
    })
}

/// A list read in place whose odd entries can't be decoded.
struct HalfReadable(Vec<InputEvent<'static>>);

impl InputEventList for HalfReadable {
    fn len(&self) -> u32 {
        self.0.len() as u32
    }

    fn get(&self, index: u32) -> Option<InputEvent<'_>> {
        index
            .is_multiple_of(2)
            .then(|| self.0[index as usize].clone())
    }
}

fn param_ids(events: InputEvents<'_>) -> Vec<u32> {
    events
        .parameter_values()
        .map(|event| event.param_id)
        .collect()
}

#[test]
fn a_slice_and_a_list_read_the_same() {
    let events = [param(0, 1, 0.5), param(3, 2, 0.25), param(7, 3, 1.0)];
    let list = HalfReadable(events.to_vec());
    let slice = InputEvents::from_slice(&events);
    let in_place = InputEvents::from_list(&list);
    assert_eq!((slice.len(), in_place.len()), (3, 3));
    assert_eq!(param_ids(slice), [1, 2, 3]);
    // Entries the backend can't decode are skipped, not ended on.
    assert_eq!(param_ids(in_place), [1, 3]);
    assert!(slice.get(3).is_none() && in_place.get(3).is_none());
    assert!(in_place.get(1).is_none());
    assert!(InputEvents::empty().is_empty());
}

#[test]
fn midi_note_messages_become_notes() {
    let note = |data| InputEvent::from_midi1(4, 1, data);
    assert!(matches!(
        note([0x93, 60, 127]),
        InputEvent::NoteOn(HostNote { time: 4, port_index: 1, channel: 3, key: 60, velocity, .. })
            if velocity == 1.0
    ));
    assert!(matches!(note([0x93, 60, 0]), InputEvent::NoteOff(_)));
    assert!(matches!(note([0x83, 60, 64]), InputEvent::NoteOff(_)));
    assert!(matches!(
        note([0xb0, 7, 90]),
        InputEvent::Midi(MidiEvent {
            data: [0xb0, 7, 90],
            ..
        })
    ));
}

#[test]
fn output_to_a_buffer_reports_what_did_not_fit() {
    let mut buffer = EventBuffer::with_capacity(1, 0);
    let mut output = OutputEvents::from_buffer(&mut buffer);
    let event = OutputEvent::Midi(MidiEvent {
        time: 0,
        port_index: 0,
        data: [0xb0, 1, 2],
    });
    assert!(output.try_push(event.clone()));
    assert!(!output.try_push(event));
    assert_eq!((buffer.len(), buffer.dropped()), (1, 1));
}

#[test]
fn a_transport_moves_on_with_the_block_it_splits() {
    let transport = TransportEvent {
        flags: TransportFlags::IS_PLAYING | TransportFlags::HAS_TEMPO,
        tempo: 120.0,
        song_position_beats: 4.0,
        song_position_seconds: 2.0,
        steady_time: Some(1_000),
        system_time_ns: Some(5_000),
        samples_to_next_clock: Some(100),
        ..TransportEvent::default()
    };
    // 48 kHz, 120 bpm: a clock tick every 1000 samples.
    let later = transport.advanced(4_800, 48_000.0);
    assert_eq!(later.song_position_seconds, 2.1);
    assert!((later.song_position_beats - 4.2).abs() < 1e-12);
    assert_eq!(later.steady_time, Some(5_800));
    assert_eq!(later.system_time_ns, Some(5_000 + 100_000_000));
    assert_eq!(later.samples_to_next_clock, Some(300));
    let stopped = TransportEvent {
        flags: TransportFlags::empty(),
        ..transport
    };
    assert_eq!(stopped.advanced(4_800, 48_000.0).song_position_beats, 4.0);
}

#[test]
fn a_host_clock_at_the_end_of_its_range_stays_there() {
    let transport = TransportEvent {
        steady_time: Some(i64::MAX - 10),
        system_time_ns: Some(u64::MAX - 10),
        ..TransportEvent::default()
    };
    let later = transport.advanced(4_800, 48_000.0);
    assert_eq!(later.steady_time, Some(i64::MAX));
    assert_eq!(later.system_time_ns, Some(u64::MAX));
}

#[test]
fn bars_count_from_zero_at_the_song_start() {
    assert_eq!(TransportEvent::bar_number_at(8.0, 4, 4), 2);
    assert_eq!(TransportEvent::bar_number_at(10.5, 7, 8), 3);
    assert_eq!(TransportEvent::bar_number_at(8.0, 0, 4), 0);
}
