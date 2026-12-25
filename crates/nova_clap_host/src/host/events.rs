//! Event-list plumbing: test events to raw CLAP events, input and output lists.

use super::*;

#[repr(C)]
pub(super) enum RawEvent {
    Note(clap_event_note),
    Param(clap_event_param_value),
    Midi(clap_event_midi),
    SysEx(clap_event_midi_sysex),
    Midi2(clap_sys::events::clap_event_midi2),
    Mod(clap_sys::events::clap_event_param_mod),
    Expression(clap_sys::events::clap_event_note_expression),
}

impl RawEvent {
    fn header(&self) -> *const clap_event_header {
        match self {
            Self::Note(event) => &event.header,
            Self::Param(event) => &event.header,
            Self::Midi(event) => &event.header,
            Self::SysEx(event) => &event.header,
            Self::Midi2(event) => &event.header,
            Self::Mod(event) => &event.header,
            Self::Expression(event) => &event.header,
        }
    }
}

pub(super) fn header(size: usize, time: u32, type_: u16) -> clap_event_header {
    clap_event_header {
        size: size as u32,
        time,
        space_id: CLAP_CORE_EVENT_SPACE_ID,
        type_,
        flags: 0,
    }
}

pub(super) fn raw_event(event: &TestEvent) -> RawEvent {
    match *event {
        TestEvent::Param {
            time,
            param_id,
            value,
        } => RawEvent::Param(clap_event_param_value {
            header: header(
                size_of::<clap_event_param_value>(),
                time,
                CLAP_EVENT_PARAM_VALUE,
            ),
            param_id,
            cookie: ptr::null_mut(),
            note_id: -1,
            port_index: -1,
            channel: -1,
            key: -1,
            value,
        }),
        TestEvent::NoteOn {
            time,
            key,
            velocity,
            note_id,
        } => RawEvent::Note(clap_event_note {
            header: header(size_of::<clap_event_note>(), time, CLAP_EVENT_NOTE_ON),
            note_id,
            port_index: 0,
            channel: 0,
            key,
            velocity,
        }),
        TestEvent::NoteOff { time, key, note_id } => RawEvent::Note(clap_event_note {
            header: header(size_of::<clap_event_note>(), time, CLAP_EVENT_NOTE_OFF),
            note_id,
            port_index: 0,
            channel: 0,
            key,
            velocity: 0.0,
        }),
        TestEvent::Midi { time, data } => RawEvent::Midi(clap_event_midi {
            header: header(size_of::<clap_event_midi>(), time, CLAP_EVENT_MIDI),
            port_index: 0,
            data,
        }),
        TestEvent::Midi2 { time, data } => RawEvent::Midi2(clap_sys::events::clap_event_midi2 {
            header: header(
                size_of::<clap_sys::events::clap_event_midi2>(),
                time,
                clap_sys::events::CLAP_EVENT_MIDI2,
            ),
            port_index: 0,
            data,
        }),
        TestEvent::ParamMod {
            time,
            param_id,
            amount,
            note_id,
            key,
        } => {
            let mono = key < 0 && note_id < 0;
            RawEvent::Mod(clap_sys::events::clap_event_param_mod {
                header: header(
                    size_of::<clap_sys::events::clap_event_param_mod>(),
                    time,
                    clap_sys::events::CLAP_EVENT_PARAM_MOD,
                ),
                param_id,
                cookie: ptr::null_mut(),
                note_id,
                port_index: if mono { -1 } else { 0 },
                channel: if mono { -1 } else { 0 },
                key,
                amount,
            })
        }
        TestEvent::NoteExpression {
            time,
            expression,
            note_id,
            key,
            value,
        } => RawEvent::Expression(clap_sys::events::clap_event_note_expression {
            header: header(
                size_of::<clap_sys::events::clap_event_note_expression>(),
                time,
                clap_sys::events::CLAP_EVENT_NOTE_EXPRESSION,
            ),
            expression_id: expression,
            note_id,
            port_index: 0,
            channel: if key < 0 { -1 } else { 0 },
            key,
            value,
        }),
        TestEvent::SysEx { time, data } => RawEvent::SysEx(clap_event_midi_sysex {
            header: header(
                size_of::<clap_event_midi_sysex>(),
                time,
                CLAP_EVENT_MIDI_SYSEX,
            ),
            port_index: 0,
            buffer: data.as_ptr(),
            size: data.len() as u32,
        }),
    }
}

pub(super) unsafe extern "C" fn events_size(list: *const clap_input_events) -> u32 {
    // SAFETY: `ctx` is the event list `process` built, alive for the whole process call.
    let events = unsafe { &*((*list).ctx as *const Vec<RawEvent>) };
    events.len() as u32
}

