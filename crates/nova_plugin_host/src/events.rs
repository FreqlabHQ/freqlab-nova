//! Graph events to CLAP events and back, without allocating.

use std::ffi::c_void;
use std::ptr;

use clap_sys::events::{
    CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_MIDI, CLAP_EVENT_MIDI_SYSEX, CLAP_EVENT_MIDI2,
    CLAP_EVENT_NOTE_CHOKE, CLAP_EVENT_NOTE_END, CLAP_EVENT_NOTE_EXPRESSION, CLAP_EVENT_NOTE_OFF,
    CLAP_EVENT_NOTE_ON, CLAP_EVENT_PARAM_GESTURE_BEGIN, CLAP_EVENT_PARAM_GESTURE_END,
    CLAP_EVENT_PARAM_MOD, CLAP_EVENT_PARAM_VALUE, CLAP_TRANSPORT_HAS_BEATS_TIMELINE,
    CLAP_TRANSPORT_HAS_SECONDS_TIMELINE, CLAP_TRANSPORT_HAS_TEMPO,
    CLAP_TRANSPORT_HAS_TIME_SIGNATURE, CLAP_TRANSPORT_IS_LOOP_ACTIVE, CLAP_TRANSPORT_IS_PLAYING,
    CLAP_TRANSPORT_IS_RECORDING, clap_event_header, clap_event_midi, clap_event_midi_sysex,
    clap_event_midi2, clap_event_note, clap_event_note_expression, clap_event_param_gesture,
    clap_event_param_mod, clap_event_param_value, clap_event_transport, clap_input_events,
    clap_output_events,
};
use clap_sys::fixedpoint::{CLAP_BEATTIME_FACTOR, CLAP_SECTIME_FACTOR};
use nova_graph::{Event, EventBuffer, EventKind, Expression, NoteTarget, Transport};
use nova_sync::SpscRing;

/// One CLAP event of any kind this host sends.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) enum RawEvent {
    Note(clap_event_note),
    Expression(clap_event_note_expression),
    Param(clap_event_param_value),
    Mod(clap_event_param_mod),
    Gesture(clap_event_param_gesture),
    Midi(clap_event_midi),
    Midi2(clap_event_midi2),
    SysEx(clap_event_midi_sysex),
}

impl RawEvent {
    fn header(&self) -> *const clap_event_header {
        match self {
            Self::Note(event) => &event.header,
            Self::Expression(event) => &event.header,
            Self::Param(event) => &event.header,
            Self::Mod(event) => &event.header,
            Self::Gesture(event) => &event.header,
            Self::Midi(event) => &event.header,
            Self::Midi2(event) => &event.header,
            Self::SysEx(event) => &event.header,
        }
    }
}

fn header<T>(time: u32, type_: u16) -> clap_event_header {
    clap_event_header {
        size: size_of::<T>() as u32,
        time,
        space_id: CLAP_CORE_EVENT_SPACE_ID,
        type_,
        flags: 0,
    }
}

fn note(time: u32, type_: u16, note: NoteTarget, velocity: f64) -> clap_event_note {
    clap_event_note {
        header: header::<clap_event_note>(time, type_),
        note_id: note.note_id,
        port_index: note.port,
        channel: note.channel,
        key: note.key,
        velocity,
    }
}

/// A parameter value event that targets no particular note.
pub(crate) fn param_event(time: u32, param_id: u32, value: f64) -> RawEvent {
    RawEvent::Param(clap_event_param_value {
        header: header::<clap_event_param_value>(time, CLAP_EVENT_PARAM_VALUE),
        param_id,
        cookie: ptr::null_mut(),
        note_id: -1,
        port_index: -1,
        channel: -1,
        key: -1,
        value,
    })
}

