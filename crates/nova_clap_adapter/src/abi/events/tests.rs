use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;

use clap_sys::events::{
    CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_MIDI, CLAP_EVENT_MIDI_SYSEX, CLAP_EVENT_MIDI2,
    CLAP_EVENT_NOTE_EXPRESSION, CLAP_EVENT_NOTE_ON, CLAP_EVENT_PARAM_GESTURE_BEGIN,
    CLAP_EVENT_PARAM_GESTURE_END, CLAP_EVENT_PARAM_VALUE, CLAP_NOTE_EXPRESSION_TUNING,
    clap_event_header, clap_event_midi, clap_event_midi_sysex, clap_event_midi2, clap_event_note,
    clap_event_note_expression, clap_event_param_gesture, clap_event_param_mod,
    clap_event_param_value, clap_input_events, clap_output_events,
};

use super::{ClapEventLists, transport_event};
use nova_plugin_api::{
    HostNote, InputEvent, Midi2Event, MidiEvent, MidiSysexEvent, NoteExpression,
    NoteExpressionEvent, OutputEvent, ParamGestureEvent, ParamModEvent, ParamValueEvent,
};

/// A host's input list: pointers to whole events, as a host hands them out.
struct HostInput {
    events: Vec<*const clap_event_header>,
}

impl HostInput {
    fn new() -> Self {
        Self { events: Vec::new() }
    }

    /// Adds `event`, pointing at the whole struct (not at its header field alone).
    fn with<T>(mut self, event: &T) -> Self {
        self.events.push((&raw const *event).cast());
        self
    }

    fn with_null(mut self) -> Self {
        self.events.push(std::ptr::null());
        self
    }

    fn list(&self) -> clap_input_events {
        clap_input_events {
            ctx: (&raw const *self).cast_mut().cast::<c_void>(),
            size: Some(input_size),
            get: Some(input_get),
        }
    }
}

unsafe extern "C" fn input_size(list: *const clap_input_events) -> u32 {
    // SAFETY: `ctx` is the `HostInput` that made the list, alive for the test.
    let host = unsafe { &*(*list).ctx.cast::<HostInput>() };
    host.events.len() as u32
}

unsafe extern "C" fn input_get(
    list: *const clap_input_events,
    index: u32,
) -> *const clap_event_header {
    // SAFETY: as `input_size`.
    let host = unsafe { &*(*list).ctx.cast::<HostInput>() };
    host.events[index as usize]
}

/// Decodes `host`'s events as a block of `frames` frames (or a flush, for `None`).
fn decode(host: &HostInput, frames: Option<u32>) -> Vec<String> {
    let list = host.list();
    // SAFETY: `list` and the events it points to outlive `lists`; there is no output list.
    let mut lists = unsafe {
        match frames {
            Some(frames) => ClapEventLists::for_block(&list, std::ptr::null(), frames),
            None => ClapEventLists::for_flush(&list, std::ptr::null()),
        }
    };
    lists
        .lists()
        .input
        .iter()
        .map(|event| format!("{event:?}"))
        .collect()
}

fn header<T>(time: u32, event_type: u16) -> clap_event_header {
    clap_event_header {
        size: size_of::<T>() as u32,
        time,
        space_id: CLAP_CORE_EVENT_SPACE_ID,
        type_: event_type,
        flags: 0,
    }
}

fn param_value(time: u32, param_id: u32, value: f64) -> clap_event_param_value {
    clap_event_param_value {
        header: header::<clap_event_param_value>(time, CLAP_EVENT_PARAM_VALUE),
        param_id,
        cookie: std::ptr::null_mut(),
        note_id: -1,
        port_index: -1,
        channel: -1,
        key: -1,
        value,
    }
}

fn midi(time: u32, port_index: u16, data: [u8; 3]) -> clap_event_midi {
    clap_event_midi {
        header: header::<clap_event_midi>(time, CLAP_EVENT_MIDI),
        port_index,
        data,
    }
}

#[test]
fn param_and_note_events_are_decoded_with_their_fields() {
    let param = param_value(12, 7, 0.75);
    let note = clap_event_note {
        header: header::<clap_event_note>(18, CLAP_EVENT_NOTE_ON),
        note_id: 3,
        port_index: 1,
        channel: 2,
        key: 60,
        velocity: 0.5,
    };
    let host = HostInput::new().with(&param).with(&note);
    let list = host.list();
    // SAFETY: `list` and its events outlive `lists`; there is no output list.
    let mut lists = unsafe { ClapEventLists::for_block(&list, std::ptr::null(), 64) };
    let lists = lists.lists();

    assert_eq!(lists.input.len(), 2);
    match lists.input.get(0).unwrap() {
        InputEvent::ParamValue(event) => {
            assert_eq!((event.time, event.param_id, event.value), (12, 7, 0.75));
        }
        other => panic!("expected a parameter value, got {other:?}"),
    }
    match lists.input.get(1).unwrap() {
        InputEvent::NoteOn(event) => {
            assert_eq!((event.time, event.note_id, event.key), (18, 3, 60));
            assert_eq!((event.port_index, event.channel), (1, 2));
            assert_eq!(event.velocity, 0.5);
        }
        other => panic!("expected a note on, got {other:?}"),
    }
}

