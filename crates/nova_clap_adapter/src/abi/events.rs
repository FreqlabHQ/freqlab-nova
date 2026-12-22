//! CLAP event lists read and written in place as the core's event types.

use std::mem::size_of;
use std::ptr;

use crate::convert::FlagMap;
use clap_sys::events::{
    CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_MIDI, CLAP_EVENT_MIDI_SYSEX, CLAP_EVENT_MIDI2,
    CLAP_EVENT_NOTE_CHOKE, CLAP_EVENT_NOTE_END, CLAP_EVENT_NOTE_EXPRESSION, CLAP_EVENT_NOTE_OFF,
    CLAP_EVENT_NOTE_ON, CLAP_EVENT_PARAM_GESTURE_BEGIN, CLAP_EVENT_PARAM_GESTURE_END,
    CLAP_EVENT_PARAM_MOD, CLAP_EVENT_PARAM_VALUE, CLAP_EVENT_TRANSPORT,
    CLAP_NOTE_EXPRESSION_BRIGHTNESS, CLAP_NOTE_EXPRESSION_EXPRESSION, CLAP_NOTE_EXPRESSION_PAN,
    CLAP_NOTE_EXPRESSION_PRESSURE, CLAP_NOTE_EXPRESSION_TUNING, CLAP_NOTE_EXPRESSION_VIBRATO,
    CLAP_NOTE_EXPRESSION_VOLUME, CLAP_TRANSPORT_HAS_BEATS_TIMELINE,
    CLAP_TRANSPORT_HAS_SECONDS_TIMELINE, CLAP_TRANSPORT_HAS_TEMPO,
    CLAP_TRANSPORT_HAS_TIME_SIGNATURE, CLAP_TRANSPORT_IS_LOOP_ACTIVE, CLAP_TRANSPORT_IS_PLAYING,
    CLAP_TRANSPORT_IS_RECORDING, CLAP_TRANSPORT_IS_WITHIN_PRE_ROLL, clap_event_header,
    clap_event_midi, clap_event_midi_sysex, clap_event_midi2, clap_event_note,
    clap_event_note_expression, clap_event_param_gesture, clap_event_param_mod,
    clap_event_param_value, clap_event_transport, clap_input_events, clap_note_expression,
    clap_output_events,
};
use clap_sys::fixedpoint::{CLAP_BEATTIME_FACTOR, CLAP_SECTIME_FACTOR};
use nova_plugin_api::{
    EventLists, HostNote, InputEvent, InputEventList, InputEvents, Midi2Event, MidiSysexEvent,
    NoteExpression, NoteExpressionEvent, OutputEvent, OutputEventList, OutputEvents,
    ParamGestureEvent, ParamModEvent, ParamValueEvent, TransportEvent, TransportFlags,
    UnknownEvent,
};

/// The scale of CLAP's fixed-point beat and second times (the two factors are equal).
const CLAP_FIXED_TIME_FACTOR: f64 = CLAP_BEATTIME_FACTOR as f64;
const _: () = assert!(CLAP_BEATTIME_FACTOR == CLAP_SECTIME_FACTOR);

const TRANSPORT_FLAGS: FlagMap = FlagMap(&[
    (CLAP_TRANSPORT_HAS_TEMPO, TransportFlags::HAS_TEMPO.bits()),
    (
        CLAP_TRANSPORT_HAS_BEATS_TIMELINE,
        TransportFlags::HAS_BEATS_TIMELINE.bits(),
    ),
    (
        CLAP_TRANSPORT_HAS_SECONDS_TIMELINE,
        TransportFlags::HAS_SECONDS_TIMELINE.bits(),
    ),
    (
        CLAP_TRANSPORT_HAS_TIME_SIGNATURE,
        TransportFlags::HAS_TIME_SIGNATURE.bits(),
    ),
    (CLAP_TRANSPORT_IS_PLAYING, TransportFlags::IS_PLAYING.bits()),
    (
        CLAP_TRANSPORT_IS_RECORDING,
        TransportFlags::IS_RECORDING.bits(),
    ),
    (
        CLAP_TRANSPORT_IS_LOOP_ACTIVE,
        TransportFlags::IS_LOOP_ACTIVE.bits(),
    ),
    (
        CLAP_TRANSPORT_IS_WITHIN_PRE_ROLL,
        TransportFlags::IS_WITHIN_PRE_ROLL.bits(),
    ),
]);