pub(super) unsafe extern "C" fn events_get(
    list: *const clap_input_events,
    index: u32,
) -> *const clap_event_header {
    // SAFETY: `ctx` is the event list `process` built, alive for the whole process call.
    let events = unsafe { &*((*list).ctx as *const Vec<RawEvent>) };
    events
        .get(index as usize)
        .map_or(ptr::null(), RawEvent::header)
}

/// The event `header` starts, as the CLAP struct its type names.
///
/// # Safety
///
/// `header` must be the header of a valid `T`, which the plugin keeps alive for the call
/// it passed the event in (`'a` must not outlast it).
unsafe fn body<'a, T>(header: *const clap_event_header) -> &'a T {
    // SAFETY: the caller's contract.
    unsafe { &*header.cast::<T>() }
}

pub(super) unsafe extern "C" fn events_push(
    list: *const clap_output_events,
    event: *const clap_event_header,
) -> bool {
    // SAFETY: `ctx` is the `TestOutput` `process` is filling; the plugin pushes from that one
    // call.
    let output = unsafe { &mut *((*list).ctx as *mut TestOutput) };
    // SAFETY: the plugin passes a valid event header for the length of the call.
    let header = unsafe { &*event };
    if header.space_id != CLAP_CORE_EVENT_SPACE_ID {
        return true;
    }
    if [
        output.note_ends.len(),
        output.params.len(),
        output.notes_on.len(),
        output.notes_off.len(),
        output.midi.len(),
        output.midi2.len(),
    ]
    .contains(&OUTPUT_CAPACITY)
    {
        return false;
    }
    if header.type_ == CLAP_EVENT_MIDI_SYSEX {
        // SAFETY: `event` is a `clap_event_midi_sysex`, by its type.
        let sysex = unsafe { body::<clap_event_midi_sysex>(event) };
        if output.sysex.len() == SYSEX_CAPACITY || sysex.size as usize > SYSEX_MAX_BYTES {
            return false;
        }
    }
    if output.order.len() < output.order.capacity() {
        output.order.push(header.type_);
    }
    match header.type_ {
        CLAP_EVENT_NOTE_END => {
            // SAFETY: `event` is a `clap_event_note`, by its type.
            let note = unsafe { body::<clap_event_note>(event) };
            output.note_ends.push((header.time, note.key, note.note_id));
        }
        CLAP_EVENT_PARAM_VALUE => {
            // SAFETY: `event` is a `clap_event_param_value`, by its type.
            let param = unsafe { body::<clap_event_param_value>(event) };
            output.params.push((param.param_id, param.value));
        }
        clap_sys::events::CLAP_EVENT_PARAM_GESTURE_BEGIN
        | clap_sys::events::CLAP_EVENT_PARAM_GESTURE_END => {
            // SAFETY: `event` is a `clap_event_param_gesture`, by its type.
            let gesture = unsafe { body::<clap_sys::events::clap_event_param_gesture>(event) };
            if output.gestures.len() < output.gestures.capacity() {
                output.gestures.push((
                    gesture.param_id,
                    header.type_ == clap_sys::events::CLAP_EVENT_PARAM_GESTURE_BEGIN,
                ));
            }
        }
        CLAP_EVENT_NOTE_ON => {
            // SAFETY: `event` is a `clap_event_note`, by its type.
            let note = unsafe { body::<clap_event_note>(event) };
            output
                .notes_on
                .push((header.time, note.key, note.note_id, note.velocity));
        }
        CLAP_EVENT_NOTE_OFF => {
            // SAFETY: `event` is a `clap_event_note`, by its type.
            let note = unsafe { body::<clap_event_note>(event) };
            output.notes_off.push((header.time, note.key, note.note_id));
        }
        CLAP_EVENT_MIDI => {
            // SAFETY: `event` is a `clap_event_midi`, by its type.
            let midi = unsafe { body::<clap_event_midi>(event) };
            output.midi.push((header.time, midi.data));
        }
        clap_sys::events::CLAP_EVENT_MIDI2 => {
            // SAFETY: `event` is a `clap_event_midi2`, by its type.
            let midi2 = unsafe { body::<clap_sys::events::clap_event_midi2>(event) };
            output.midi2.push((header.time, midi2.data));
        }
        CLAP_EVENT_MIDI_SYSEX => {
            // The plugin's buffer is valid only during this call: copy it into the
            // preallocated scratch, which has room (checked above).
            // SAFETY: `event` is a `clap_event_midi_sysex`, by its type.
            let sysex = unsafe { body::<clap_event_midi_sysex>(event) };
            // SAFETY: a SysEx event's `buffer` holds `size` bytes for the length of the call.
            let data = unsafe { std::slice::from_raw_parts(sysex.buffer, sysex.size as usize) };
            let mut bytes = std::mem::take(&mut output.sysex_scratch[output.sysex.len()]);
            bytes.clear();
            bytes.extend_from_slice(data);
            output.sysex.push((header.time, bytes));
        }
        _ => {}
    }
    true
}