#[test]
fn midi_notes_become_note_events_and_other_midi_stays_raw() {
    let note_on = midi(10, 0, [0x91, 64, 100]);
    let note_off = midi(20, 0, [0x80, 64, 0]);
    let zero_velocity_note_on = midi(30, 0, [0x91, 67, 0]);
    let controller = midi(40, 2, [0xB1, 74, 100]);
    let host = HostInput::new()
        .with(&note_on)
        .with(&note_off)
        .with(&zero_velocity_note_on)
        .with(&controller);
    let list = host.list();
    // SAFETY: `list` and its events outlive `lists`; there is no output list.
    let mut lists = unsafe { ClapEventLists::for_block(&list, std::ptr::null(), 64) };
    let events: Vec<_> = lists.lists().input.iter().collect();

    match &events[0] {
        InputEvent::NoteOn(event) => {
            assert_eq!((event.time, event.channel, event.key), (10, 1, 64));
            assert_eq!(event.velocity, 100.0 / 127.0);
        }
        other => panic!("expected a note on, got {other:?}"),
    }
    assert!(
        matches!(&events[1], InputEvent::NoteOff(event) if event.time == 20 && event.key == 64)
    );
    assert!(
        matches!(&events[2], InputEvent::NoteOff(event) if event.key == 67),
        "a note on with velocity 0 is a note off"
    );
    match &events[3] {
        InputEvent::Midi(event) => {
            assert_eq!((event.time, event.port_index), (40, 2));
            assert_eq!(event.data, [0xB1, 74, 100]);
        }
        other => panic!("expected a raw controller message, got {other:?}"),
    }
}

#[test]
fn sysex_is_borrowed_from_the_host_and_midi2_words_pass_through() {
    let sysex_data = [0xF0, 0x7D, 0x01, 0xF7];
    let sysex = clap_event_midi_sysex {
        header: header::<clap_event_midi_sysex>(50, CLAP_EVENT_MIDI_SYSEX),
        port_index: 1,
        buffer: sysex_data.as_ptr(),
        size: sysex_data.len() as u32,
    };
    let midi2 = clap_event_midi2 {
        header: header::<clap_event_midi2>(60, CLAP_EVENT_MIDI2),
        port_index: 3,
        data: [1, 2, 3, 4],
    };
    let host = HostInput::new().with(&sysex).with(&midi2);
    let list = host.list();
    // SAFETY: `list` and its events outlive `lists`; there is no output list.
    let mut lists = unsafe { ClapEventLists::for_block(&list, std::ptr::null(), 64) };
    let lists = lists.lists();

    match lists.input.get(0).unwrap() {
        InputEvent::MidiSysex(event) => {
            assert_eq!((event.time, event.port_index), (50, 1));
            assert_eq!(event.data, sysex_data);
            // The audio thread must not allocate per SysEx event: the bytes are the host's.
            assert_eq!(event.data.as_ptr(), sysex_data.as_ptr());
        }
        other => panic!("expected SysEx, got {other:?}"),
    }
    match lists.input.get(1).unwrap() {
        InputEvent::Midi2(event) => {
            assert_eq!((event.time, event.port_index), (60, 3));
            assert_eq!(event.data, [1, 2, 3, 4]);
        }
        other => panic!("expected MIDI 2, got {other:?}"),
    }
}

#[test]
fn a_null_event_from_the_host_is_skipped() {
    let param = param_value(4, 9, 0.25);
    let host = HostInput::new().with_null().with(&param);
    let decoded = decode(&host, Some(64));
    assert_eq!(decoded.len(), 1);
    assert!(decoded[0].contains("param_id: 9"), "{decoded:?}");
}

