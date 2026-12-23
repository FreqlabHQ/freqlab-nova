//! Events that travel along a graph's event connections: notes, note expressions,
//! parameter changes and MIDI.
//!
//! They are shaped after CLAP's core events, so a hosted CLAP plugin reads and writes them
//! without loss: keys, channels and ports use `-1` as CLAP's wildcard, note IDs are `-1`
//! when unused. An [`EventBuffer`] has a fixed capacity chosen when it is made and never
//! allocates afterwards; SysEx bytes live in the buffer's own byte pool.

use std::ops::Range;

/// One event at a sample offset in the current block.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Event {
    /// Sample offset from the start of the block.
    pub time: u32,
    /// What the event is.
    pub kind: EventKind,
}

/// A note, addressed as CLAP addresses it. `-1` in any field is a wildcard (for note-off,
/// choke and expressions: every matching note).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NoteTarget {
    /// Note port index.
    pub port: i16,
    /// MIDI channel, 0..15.
    pub channel: i16,
    /// MIDI key, 0..127 (60 is middle C).
    pub key: i16,
    /// The host's ID for one note instance, so expressions reach only that voice.
    pub note_id: i32,
}

impl NoteTarget {
    /// Key `key` on port 0, channel 0, without a note ID.
    pub const fn key(key: i16) -> Self {
        Self {
            port: 0,
            channel: 0,
            key,
            note_id: -1,
        }
    }

    /// Every note (the wildcard for parameter events that aren't per note).
    pub const ALL: Self = Self {
        port: -1,
        channel: -1,
        key: -1,
        note_id: -1,
    };
}

/// CLAP's note expressions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Expression {
    /// 0..4, linear (`CLAP_NOTE_EXPRESSION_VOLUME`).
    Volume,
    /// -1..1 (left..right).
    Pan,
    /// Semitones, -120..120.
    Tuning,
    /// Vibrato depth, 0..1.
    Vibrato,
    /// 0..1.
    Expression,
    /// 0..1.
    Brightness,
    /// Polyphonic aftertouch, 0..1.
    Pressure,
}

impl Expression {
    /// The `CLAP_NOTE_EXPRESSION_*` value.
    pub const fn clap_id(self) -> i32 {
        match self {
            Self::Volume => 0,
            Self::Pan => 1,
            Self::Tuning => 2,
            Self::Vibrato => 3,
            Self::Expression => 4,
            Self::Brightness => 5,
            Self::Pressure => 6,
        }
    }

    /// The expression with this `CLAP_NOTE_EXPRESSION_*` value.
    pub const fn from_clap_id(id: i32) -> Option<Self> {
        Some(match id {
            0 => Self::Volume,
            1 => Self::Pan,
            2 => Self::Tuning,
            3 => Self::Vibrato,
            4 => Self::Expression,
            5 => Self::Brightness,
            6 => Self::Pressure,
            _ => return None,
        })
    }
}

/// What happened.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EventKind {
    /// Start a note.
    NoteOn {
        /// The note started.
        note: NoteTarget,
        /// 0..1.
        velocity: f64,
    },
    /// Release a note; its voice may keep sounding through its release.
    NoteOff {
        /// The note or notes released.
        note: NoteTarget,
        /// Release velocity, 0..1.
        velocity: f64,
    },
    /// Stop the voice now, without a release.
    NoteChoke {
        /// The note or notes choked.
        note: NoteTarget,
    },
    /// A voice finished (an instrument tells its host the note's tail is over).
    NoteEnd {
        /// The note whose voice ended.
        note: NoteTarget,
    },
    /// A per-note expression change.
    NoteExpression {
        /// Which expression.
        expression: Expression,
        /// The note or notes it applies to.
        note: NoteTarget,
        /// The new value, in the expression's range (see [`Expression`]).
        value: f64,
    },
    /// A parameter of the receiving node (its own parameter ID; for a hosted plugin, the
    /// CLAP parameter ID), optionally aimed at one note.
    ParamValue {
        /// The parameter's ID.
        param_id: u32,
        /// The note it applies to, or [`NoteTarget::ALL`].
        note: NoteTarget,
        /// The new plain value, in the parameter's own units.
        value: f64,
    },
    /// Modulation of a parameter by `amount`, optionally aimed at one note.
    ParamMod {
        /// The parameter's ID.
        param_id: u32,
        /// The note it applies to, or [`NoteTarget::ALL`].
        note: NoteTarget,
        /// Offset added to the parameter's plain value.
        amount: f64,
    },
    /// The start or end of a parameter gesture (a user dragging a control).
    ParamGesture {
        /// The parameter's ID.
        param_id: u32,
        /// True at the start of the gesture, false at its end.
        begin: bool,
    },
    /// A MIDI 1.0 message (up to three bytes).
    Midi {
        /// MIDI port index.
        port: u16,
        /// Status byte then data bytes; unused trailing bytes are zero.
        data: [u8; 3],
    },
    /// A MIDI 2.0 Universal MIDI Packet.
    Midi2 {
        /// MIDI port index.
        port: u16,
        /// The packet's 32-bit words, first word first; unused trailing words are zero.
        data: [u32; 4],
    },
    /// A SysEx message whose bytes are in the owning buffer's pool; read them with
    /// [`EventBuffer::sysex`]. Copy events between buffers with [`EventBuffer::push_from`],
    /// which copies the bytes too.
    SysEx {
        /// MIDI port index.
        port: u16,
        /// Start of the message in the buffer's byte pool.
        offset: u32,
        /// Message length in bytes.
        len: u32,
    },
}