/// The events of one `process` or `params.flush` call, read and written in place. Lives on
/// the callback's stack; [`ClapEventLists::lists`] lends it to the plugin for the call.
pub(super) struct ClapEventLists {
    input: ClapInputEvents,
    output: ClapOutputEvents,
}

impl ClapEventLists {
    /// The lists of a `process` call of `frames` frames. Input event times are held inside
    /// the block (a host's offset at or past its end becomes the last frame), so a processor
    /// never sees an offset it cannot index its buffers with.
    ///
    /// # Safety
    ///
    /// Both pointers (each may be null) must stay valid for the callback, and `output` be
    /// exclusively writable during it.
    pub(super) unsafe fn for_block(
        input: *const clap_input_events,
        output: *const clap_output_events,
        frames: u32,
    ) -> Self {
        Self {
            input: ClapInputEvents {
                list: input,
                last_time: frames.saturating_sub(1),
            },
            output: ClapOutputEvents(output),
        }
    }

    /// The lists of a `params.flush` call. A flush has no block, so event times pass
    /// through as the host gave them.
    ///
    /// # Safety
    ///
    /// As [`Self::for_block`].
    pub(super) unsafe fn for_flush(
        input: *const clap_input_events,
        output: *const clap_output_events,
    ) -> Self {
        Self {
            input: ClapInputEvents {
                list: input,
                last_time: u32::MAX,
            },
            output: ClapOutputEvents(output),
        }
    }

    pub(super) fn lists(&mut self) -> EventLists<'_> {
        EventLists {
            input: InputEvents::from_list(&self.input),
            output: OutputEvents::from_list(&mut self.output),
        }
    }
}

/// The host's `clap_input_events`, decoded on access. The constructors of
/// [`ClapEventLists`] carry the pointer's validity for the callback.
pub(super) struct ClapInputEvents {
    list: *const clap_input_events,
    /// The latest time an event is given: the block's last frame.
    last_time: u32,
}

impl InputEventList for ClapInputEvents {
    fn len(&self) -> u32 {
        // SAFETY: null or the host's list, valid for the callback (`ClapEventLists`).
        let Some(list) = (unsafe { self.list.as_ref() }) else {
            nova_log::rtdebug!("input_events.len: null input event list");
            return 0;
        };
        let Some(size) = list.size else {
            nova_log::rtwarn!("input_events.len: event list has no size callback");
            return 0;
        };
        // SAFETY: the host's own callback on its own list.
        unsafe { size(self.list) }
    }

    fn get(&self, index: u32) -> Option<InputEvent<'_>> {
        // SAFETY: null or the host's list, valid for the callback (`ClapEventLists`).
        let list = unsafe { self.list.as_ref() }?;
        let Some(get) = list.get else {
            nova_log::rtwarn!("input_events.get: event list has no get callback index={index}");
            return None;
        };
        // SAFETY: the host's own callback on its own list.
        let header = unsafe { get(self.list, index) };
        if header.is_null() {
            nova_log::rtwarn!("input_events.get: host returned null event header index={index}");
            return None;
        }
        // SAFETY: CLAP's `get` returns an event of `header.size` bytes that the host keeps
        // valid for the callback, which `self` spans.
        Some(unsafe { input_event(header, self.last_time) })
    }
}

/// The host's `clap_output_events`, encoded on push.
pub(super) struct ClapOutputEvents(*const clap_output_events);