#[test]
fn event_times_are_held_inside_the_block() {
    let inside = param_value(63, 1, 0.0);
    let at_the_end = param_value(64, 2, 0.0);
    let far_past = midi(u32::MAX, 0, [0x90, 60, 100]);
    let host = HostInput::new()
        .with(&inside)
        .with(&at_the_end)
        .with(&far_past);
    let list = host.list();
    // SAFETY: `list` and its events outlive `lists`; there is no output list.
    let mut lists = unsafe { ClapEventLists::for_block(&list, std::ptr::null(), 64) };
    let times: Vec<u32> = lists
        .lists()
        .input
        .iter()
        .map(|event| event.time())
        .collect();
    assert_eq!(times, [63, 63, 63]);

    // A zero-frame block has no frame to point at: everything lands on 0.
    // SAFETY: as above.
    let mut empty = unsafe { ClapEventLists::for_block(&list, std::ptr::null(), 0) };
    assert!(empty.lists().input.iter().all(|event| event.time() == 0));
}

#[test]
fn a_flush_has_no_block_so_times_pass_through() {
    let late = param_value(5000, 1, 0.0);
    let host = HostInput::new().with(&late);
    let list = host.list();
    // SAFETY: `list` and its event outlive `lists`; there is no output list.
    let mut lists = unsafe { ClapEventLists::for_flush(&list, std::ptr::null()) };
    assert_eq!(lists.lists().input.get(0).unwrap().time(), 5000);
}

#[test]
fn an_event_shorter_than_its_type_is_unknown_not_read_past_its_end() {
    // A header that claims a parameter value but only its own 16 bytes: the payload a
    // full event would have is not there to read.
    let mut short = header::<clap_event_header>(3, CLAP_EVENT_PARAM_VALUE);
    short.size = size_of::<clap_event_header>() as u32;
    let host = HostInput::new().with(&short);
    let list = host.list();
    // SAFETY: `list` and its event outlive `lists`; there is no output list.
    let mut lists = unsafe { ClapEventLists::for_block(&list, std::ptr::null(), 64) };
    match lists.lists().input.get(0).unwrap() {
        InputEvent::Unknown(event) => {
            assert_eq!(event.time, 3);
            assert_eq!(event.event_type, CLAP_EVENT_PARAM_VALUE);
        }
        other => panic!("expected an unknown event, got {other:?}"),
    }
}

#[test]
fn an_event_from_another_space_is_unknown_whatever_its_type() {
    let mut foreign = param_value(9, 7, 1.0);
    foreign.header.space_id = 42;
    let host = HostInput::new().with(&foreign);
    let list = host.list();
    // SAFETY: `list` and its event outlive `lists`; there is no output list.
    let mut lists = unsafe { ClapEventLists::for_block(&list, std::ptr::null(), 64) };
    match lists.lists().input.get(0).unwrap() {
        InputEvent::Unknown(event) => {
            assert_eq!((event.time, event.space_id), (9, 42));
        }
        other => panic!("expected an unknown event, got {other:?}"),
    }
}

/// A host's output list that copies each pushed event, as CLAP hosts must, and refuses
/// once `capacity` events are held.
struct HostOutput {
    events: RefCell<Vec<Vec<u8>>>,
    capacity: usize,
}

unsafe extern "C" fn output_try_push(
    list: *const clap_output_events,
    event: *const clap_event_header,
) -> bool {
    // SAFETY: `ctx` is the `HostOutput` that made the list, alive for the test.
    let host = unsafe { &*(*list).ctx.cast::<HostOutput>() };
    let mut events = host.events.borrow_mut();
    if events.len() >= host.capacity {
        return false;
    }
    // SAFETY: the adapter pushes a whole event of `size` bytes, valid for the call.
    let bytes = unsafe { std::slice::from_raw_parts(event.cast::<u8>(), (*event).size as usize) };
    events.push(bytes.to_vec());
    true
}

impl HostOutput {
    fn new(capacity: usize) -> Self {
        Self {
            events: RefCell::new(Vec::new()),
            capacity,
        }
    }

    fn list(&self) -> clap_output_events {
        clap_output_events {
            ctx: (&raw const *self).cast_mut().cast::<c_void>(),
            try_push: Some(output_try_push),
        }
    }

    /// The `index`th pushed event as `T`, checked against the size the adapter stated.
    fn event<T: Copy>(&self, index: usize) -> T {
        let events = self.events.borrow();
        let bytes = &events[index];
        assert_eq!(
            bytes.len(),
            size_of::<T>(),
            "the header states the event's size"
        );
        // SAFETY: `bytes` holds exactly a `T` the adapter wrote, read unaligned from the
        // byte buffer.
        unsafe { bytes.as_ptr().cast::<T>().read_unaligned() }
    }
}