/// The CLAP form of a graph event; SysEx points into `buffer`'s byte pool, which must
/// outlive the process call.
pub(crate) fn to_clap(buffer: &EventBuffer, event: &Event) -> Option<RawEvent> {
    let time = event.time;
    Some(match event.kind {
        EventKind::NoteOn {
            note: target,
            velocity,
        } => RawEvent::Note(note(time, CLAP_EVENT_NOTE_ON, target, velocity)),
        EventKind::NoteOff {
            note: target,
            velocity,
        } => RawEvent::Note(note(time, CLAP_EVENT_NOTE_OFF, target, velocity)),
        EventKind::NoteChoke { note: target } => {
            RawEvent::Note(note(time, CLAP_EVENT_NOTE_CHOKE, target, 0.0))
        }
        EventKind::NoteEnd { note: target } => {
            RawEvent::Note(note(time, CLAP_EVENT_NOTE_END, target, 0.0))
        }
        EventKind::NoteExpression {
            expression,
            note,
            value,
        } => RawEvent::Expression(clap_event_note_expression {
            header: header::<clap_event_note_expression>(time, CLAP_EVENT_NOTE_EXPRESSION),
            expression_id: expression.clap_id(),
            note_id: note.note_id,
            port_index: note.port,
            channel: note.channel,
            key: note.key,
            value,
        }),
        EventKind::ParamValue {
            param_id,
            note,
            value,
        } => RawEvent::Param(clap_event_param_value {
            header: header::<clap_event_param_value>(time, CLAP_EVENT_PARAM_VALUE),
            param_id,
            cookie: ptr::null_mut(),
            note_id: note.note_id,
            port_index: note.port,
            channel: note.channel,
            key: note.key,
            value,
        }),
        EventKind::ParamMod {
            param_id,
            note,
            amount,
        } => RawEvent::Mod(clap_event_param_mod {
            header: header::<clap_event_param_mod>(time, CLAP_EVENT_PARAM_MOD),
            param_id,
            cookie: ptr::null_mut(),
            note_id: note.note_id,
            port_index: note.port,
            channel: note.channel,
            key: note.key,
            amount,
        }),
        EventKind::ParamGesture { param_id, begin } => {
            RawEvent::Gesture(clap_event_param_gesture {
                header: header::<clap_event_param_gesture>(
                    time,
                    if begin {
                        CLAP_EVENT_PARAM_GESTURE_BEGIN
                    } else {
                        CLAP_EVENT_PARAM_GESTURE_END
                    },
                ),
                param_id,
            })
        }
        EventKind::Midi { port, data } => RawEvent::Midi(clap_event_midi {
            header: header::<clap_event_midi>(time, CLAP_EVENT_MIDI),
            port_index: port,
            data,
        }),
        EventKind::Midi2 { port, data } => RawEvent::Midi2(clap_event_midi2 {
            header: header::<clap_event_midi2>(time, CLAP_EVENT_MIDI2),
            port_index: port,
            data,
        }),
        EventKind::SysEx { port, .. } => {
            let bytes = buffer.sysex(event)?;
            RawEvent::SysEx(clap_event_midi_sysex {
                header: header::<clap_event_midi_sysex>(time, CLAP_EVENT_MIDI_SYSEX),
                port_index: port,
                buffer: bytes.as_ptr(),
                size: bytes.len() as u32,
            })
        }
    })
}

pub(crate) struct InputList<'a> {
    events: &'a [RawEvent],
}

impl<'a> InputList<'a> {
    pub(crate) fn new(events: &'a [RawEvent]) -> Self {
        Self { events }
    }

    /// The `clap_input_events` for this list; valid while `self` is.
    pub(crate) fn raw(&self) -> clap_input_events {
        clap_input_events {
            ctx: self as *const Self as *mut c_void,
            size: Some(input_size),
            get: Some(input_get),
        }
    }
}