impl OutputEventList for ClapOutputEvents {
    fn try_push(&mut self, event: OutputEvent<'_>) -> bool {
        // SAFETY: null or the host's list, valid for the callback (`ClapEventLists`).
        let Some(list) = (unsafe { self.0.as_ref() }) else {
            nova_log::rtdebug!("output_events.try_push: null output event list");
            return false;
        };
        let Some(try_push) = list.try_push else {
            nova_log::rtwarn!("output_events.try_push: event list has no try_push callback");
            return false;
        };
        let host = HostOutput {
            list: self.0,
            try_push,
        };
        match event {
            OutputEvent::NoteOn(event) => host.push(&note(event, CLAP_EVENT_NOTE_ON)),
            OutputEvent::NoteOff(event) => host.push(&note(event, CLAP_EVENT_NOTE_OFF)),
            OutputEvent::NoteChoke(event) => host.push(&note(event, CLAP_EVENT_NOTE_CHOKE)),
            OutputEvent::NoteEnd(event) => host.push(&note(event, CLAP_EVENT_NOTE_END)),
            OutputEvent::NoteExpression(event) => host.push(&note_expression(event)),
            OutputEvent::Midi(event) => host.push(&clap_event_midi {
                header: header::<clap_event_midi>(event.time, CLAP_EVENT_MIDI),
                port_index: event.port_index,
                data: event.data,
            }),
            OutputEvent::MidiSysex(event) => host.push(&clap_event_midi_sysex {
                header: header::<clap_event_midi_sysex>(event.time, CLAP_EVENT_MIDI_SYSEX),
                port_index: event.port_index,
                buffer: event.data.as_ptr(),
                size: event.data.len() as u32,
            }),
            OutputEvent::Midi2(event) => host.push(&clap_event_midi2 {
                header: header::<clap_event_midi2>(event.time, CLAP_EVENT_MIDI2),
                port_index: event.port_index,
                data: event.data,
            }),
            OutputEvent::ParamValue(event) => host.push(&clap_event_param_value {
                header: header::<clap_event_param_value>(event.time, CLAP_EVENT_PARAM_VALUE),
                param_id: event.param_id,
                cookie: ptr::null_mut(),
                note_id: event.note_id,
                port_index: event.port_index,
                channel: event.channel,
                key: event.key,
                value: event.value,
            }),
            OutputEvent::ParamMod(event) => host.push(&clap_event_param_mod {
                header: header::<clap_event_param_mod>(event.time, CLAP_EVENT_PARAM_MOD),
                param_id: event.param_id,
                cookie: ptr::null_mut(),
                note_id: event.note_id,
                port_index: event.port_index,
                channel: event.channel,
                key: event.key,
                amount: event.amount,
            }),
            OutputEvent::ParamGestureBegin(event) => {
                host.push(&gesture(event, CLAP_EVENT_PARAM_GESTURE_BEGIN))
            }
            OutputEvent::ParamGestureEnd(event) => {
                host.push(&gesture(event, CLAP_EVENT_PARAM_GESTURE_END))
            }
        }
    }
}

/// A CLAP event struct the adapter sends: `#[repr(C)]`, starting with its
/// `clap_event_header`, whose `size` is the struct's.
///
/// # Safety
///
/// `Self` must be such a struct, so that a pointer to it is a pointer to its header.
unsafe trait ClapEvent {}

// SAFETY: clap-sys declares each as `#[repr(C)]` with `header` first.
unsafe impl ClapEvent for clap_event_note {}
// SAFETY: as above.
unsafe impl ClapEvent for clap_event_note_expression {}
// SAFETY: as above.
unsafe impl ClapEvent for clap_event_midi {}
// SAFETY: as above.
unsafe impl ClapEvent for clap_event_midi_sysex {}
// SAFETY: as above.
unsafe impl ClapEvent for clap_event_midi2 {}
// SAFETY: as above.
unsafe impl ClapEvent for clap_event_param_value {}
// SAFETY: as above.
unsafe impl ClapEvent for clap_event_param_mod {}
// SAFETY: as above.
unsafe impl ClapEvent for clap_event_param_gesture {}

/// The host's output list and its `try_push`, for the length of one push.
struct HostOutput {
    list: *const clap_output_events,
    try_push: unsafe extern "C" fn(*const clap_output_events, *const clap_event_header) -> bool,
}