#[test]
fn output_events_reach_the_host_as_whole_clap_events() {
    let host = HostOutput::new(usize::MAX);
    let list = host.list();
    let sysex = [0xF0, 0x7D, 0x02, 0xF7];
    // SAFETY: `list` outlives `lists` and nothing else writes it; there is no input list.
    let mut lists = unsafe { ClapEventLists::for_block(std::ptr::null(), &list, 64) };
    let mut output = lists.lists().output;
    let note = HostNote {
        time: 5,
        note_id: 11,
        port_index: 0,
        channel: 3,
        key: 62,
        velocity: 0.25,
    };
    let pushed = [
        OutputEvent::NoteOn(note),
        OutputEvent::NoteExpression(NoteExpressionEvent {
            time: 6,
            expression: NoteExpression::Tuning,
            note_id: 11,
            port_index: 0,
            channel: 3,
            key: 62,
            value: 0.5,
        }),
        OutputEvent::Midi(MidiEvent {
            time: 7,
            port_index: 1,
            data: [0xB0, 1, 64],
        }),
        OutputEvent::MidiSysex(MidiSysexEvent {
            time: 8,
            port_index: 1,
            data: &sysex,
        }),
        OutputEvent::Midi2(Midi2Event {
            time: 9,
            port_index: 2,
            data: [4, 3, 2, 1],
        }),
        OutputEvent::ParamValue(ParamValueEvent {
            time: 10,
            param_id: 77,
            value: 0.125,
            note_id: -1,
            port_index: -1,
            channel: -1,
            key: -1,
        }),
        OutputEvent::ParamMod(ParamModEvent {
            time: 11,
            param_id: 78,
            amount: -0.5,
            note_id: -1,
            port_index: -1,
            channel: -1,
            key: -1,
        }),
        OutputEvent::ParamGestureBegin(ParamGestureEvent {
            time: 12,
            param_id: 77,
        }),
        OutputEvent::ParamGestureEnd(ParamGestureEvent {
            time: 13,
            param_id: 77,
        }),
    ];
    for event in pushed {
        assert!(output.try_push(event));
    }

    let note: clap_event_note = host.event(0);
    assert_eq!(
        (note.header.type_, note.header.time),
        (CLAP_EVENT_NOTE_ON, 5)
    );
    assert_eq!(note.header.space_id, CLAP_CORE_EVENT_SPACE_ID);
    assert_eq!((note.note_id, note.channel, note.key), (11, 3, 62));
    assert_eq!(note.velocity, 0.25);

    let expression: clap_event_note_expression = host.event(1);
    assert_eq!(expression.header.type_, CLAP_EVENT_NOTE_EXPRESSION);
    assert_eq!(expression.expression_id, CLAP_NOTE_EXPRESSION_TUNING);
    assert_eq!((expression.note_id, expression.value), (11, 0.5));

    let midi: clap_event_midi = host.event(2);
    assert_eq!(
        (midi.header.time, midi.port_index, midi.data),
        (7, 1, [0xB0, 1, 64])
    );

    let pushed_sysex: clap_event_midi_sysex = host.event(3);
    assert_eq!(pushed_sysex.header.type_, CLAP_EVENT_MIDI_SYSEX);
    assert_eq!(pushed_sysex.size, 4);
    // The host copies the bytes during the push; the pointer is the plugin's buffer.
    assert_eq!(pushed_sysex.buffer, sysex.as_ptr());

    let midi2: clap_event_midi2 = host.event(4);
    assert_eq!((midi2.port_index, midi2.data), (2, [4, 3, 2, 1]));

    let value: clap_event_param_value = host.event(5);
    assert_eq!(
        (value.header.time, value.param_id, value.value),
        (10, 77, 0.125)
    );
    assert!(value.cookie.is_null());

    let modulation: clap_event_param_mod = host.event(6);
    assert_eq!((modulation.param_id, modulation.amount), (78, -0.5));

    let begin: clap_event_param_gesture = host.event(7);
    let end: clap_event_param_gesture = host.event(8);
    assert_eq!(
        (begin.header.type_, begin.param_id),
        (CLAP_EVENT_PARAM_GESTURE_BEGIN, 77)
    );
    assert_eq!(
        (end.header.type_, end.header.time),
        (CLAP_EVENT_PARAM_GESTURE_END, 13)
    );
}