/// A fixed-capacity, time-ordered list of events for one block.
#[derive(Debug, Clone)]
pub struct EventBuffer {
    events: Vec<Event>,
    bytes: Vec<u8>,
    dropped: u32,
}

/// Events per buffer that [`EventBuffer::default`] makes room for.
pub const DEFAULT_EVENT_CAPACITY: usize = 1024;
/// SysEx bytes per buffer that [`EventBuffer::default`] makes room for.
pub const DEFAULT_SYSEX_CAPACITY: usize = 16 * 1024;

impl Default for EventBuffer {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_EVENT_CAPACITY, DEFAULT_SYSEX_CAPACITY)
    }
}

impl EventBuffer {
    /// Room for `events` events and `sysex_bytes` bytes of SysEx.
    pub fn with_capacity(events: usize, sysex_bytes: usize) -> Self {
        Self {
            events: Vec::with_capacity(events),
            bytes: Vec::with_capacity(sysex_bytes),
            dropped: 0,
        }
    }

    /// Empties the buffer (keeping its capacity) and resets the dropped count.
    pub fn clear(&mut self) {
        self.events.clear();
        self.bytes.clear();
        self.dropped = 0;
    }

    /// Events held (dropped ones not counted).
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Whether the buffer holds no events.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Events that didn't fit since the last [`clear`](Self::clear).
    pub fn dropped(&self) -> u32 {
        self.dropped
    }