impl HostOutput {
    /// Pushes a whole event. The host copies `header.size` bytes, so the pointer it gets
    /// is made from the event, not from a reference to its 16-byte header field: it may
    /// read all of `T` through it, the rule [`event`] keeps on the input side.
    fn push<T: ClapEvent>(&self, event: &T) -> bool {
        // SAFETY: the host's own callback on its own list, which only this callback
        // writes while it runs (`ClapEventLists`); a `ClapEvent` starts with its header
        // and outlives the call.
        unsafe { (self.try_push)(self.list, ptr::from_ref(event).cast()) }
    }
}

/// One CLAP event as the core's type: core events with a known size, anything else as
/// [`InputEvent::Unknown`]. Its time is held to `last_time`.
///
/// # Safety
///
/// `header` must point to an event of at least `(*header).size` bytes, valid for `'a`.
unsafe fn input_event<'a>(header: *const clap_event_header, last_time: u32) -> InputEvent<'a> {
    // Only the header's own 16 bytes are read through this reference. The payload is read
    // through `header` itself, cast to the whole event, so every reference made covers
    // exactly the bytes read through it.
    //
    // SAFETY: an event starts with its header (caller).
    let head = unsafe { &*header };
    let time = head.time.min(last_time);
    let unknown = InputEvent::Unknown(UnknownEvent {
        time,
        space_id: head.space_id,
        event_type: head.type_,
    });
    if head.space_id != CLAP_CORE_EVENT_SPACE_ID {
        return unknown;
    }
    // Every arm's guard checks that the event is at least as large as the type it is then
    // read as; the caller vouches for `head.size` bytes.
    match head.type_ {
        CLAP_EVENT_NOTE_ON if has_size::<clap_event_note>(head) => {
            // SAFETY: at least a `clap_event_note` (guard) of the caller's event.
            let raw: &clap_event_note = unsafe { event(header) };
            InputEvent::NoteOn(note_event(raw, time))
        }
        CLAP_EVENT_NOTE_OFF if has_size::<clap_event_note>(head) => {
            // SAFETY: at least a `clap_event_note` (guard) of the caller's event.
            let raw: &clap_event_note = unsafe { event(header) };
            InputEvent::NoteOff(note_event(raw, time))
        }
        CLAP_EVENT_NOTE_CHOKE if has_size::<clap_event_note>(head) => {
            // SAFETY: at least a `clap_event_note` (guard) of the caller's event.
            let raw: &clap_event_note = unsafe { event(header) };
            InputEvent::NoteChoke(note_event(raw, time))
        }
        CLAP_EVENT_NOTE_END if has_size::<clap_event_note>(head) => {
            // SAFETY: at least a `clap_event_note` (guard) of the caller's event.
            let raw: &clap_event_note = unsafe { event(header) };
            InputEvent::NoteEnd(note_event(raw, time))
        }
        CLAP_EVENT_NOTE_EXPRESSION if has_size::<clap_event_note_expression>(head) => {
            // SAFETY: at least a `clap_event_note_expression` (guard) of the caller's event.
            let raw: &clap_event_note_expression = unsafe { event(header) };
            match expression_from_clap(raw.expression_id) {
                Some(expression) => InputEvent::NoteExpression(NoteExpressionEvent {
                    time,
                    expression,
                    note_id: raw.note_id,
                    port_index: raw.port_index,
                    channel: raw.channel,
                    key: raw.key,
                    value: raw.value,
                }),
                None => unknown,
            }
        }
        CLAP_EVENT_MIDI if has_size::<clap_event_midi>(head) => {
            // CLAP hosts must not send a note as both MIDI and a note event; MIDI notes
            // become note events here, so the plugin never has to tell them apart.
            // SAFETY: at least a `clap_event_midi` (guard) of the caller's event.
            let raw: &clap_event_midi = unsafe { event(header) };
            InputEvent::from_midi1(time, raw.port_index, raw.data)
        }
        CLAP_EVENT_MIDI_SYSEX if has_size::<clap_event_midi_sysex>(head) => {
            // SAFETY: at least a `clap_event_midi_sysex` (guard) of the caller's event.
            let raw: &'a clap_event_midi_sysex = unsafe { event(header) };
            // Borrowed, not copied: a Vec would allocate on the audio thread for
            // every SysEx event each time the event list is read.
            let data = if raw.buffer.is_null() || raw.size == 0 {
                &[][..]
            } else {
                // SAFETY: CLAP makes `buffer` readable for `size` bytes for as long as
                // the event is valid, which is 'a.
                unsafe { std::slice::from_raw_parts(raw.buffer, raw.size as usize) }
            };
            InputEvent::MidiSysex(MidiSysexEvent {
                time,
                port_index: raw.port_index,
                data,
            })
        }
        CLAP_EVENT_MIDI2 if has_size::<clap_event_midi2>(head) => {
            // SAFETY: at least a `clap_event_midi2` (guard) of the caller's event.
            let raw: &clap_event_midi2 = unsafe { event(header) };
            InputEvent::Midi2(Midi2Event {
                time,
                port_index: raw.port_index,
                data: raw.data,
            })
        }
        CLAP_EVENT_PARAM_VALUE if has_size::<clap_event_param_value>(head) => {
            // SAFETY: at least a `clap_event_param_value` (guard) of the caller's event.
            let raw: &clap_event_param_value = unsafe { event(header) };
            InputEvent::ParamValue(ParamValueEvent {
                time,
                param_id: raw.param_id,
                value: raw.value,
                note_id: raw.note_id,
                port_index: raw.port_index,
                channel: raw.channel,
                key: raw.key,
            })
        }
        CLAP_EVENT_PARAM_MOD if has_size::<clap_event_param_mod>(head) => {
            // SAFETY: at least a `clap_event_param_mod` (guard) of the caller's event.
            let raw: &clap_event_param_mod = unsafe { event(header) };
            InputEvent::ParamMod(ParamModEvent {
                time,
                param_id: raw.param_id,
                amount: raw.amount,
                note_id: raw.note_id,
                port_index: raw.port_index,
                channel: raw.channel,
                key: raw.key,
            })
        }
        CLAP_EVENT_PARAM_GESTURE_BEGIN if has_size::<clap_event_param_gesture>(head) => {
            // SAFETY: at least a `clap_event_param_gesture` (guard) of the caller's event.
            let raw: &clap_event_param_gesture = unsafe { event(header) };
            InputEvent::ParamGestureBegin(ParamGestureEvent {
                time,
                param_id: raw.param_id,
            })
        }
        CLAP_EVENT_PARAM_GESTURE_END if has_size::<clap_event_param_gesture>(head) => {
            // SAFETY: at least a `clap_event_param_gesture` (guard) of the caller's event.
            let raw: &clap_event_param_gesture = unsafe { event(header) };
            InputEvent::ParamGestureEnd(ParamGestureEvent {
                time,
                param_id: raw.param_id,
            })
        }
        CLAP_EVENT_TRANSPORT if has_size::<clap_event_transport>(head) => {
            // SAFETY: at least a `clap_event_transport` (guard) of the caller's event.
            let raw: &clap_event_transport = unsafe { event(header) };
            InputEvent::Transport(TransportEvent {
                time,
                ..transport_event(raw)
            })
        }
        _ => unknown,
    }
}