#[test]
fn a_full_or_missing_output_list_reports_the_event_as_not_pushed() {
    let gesture = || {
        OutputEvent::ParamGestureEnd(ParamGestureEvent {
            time: 0,
            param_id: 1,
        })
    };
    let host = HostOutput::new(1);
    let list = host.list();
    // SAFETY: `list` outlives `lists` and nothing else writes it; there is no input list.
    let mut lists = unsafe { ClapEventLists::for_block(std::ptr::null(), &list, 64) };
    let mut output = lists.lists().output;
    assert!(output.try_push(gesture()));
    assert!(!output.try_push(gesture()), "the host's list was full");
    assert_eq!(host.events.borrow().len(), 1);

    // SAFETY: both lists are null, which the constructor allows.
    let mut none = unsafe { ClapEventLists::for_block(std::ptr::null(), std::ptr::null(), 64) };
    assert!(!none.lists().output.try_push(gesture()));
    assert_eq!(none.lists().input.len(), 0);
}

#[test]
fn transport_events_convert_fixed_point_times() {
    use clap_sys::events::{
        CLAP_EVENT_TRANSPORT, CLAP_TRANSPORT_HAS_BEATS_TIMELINE, CLAP_TRANSPORT_HAS_TIME_SIGNATURE,
        CLAP_TRANSPORT_IS_LOOP_ACTIVE, clap_event_transport,
    };
    use clap_sys::fixedpoint::CLAP_BEATTIME_FACTOR;
    let beats = |value: f64| (value * CLAP_BEATTIME_FACTOR as f64) as i64;
    let raw = clap_event_transport {
        header: header::<clap_event_transport>(7, CLAP_EVENT_TRANSPORT),
        flags: CLAP_TRANSPORT_HAS_BEATS_TIMELINE
            | CLAP_TRANSPORT_HAS_TIME_SIGNATURE
            | CLAP_TRANSPORT_IS_LOOP_ACTIVE,
        song_pos_beats: beats(13.5),
        song_pos_seconds: 0,
        tempo: 0.0,
        tempo_inc: 0.0,
        loop_start_beats: beats(8.0),
        loop_end_beats: beats(16.0),
        loop_start_seconds: 0,
        loop_end_seconds: 0,
        bar_start: beats(12.0),
        bar_number: 3,
        tsig_num: 7,
        tsig_denom: 8,
    };
    let event = transport_event(&raw);
    assert_eq!(event.time, 7);
    assert_eq!(event.song_position_beats, 13.5);
    assert_eq!((event.loop_start_beats, event.loop_end_beats), (8.0, 16.0));
    assert_eq!((event.bar_start_beats, event.bar_number), (12.0, 3));
    assert_eq!((event.tsig_num, event.tsig_denom), (7, 8));
    assert!(event.flags.is_loop_active() && event.flags.has_time_signature());
}

#[test]
fn a_wrapper_loop_given_only_in_beats_is_filled_in_seconds() {
    use clap_sys::events::{
        CLAP_EVENT_TRANSPORT, CLAP_TRANSPORT_HAS_BEATS_TIMELINE,
        CLAP_TRANSPORT_HAS_SECONDS_TIMELINE, CLAP_TRANSPORT_HAS_TEMPO,
        CLAP_TRANSPORT_IS_LOOP_ACTIVE, CLAP_TRANSPORT_IS_PLAYING, clap_event_transport,
    };
    use clap_sys::fixedpoint::{CLAP_BEATTIME_FACTOR, CLAP_SECTIME_FACTOR};
    // The wrapper's VST3 process context with a cycle: the seconds timeline flag is always
    // set, but only the beats loop is filled.
    let raw = clap_event_transport {
        header: header::<clap_event_transport>(0, CLAP_EVENT_TRANSPORT),
        flags: CLAP_TRANSPORT_HAS_TEMPO
            | CLAP_TRANSPORT_HAS_BEATS_TIMELINE
            | CLAP_TRANSPORT_HAS_SECONDS_TIMELINE
            | CLAP_TRANSPORT_IS_PLAYING
            | CLAP_TRANSPORT_IS_LOOP_ACTIVE,
        song_pos_beats: 9 * CLAP_BEATTIME_FACTOR,
        song_pos_seconds: 9 * CLAP_SECTIME_FACTOR / 2,
        tempo: 120.0,
        tempo_inc: 0.0,
        loop_start_beats: 8 * CLAP_BEATTIME_FACTOR,
        loop_end_beats: 16 * CLAP_BEATTIME_FACTOR,
        loop_start_seconds: 0,
        loop_end_seconds: 0,
        bar_start: 8 * CLAP_BEATTIME_FACTOR,
        bar_number: 2,
        tsig_num: 4,
        tsig_denom: 4,
    };
    let event = transport_event(&raw);
    assert_eq!((event.loop_start_beats, event.loop_end_beats), (8.0, 16.0));
    assert_eq!(
        (event.loop_start_seconds, event.loop_end_seconds),
        (4.0, 8.0)
    );
    assert_eq!(event.song_position_seconds, 4.5);
}