    /// The events in time order.
    pub fn iter(&self) -> std::slice::Iter<'_, Event> {
        self.events.iter()
    }

    /// The events in time order.
    pub fn as_slice(&self) -> &[Event] {
        &self.events
    }

    /// Adds an event (not SysEx: use [`push_sysex`](Self::push_sysex)), keeping the buffer
    /// in time order: an event earlier than the last one is placed before it, after any
    /// event at the same time. Returns false (and counts a drop) when full.
    pub fn push(&mut self, event: Event) -> bool {
        if matches!(event.kind, EventKind::SysEx { .. }) {
            self.dropped += 1;
            return false;
        }
        self.insert(event)
    }

    /// Adds a SysEx message at `time` (bytes without framing are fine; they are kept as
    /// given). Returns false when either the event list or the byte pool is full.
    pub fn push_sysex(&mut self, time: u32, port: u16, data: &[u8]) -> bool {
        self.push_sysex_with(time, port, data.len(), |bytes| bytes.copy_from_slice(data))
    }

    /// As [`push_sysex`](Self::push_sysex) for a message of `len` bytes that `write`
    /// fills in place (it gets `len` zeroed bytes), for a source that can't be borrowed
    /// as a slice.
    pub fn push_sysex_with(
        &mut self,
        time: u32,
        port: u16,
        len: usize,
        write: impl FnOnce(&mut [u8]),
    ) -> bool {
        let start = self.bytes.len();
        let (Ok(offset), Ok(length)) = (u32::try_from(start), u32::try_from(len)) else {
            self.dropped += 1;
            return false;
        };
        if self.events.len() == self.events.capacity() || self.bytes.capacity() - start < len {
            self.dropped += 1;
            return false;
        }
        self.bytes.resize(start + len, 0);
        write(&mut self.bytes[start..]);
        self.insert(Event {
            time,
            kind: EventKind::SysEx {
                port,
                offset,
                len: length,
            },
        })
    }

    /// Copies `event`, which belongs to `from`, into this buffer (with its SysEx bytes)
    /// at `time`.
    pub fn push_from(&mut self, from: &EventBuffer, event: &Event, time: u32) -> bool {
        match event.kind {
            EventKind::SysEx { port, .. } => match from.sysex(event) {
                Some(data) => self.push_sysex(time, port, data),
                None => {
                    self.dropped += 1;
                    false
                }
            },
            kind => self.insert(Event { time, kind }),
        }
    }

    /// Replaces this buffer's events with those of `source` within `window`, timed from
    /// the window's start: one piece of a block that is processed in several.
    pub fn assign_window(&mut self, source: &EventBuffer, window: Range<usize>) {
        self.clear();
        let start = u32::try_from(window.start).unwrap_or(u32::MAX);
        let end = u32::try_from(window.end).unwrap_or(u32::MAX);
        for event in source {
            if (start..end).contains(&event.time) {
                self.push_from(source, event, event.time - start);
            }
        }
    }

    /// The bytes of a SysEx event from this buffer.
    pub fn sysex(&self, event: &Event) -> Option<&[u8]> {
        match event.kind {
            EventKind::SysEx { offset, len, .. } => self
                .bytes
                .get(offset as usize..(offset as usize).checked_add(len as usize)?),
            _ => None,
        }
    }

    fn insert(&mut self, event: Event) -> bool {
        if self.events.len() == self.events.capacity() {
            self.dropped += 1;
            return false;
        }
        // Usually appended; otherwise after the last event at or before its time.
        let at = self
            .events
            .iter()
            .rposition(|other| other.time <= event.time)
            .map_or(0, |index| index + 1);
        self.events.insert(at, event);
        true
    }

    /// Copies every event of `from` into this buffer `delay` samples later: for a buffer
    /// holding events due in later blocks, emptied by [`deliver_due`](Self::deliver_due).
    pub(crate) fn push_delayed(&mut self, from: &EventBuffer, delay: u32) {
        for event in from {
            self.push_from(from, event, event.time.saturating_add(delay));
        }
    }

    /// Moves the events due in the next `frames` samples into `into`, then
    /// [`advance`](Self::advance)s past them.
    pub(crate) fn deliver_due(&mut self, frames: usize, into: &mut EventBuffer) {
        for event in self.iter() {
            if event.time as usize >= frames {
                break;
            }
            into.push_from(self, event, event.time);
        }
        self.advance(frames as u32);
    }

    /// Removes the events before `frames` (they belong to a block that is over) and moves
    /// the rest `frames` earlier: for a buffer holding events due in later blocks. Its
    /// SysEx messages must have been pushed in time order, as a delay line pushes them
    /// (see [`compact_bytes`](Self::compact_bytes)).
    pub(crate) fn advance(&mut self, frames: u32) {
        let due = self.events.partition_point(|event| event.time < frames);
        self.events.drain(..due);
        for event in &mut self.events {
            event.time -= frames;
        }
        if self.events.is_empty() {
            self.bytes.clear();
        } else {
            self.compact_bytes();
        }
    }

    /// Drops SysEx bytes no remaining event refers to, so a long-lived buffer's pool
    /// doesn't fill with old messages. Moves bytes in place: no allocation. Each message
    /// moves down over the ones before it, so the events' bytes must lie in the pool in
    /// the events' order, which holds when they were pushed in time order.
    fn compact_bytes(&mut self) {
        let mut write = 0_usize;
        for event in &mut self.events {
            if let EventKind::SysEx { offset, len, .. } = &mut event.kind {
                let start = *offset as usize;
                let length = *len as usize;
                debug_assert!(start >= write, "SysEx bytes out of event order");
                self.bytes.copy_within(start..start + length, write);
                *offset = write as u32;
                write += length;
            }
        }
        self.bytes.truncate(write);
    }
}

impl<'a> IntoIterator for &'a EventBuffer {
    type Item = &'a Event;
    type IntoIter = std::slice::Iter<'a, Event>;

    fn into_iter(self) -> Self::IntoIter {
        self.events.iter()
    }
}

/// The host's transport for one block, as much of it as is known.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Transport {
    /// The transport is running.
    pub playing: bool,
    /// The host is recording.
    pub recording: bool,
    /// Loop playback is on (see [`loop_beats`](Self::loop_beats)).
    pub looping: bool,
    /// Beats per minute.
    pub tempo: Option<f64>,
    /// Song position in quarter notes.
    pub position_beats: Option<f64>,
    /// Song position in seconds.
    pub position_seconds: Option<f64>,
    /// Numerator and denominator, such as `(6, 8)`.
    pub time_signature: Option<(u16, u16)>,
    /// Song position of the current bar's start, in quarter notes.
    pub bar_start_beats: Option<f64>,
    /// The current bar, counted from 0.
    pub bar_number: Option<i32>,
    /// Loop start and end in quarter notes.
    pub loop_beats: Option<(f64, f64)>,
}