pub(super) fn transport_event(raw: &clap_event_transport) -> TransportEvent {
    let fixed = |value: i64| value as f64 / CLAP_FIXED_TIME_FACTOR;
    let mut event = TransportEvent {
        time: raw.header.time,
        flags: TransportFlags::from_bits_truncate(TRANSPORT_FLAGS.to_core(raw.flags)),
        tempo: raw.tempo,
        tempo_inc: raw.tempo_inc,
        song_position_beats: fixed(raw.song_pos_beats),
        song_position_seconds: fixed(raw.song_pos_seconds),
        loop_start_beats: fixed(raw.loop_start_beats),
        loop_end_beats: fixed(raw.loop_end_beats),
        loop_start_seconds: fixed(raw.loop_start_seconds),
        loop_end_seconds: fixed(raw.loop_end_seconds),
        bar_start_beats: fixed(raw.bar_start),
        bar_number: raw.bar_number,
        tsig_num: raw.tsig_num,
        tsig_denom: raw.tsig_denom,
        // CLAP has no timecode, chord, scale or clock; steady time is the process's.
        ..TransportEvent::default()
    };
    crate::quirks::fill_seconds_loop_given_only_in_beats(&mut event);
    event
}

fn expression_from_clap(id: clap_note_expression) -> Option<NoteExpression> {
    Some(match id {
        CLAP_NOTE_EXPRESSION_VOLUME => NoteExpression::Volume,
        CLAP_NOTE_EXPRESSION_PAN => NoteExpression::Pan,
        CLAP_NOTE_EXPRESSION_TUNING => NoteExpression::Tuning,
        CLAP_NOTE_EXPRESSION_VIBRATO => NoteExpression::Vibrato,
        CLAP_NOTE_EXPRESSION_EXPRESSION => NoteExpression::Expression,
        CLAP_NOTE_EXPRESSION_BRIGHTNESS => NoteExpression::Brightness,
        CLAP_NOTE_EXPRESSION_PRESSURE => NoteExpression::Pressure,
        _ => return None,
    })
}