unsafe extern "C" fn input_size(list: *const clap_input_events) -> u32 {
    // SAFETY: ctx is the InputList that made this struct, alive during the call.
    let list = unsafe { &*((*list).ctx as *const InputList<'_>) };
    list.events.len() as u32
}

unsafe extern "C" fn input_get(
    list: *const clap_input_events,
    index: u32,
) -> *const clap_event_header {
    // SAFETY: as in input_size.
    let list = unsafe { &*((*list).ctx as *const InputList<'_>) };
    list.events
        .get(index as usize)
        .map_or(ptr::null(), RawEvent::header)
}

/// A parameter change on the plugin's side, for the main thread.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum ParamOut {
    Value { id: u32, value: f64 },
    Gesture { id: u32, begin: bool },
}

/// Where a plugin's output events go during one process call.
pub(crate) struct OutputSink<'a> {
    pub(crate) events: &'a mut EventBuffer,
    pub(crate) params: &'a SpscRing<ParamOut>,
    /// Added to each event's time (when a long block is processed in pieces).
    pub(crate) offset: u32,
    /// The frames of the call: an event the plugin times past them lands on the last.
    pub(crate) frames: u32,
}

impl OutputSink<'_> {
    pub(crate) fn raw(&mut self) -> clap_output_events {
        clap_output_events {
            ctx: self as *mut Self as *mut c_void,
            try_push: Some(output_push),
        }
    }
}

fn target(port: i16, channel: i16, key: i16, note_id: i32) -> NoteTarget {
    NoteTarget {
        port,
        channel,
        key,
        note_id,
    }
}

unsafe extern "C" fn output_push(
    list: *const clap_output_events,
    event: *const clap_event_header,
) -> bool {
    // SAFETY: ctx is the OutputSink that made this struct, alive and exclusively ours
    // during the process call.
    let sink = unsafe { &mut *((*list).ctx as *mut OutputSink<'_>) };
    // SAFETY: the plugin passes a valid event header.
    let Some(header) = (unsafe { event.as_ref() }) else {
        return false;
    };
    if header.space_id != CLAP_CORE_EVENT_SPACE_ID {
        // Events of other spaces aren't understood here; accepted and dropped.
        return true;
    }
    let time = header.time.min(sink.frames.saturating_sub(1)) + sink.offset;
    /// The event as the struct its type names, when it is as large as that struct (the
    /// plugin's `size` is all that says how much of it can be read).
    unsafe fn sized<'a, T>(event: *const clap_event_header) -> Option<&'a T> {
        // SAFETY: a valid header, by the caller; the cast is read only when the event
        // says it is that long.
        unsafe { ((*event).size as usize >= size_of::<T>()).then(|| &*(event as *const T)) }
    }
    // An event shorter than its type is refused.
    macro_rules! event_as {
        ($type:ty) => {
            // SAFETY: `type_` says which struct the header starts.
            match unsafe { sized::<$type>(event) } {
                Some(event) => event,
                None => return false,
            }
        };
    }
    let kind = match header.type_ {
        CLAP_EVENT_NOTE_ON | CLAP_EVENT_NOTE_OFF | CLAP_EVENT_NOTE_CHOKE | CLAP_EVENT_NOTE_END => {
            let e = event_as!(clap_event_note);
            let note = target(e.port_index, e.channel, e.key, e.note_id);
            match header.type_ {
                CLAP_EVENT_NOTE_ON => EventKind::NoteOn {
                    note,
                    velocity: e.velocity,
                },
                CLAP_EVENT_NOTE_OFF => EventKind::NoteOff {
                    note,
                    velocity: e.velocity,
                },
                CLAP_EVENT_NOTE_CHOKE => EventKind::NoteChoke { note },
                _ => EventKind::NoteEnd { note },
            }
        }
        CLAP_EVENT_NOTE_EXPRESSION => {
            let e = event_as!(clap_event_note_expression);
            let Some(expression) = Expression::from_clap_id(e.expression_id) else {
                return true;
            };
            EventKind::NoteExpression {
                expression,
                note: target(e.port_index, e.channel, e.key, e.note_id),
                value: e.value,
            }
        }
        CLAP_EVENT_PARAM_VALUE => {
            let e = event_as!(clap_event_param_value);
            if !e.value.is_finite() {
                // Not a value: it would poison whatever follows the parameter.
                return true;
            }
            // A full queue (the main thread not polling) drops the main thread's copy;
            // the event still carries the change.
            sink.params.push(ParamOut::Value {
                id: e.param_id,
                value: e.value,
            });
            EventKind::ParamValue {
                param_id: e.param_id,
                note: target(e.port_index, e.channel, e.key, e.note_id),
                value: e.value,
            }
        }
        CLAP_EVENT_PARAM_MOD => {
            let e = event_as!(clap_event_param_mod);
            EventKind::ParamMod {
                param_id: e.param_id,
                note: target(e.port_index, e.channel, e.key, e.note_id),
                amount: e.amount,
            }
        }
        CLAP_EVENT_PARAM_GESTURE_BEGIN | CLAP_EVENT_PARAM_GESTURE_END => {
            let e = event_as!(clap_event_param_gesture);
            let begin = header.type_ == CLAP_EVENT_PARAM_GESTURE_BEGIN;
            // As for values: a full queue drops only the main thread's copy.
            sink.params.push(ParamOut::Gesture {
                id: e.param_id,
                begin,
            });
            EventKind::ParamGesture {
                param_id: e.param_id,
                begin,
            }
        }
        CLAP_EVENT_MIDI => {
            let e = event_as!(clap_event_midi);
            EventKind::Midi {
                port: e.port_index,
                data: e.data,
            }
        }
        CLAP_EVENT_MIDI2 => {
            let e = event_as!(clap_event_midi2);
            EventKind::Midi2 {
                port: e.port_index,
                data: e.data,
            }
        }
        CLAP_EVENT_MIDI_SYSEX => {
            let e = event_as!(clap_event_midi_sysex);
            let bytes = if e.buffer.is_null() {
                &[][..]
            } else {
                // SAFETY: the plugin's buffer is valid during this call.
                unsafe { std::slice::from_raw_parts(e.buffer, e.size as usize) }
            };
            return sink.events.push_sysex(time, e.port_index, bytes);
        }
        _ => return true,
    };
    sink.events.push(Event { time, kind })
}

/// The CLAP transport event for a graph transport.
pub(crate) fn transport(transport: &Transport) -> clap_event_transport {
    let mut flags = 0;
    let set = |flags: &mut u32, flag: u32, on: bool| {
        if on {
            *flags |= flag;
        }
    };
    set(&mut flags, CLAP_TRANSPORT_IS_PLAYING, transport.playing);
    set(&mut flags, CLAP_TRANSPORT_IS_RECORDING, transport.recording);
    set(&mut flags, CLAP_TRANSPORT_IS_LOOP_ACTIVE, transport.looping);
    set(
        &mut flags,
        CLAP_TRANSPORT_HAS_TEMPO,
        transport.tempo.is_some(),
    );
    set(
        &mut flags,
        CLAP_TRANSPORT_HAS_BEATS_TIMELINE,
        transport.position_beats.is_some(),
    );
    set(
        &mut flags,
        CLAP_TRANSPORT_HAS_SECONDS_TIMELINE,
        transport.position_seconds.is_some(),
    );
    set(
        &mut flags,
        CLAP_TRANSPORT_HAS_TIME_SIGNATURE,
        transport.time_signature.is_some(),
    );
    let beats = |beats: f64| (beats * CLAP_BEATTIME_FACTOR as f64).round() as i64;
    let seconds = |seconds: f64| (seconds * CLAP_SECTIME_FACTOR as f64).round() as i64;
    let (signature_numerator, signature_denominator) = transport.time_signature.unwrap_or((4, 4));
    let (loop_start, loop_end) = transport.loop_beats.unwrap_or((0.0, 0.0));
    clap_event_transport {
        header: header::<clap_event_transport>(0, clap_sys::events::CLAP_EVENT_TRANSPORT),
        flags,
        song_pos_beats: beats(transport.position_beats.unwrap_or(0.0)),
        song_pos_seconds: seconds(transport.position_seconds.unwrap_or(0.0)),
        tempo: transport.tempo.unwrap_or(120.0),
        tempo_inc: 0.0,
        loop_start_beats: beats(loop_start),
        loop_end_beats: beats(loop_end),
        loop_start_seconds: 0,
        loop_end_seconds: 0,
        bar_start: beats(transport.bar_start_beats.unwrap_or(0.0)),
        bar_number: transport.bar_number.unwrap_or(0),
        tsig_num: signature_numerator,
        tsig_denom: signature_denominator,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_events_survive_a_round_trip_through_clap() {
        let mut from = EventBuffer::default();
        let note = NoteTarget {
            port: 0,
            channel: 3,
            key: 64,
            note_id: 7,
        };
        let kinds = [
            EventKind::NoteOn {
                note,
                velocity: 0.5,
            },
            EventKind::NoteOff {
                note,
                velocity: 0.25,
            },
            EventKind::NoteChoke { note },
            EventKind::NoteEnd { note },
            EventKind::NoteExpression {
                expression: Expression::Tuning,
                note,
                value: -2.0,
            },
            EventKind::ParamValue {
                param_id: 9,
                note: NoteTarget::ALL,
                value: 0.75,
            },
            EventKind::ParamMod {
                param_id: 9,
                note,
                amount: 0.1,
            },
            EventKind::ParamGesture {
                param_id: 9,
                begin: true,
            },
            EventKind::Midi {
                port: 1,
                data: [0x90, 60, 100],
            },
            EventKind::Midi2 {
                port: 0,
                data: [0x4090_3c00, 0xffff_0000, 0, 0],
            },
        ];
        for (time, kind) in kinds.iter().enumerate() {
            from.push(Event {
                time: time as u32,
                kind: *kind,
            });
        }
        from.push_sysex(20, 0, &[0xF0, 0x7E, 0xF7]);
        let raw: Vec<RawEvent> = from.iter().filter_map(|e| to_clap(&from, e)).collect();
        assert_eq!(raw.len(), from.len());
        let params = SpscRing::new(16);
        let mut to = EventBuffer::default();
        let mut sink = OutputSink {
            events: &mut to,
            params: &params,
            offset: 100,
            frames: 64,
        };
        let out = sink.raw();
        for event in &raw {
            // SAFETY: the sink's own output list, and an event that outlives the call.
            assert!(unsafe { (out.try_push.unwrap())(&out, event.header()) });
        }
        assert_eq!(to.len(), from.len());
        for (back, original) in to.iter().zip(from.iter()) {
            assert_eq!(back.time, original.time + 100);
            if let EventKind::SysEx { .. } = original.kind {
                assert_eq!(to.sysex(back), from.sysex(original));
            } else {
                assert_eq!(back.kind, original.kind);
            }
        }
        assert_eq!(params.pop(), Some(ParamOut::Value { id: 9, value: 0.75 }));
        assert_eq!(params.pop(), Some(ParamOut::Gesture { id: 9, begin: true }));
    }

    #[test]
    fn output_events_a_plugin_got_wrong_are_refused_or_put_right() {
        let params = SpscRing::new(16);
        let mut to = EventBuffer::default();
        let mut sink = OutputSink {
            events: &mut to,
            params: &params,
            offset: 128,
            frames: 64,
        };
        let out = sink.raw();
        // SAFETY: the sink's own output list, and an event that outlives the call.
        let push = |event: &RawEvent| unsafe { (out.try_push.unwrap())(&out, event.header()) };
        let mut from = EventBuffer::default();
        from.push(Event {
            time: 3,
            kind: EventKind::ParamValue {
                param_id: 9,
                note: NoteTarget::ALL,
                value: 0.5,
            },
        });
        let event = from.as_slice()[0];
        let Some(RawEvent::Param(good)) = to_clap(&from, &event) else {
            panic!("a parameter event");
        };
        // Timed far past the block (and past what adding the offset could hold).
        let mut late = good;
        late.header.time = u32::MAX;
        assert!(push(&RawEvent::Param(late)));
        // Shorter than the struct its type names: nothing past the header is read.
        let mut short = good;
        short.header.size = size_of::<clap_event_header>() as u32;
        assert!(!push(&RawEvent::Param(short)));
        // A value that isn't a number goes nowhere.
        let mut nan = good;
        nan.value = f64::NAN;
        assert!(push(&RawEvent::Param(nan)));
        assert_eq!(to.len(), 1);
        assert_eq!(to.as_slice()[0].time, 128 + 63);
        assert_eq!(params.pop(), Some(ParamOut::Value { id: 9, value: 0.5 }));
        assert_eq!(params.pop(), None);
    }

    #[test]
    fn the_transport_says_which_fields_are_known() {
        let event = transport(&Transport {
            playing: true,
            tempo: Some(90.0),
            position_beats: Some(2.5),
            time_signature: Some((3, 4)),
            ..Transport::default()
        });
        assert_eq!(
            event.flags,
            CLAP_TRANSPORT_IS_PLAYING
                | CLAP_TRANSPORT_HAS_TEMPO
                | CLAP_TRANSPORT_HAS_BEATS_TIMELINE
                | CLAP_TRANSPORT_HAS_TIME_SIGNATURE
        );
        assert_eq!(
            event.song_pos_beats,
            (2.5 * CLAP_BEATTIME_FACTOR as f64) as i64
        );
        assert_eq!((event.tsig_num, event.tsig_denom), (3, 4));
        assert_eq!(event.tempo, 90.0);
    }
}