/// A block of `frames` frames as consecutive ranges of at most `max_block` frames (at
/// least one frame each), for processors that take long blocks in pieces. A block that
/// fits comes back as one range.
pub fn block_chunks(frames: usize, max_block: usize) -> impl Iterator<Item = Range<usize>> {
    let step = max_block.max(1);
    (0..frames)
        .step_by(step)
        .map(move |start| start..frames.min(start + step))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_block_is_cut_into_pieces_that_cover_it_once() {
        assert_eq!(block_chunks(0, 64).count(), 0);
        assert_eq!(block_chunks(64, 64).collect::<Vec<_>>(), vec![0..64]);
        assert_eq!(
            block_chunks(150, 64).collect::<Vec<_>>(),
            [0..64, 64..128, 128..150]
        );
        assert_eq!(block_chunks(2, 0).collect::<Vec<_>>(), [0..1, 1..2]);
    }

    #[test]
    fn a_window_takes_its_events_and_times_them_from_its_start() {
        let mut source = EventBuffer::with_capacity(8, 16);
        source.push(note_on(3, 1));
        source.push_sysex(64, 0, &[0xF0, 0xF7]);
        source.push(note_on(100, 2));
        source.push(note_on(128, 3));
        let mut window = EventBuffer::with_capacity(8, 16);
        window.push(note_on(0, 9));
        window.assign_window(&source, 64..128);
        assert_eq!(keys(&window), [(0, -1), (36, 2)]);
        assert_eq!(window.sysex(&window.as_slice()[0]), Some(&[0xF0, 0xF7][..]));
    }

    fn note_on(time: u32, key: i16) -> Event {
        Event {
            time,
            kind: EventKind::NoteOn {
                note: NoteTarget::key(key),
                velocity: 1.0,
            },
        }
    }

    fn keys(buffer: &EventBuffer) -> Vec<(u32, i16)> {
        buffer
            .iter()
            .map(|event| match event.kind {
                EventKind::NoteOn { note, .. } => (event.time, note.key),
                _ => (event.time, -1),
            })
            .collect()
    }

    #[test]
    fn events_stay_in_time_order_and_equal_times_keep_their_arrival_order() {
        let mut buffer = EventBuffer::with_capacity(8, 0);
        buffer.push(note_on(10, 1));
        buffer.push(note_on(5, 2));
        buffer.push(note_on(10, 3));
        buffer.push(note_on(0, 4));
        assert_eq!(keys(&buffer), [(0, 4), (5, 2), (10, 1), (10, 3)]);
    }

    #[test]
    fn a_full_buffer_counts_what_it_drops_and_never_grows() {
        let mut buffer = EventBuffer::with_capacity(2, 4);
        assert!(buffer.push(note_on(0, 1)));
        assert!(buffer.push(note_on(0, 2)));
        assert!(!buffer.push(note_on(0, 3)));
        buffer.clear();
        assert!(buffer.push_sysex(0, 0, &[1, 2, 3]));
        assert!(!buffer.push_sysex(1, 0, &[4, 5]), "byte pool full");
        assert_eq!(buffer.dropped(), 1);
        assert!(
            !buffer.push(Event {
                time: 0,
                kind: EventKind::SysEx {
                    port: 0,
                    offset: 0,
                    len: 3
                }
            }),
            "SysEx needs its bytes"
        );
    }

    #[test]
    fn sysex_bytes_follow_the_event_between_buffers_and_across_blocks() {
        let mut from = EventBuffer::with_capacity(4, 64);
        from.push_sysex(3, 0, &[0xF0, 1, 2, 0xF7]);
        let mut to = EventBuffer::with_capacity(4, 64);
        to.push_sysex(0, 0, &[0xF0, 9, 0xF7]);
        let event = from.as_slice()[0];
        assert!(to.push_from(&from, &event, 70));
        to.advance(64);
        assert_eq!(to.len(), 1);
        let moved = to.as_slice()[0];
        assert_eq!(moved.time, 6);
        assert_eq!(to.sysex(&moved), Some(&[0xF0, 1, 2, 0xF7][..]));
        assert_eq!(to.bytes.len(), 4, "the old message's bytes were reclaimed");
    }

    #[test]
    fn expressions_round_trip_through_their_clap_ids() {
        for id in 0..7 {
            assert_eq!(
                Expression::from_clap_id(id).map(Expression::clap_id),
                Some(id)
            );
        }
        assert_eq!(Expression::from_clap_id(7), None);
    }
}