fn expression_to_clap(expression: NoteExpression) -> clap_note_expression {
    match expression {
        NoteExpression::Volume => CLAP_NOTE_EXPRESSION_VOLUME,
        NoteExpression::Pan => CLAP_NOTE_EXPRESSION_PAN,
        NoteExpression::Tuning => CLAP_NOTE_EXPRESSION_TUNING,
        NoteExpression::Vibrato => CLAP_NOTE_EXPRESSION_VIBRATO,
        NoteExpression::Expression => CLAP_NOTE_EXPRESSION_EXPRESSION,
        NoteExpression::Brightness => CLAP_NOTE_EXPRESSION_BRIGHTNESS,
        NoteExpression::Pressure => CLAP_NOTE_EXPRESSION_PRESSURE,
    }
}

fn note_event(raw: &clap_event_note, time: u32) -> HostNote {
    HostNote {
        time,
        note_id: raw.note_id,
        port_index: raw.port_index,
        channel: raw.channel,
        key: raw.key,
        velocity: raw.velocity,
    }
}

fn note(event: HostNote, event_type: u16) -> clap_event_note {
    clap_event_note {
        header: header::<clap_event_note>(event.time, event_type),
        note_id: event.note_id,
        port_index: event.port_index,
        channel: event.channel,
        key: event.key,
        velocity: event.velocity,
    }
}

fn note_expression(event: NoteExpressionEvent) -> clap_event_note_expression {
    clap_event_note_expression {
        header: header::<clap_event_note_expression>(event.time, CLAP_EVENT_NOTE_EXPRESSION),
        expression_id: expression_to_clap(event.expression),
        note_id: event.note_id,
        port_index: event.port_index,
        channel: event.channel,
        key: event.key,
        value: event.value,
    }
}

fn gesture(event: ParamGestureEvent, event_type: u16) -> clap_event_param_gesture {
    clap_event_param_gesture {
        header: header::<clap_event_param_gesture>(event.time, event_type),
        param_id: event.param_id,
    }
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

fn has_size<T>(header: &clap_event_header) -> bool {
    header.size as usize >= size_of::<T>()
}

/// The whole event `header` begins, as its own type.
///
/// # Safety
///
/// `header` must point to a `T`: a CLAP event struct, which starts with its header, of at
/// least `size_of::<T>()` valid bytes for `'a`.
unsafe fn event<'a, T>(header: *const clap_event_header) -> &'a T {
    // SAFETY: guaranteed by the caller. The reference is made from the host's pointer, not
    // from a narrower reference to the header, so it may read all of `T`.
    unsafe { &*header.cast::<T>() }
}

#[cfg(test)]
mod tests;
