//! Atom sequences: how LV2 plugins take and send events (MIDI here) in time with a block.
//! The layout is `nova_lv2_sys::atom`'s; this is the host's side of it, between sequences
//! and the graph's events.

use nova_graph::{Event, EventBuffer, EventKind};
use nova_lv2_sys::atom::{SequenceWriter, events, object_class, prepare_output};
use nova_lv2_sys::uris;
use nova_midi::message::{note_off_unit, note_on_unit};

use super::features::map;

/// Bytes of the atom header and the sequence body header before the first event.
#[cfg(test)]
const HEADER: usize = nova_lv2_sys::atom::SEQUENCE_HEADER;

/// The numbers of the atom types a sequence uses, mapped once.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AtomTypes {
    sequence: u32,
    chunk: u32,
    object: u32,
    midi: u32,
    state_changed: u32,
}

impl AtomTypes {
    pub(crate) fn new() -> Self {
        Self {
            sequence: map(uris::atom::SEQUENCE),
            chunk: map(uris::atom::CHUNK),
            object: map(uris::atom::OBJECT),
            midi: map(uris::midi::MIDI_EVENT),
            state_changed: map(uris::state::STATE_CHANGED),
        }
    }

    /// Whether an event (its atom type and body) is a `state:StateChanged` object.
    pub(crate) fn is_state_changed(&self, kind: u32, body: &[u8]) -> bool {
        kind == self.object && object_class(body) == Some(self.state_changed)
    }
}

/// A sequence buffer, 8-byte aligned as atoms must be.
pub(crate) struct Sequence {
    words: Vec<u64>,
}

impl Sequence {
    /// A buffer of `bytes` (rounded up to whole words).
    pub(crate) fn new(bytes: usize) -> Self {
        Self {
            words: vec![
                0;
                bytes
                    .div_ceil(8)
                    .max(nova_lv2_sys::atom::SEQUENCE_HEADER / 8)
            ],
        }
    }

    pub(crate) fn as_mut_ptr(&mut self) -> *mut std::ffi::c_void {
        self.words.as_mut_ptr().cast()
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        let len = self.words.len() * 8;
        // SAFETY: the words' own memory, as bytes.
        unsafe { std::slice::from_raw_parts_mut(self.words.as_mut_ptr().cast::<u8>(), len) }
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the words' own memory, as bytes.
        unsafe {
            std::slice::from_raw_parts(self.words.as_ptr().cast::<u8>(), self.words.len() * 8)
        }
    }

    /// The block's notes and MIDI as MIDI events, in time order, after `messages` (atoms
    /// the plugin's editor sent this port: type and body, at the block's start); what
    /// doesn't fit is dropped. Doesn't allocate.
    pub(crate) fn write_input<'a>(
        &mut self,
        events: Option<&EventBuffer>,
        frames: u32,
        types: AtomTypes,
        messages: impl Iterator<Item = (u32, &'a [u8])>,
    ) {
        let Some(mut writer) = SequenceWriter::new(self.bytes_mut(), types.sequence) else {
            return;
        };
        for (kind, body) in messages {
            writer.push(0, kind, body);
        }
        let Some(events) = events else {
            return;
        };
        // Within the block: its last frame at the latest.
        let last = frames.saturating_sub(1);
        for event in events.iter() {
            let time = i64::from(event.time.min(last));
            if let EventKind::SysEx { .. } = event.kind {
                if let Some(bytes) = events.sysex(event) {
                    writer.push(time, types.midi, bytes);
                }
                continue;
            }
            each_midi(event, |message| {
                writer.push(time, types.midi, message);
            });
        }
    }

    /// Readies an output: the whole buffer is the plugin's to write a sequence into.
    pub(crate) fn prepare_output(&mut self, types: AtomTypes) {
        prepare_output(self.bytes_mut(), types.chunk);
    }

    /// Every event the plugin wrote into an output, in order: its frame (clamped to the
    /// block), its atom type and its body. Doesn't allocate.
    pub(crate) fn each_output(
        &self,
        frames: u32,
        types: AtomTypes,
        mut each: impl FnMut(u32, u32, &[u8]),
    ) {
        for (time, kind, body) in events(self.bytes(), types.sequence) {
            let time = time.clamp(0, i64::from(frames.saturating_sub(1))) as u32;
            each(time, kind, body);
        }
    }

    /// The MIDI events the plugin wrote into an output, into `out` (times clamped to the
    /// `frames` it ran, then `offset` later: where in the block it ran). Doesn't allocate
    /// beyond `out`'s capacity.
    pub(crate) fn read_output(
        &self,
        out: &mut EventBuffer,
        (offset, frames): (u32, u32),
        types: AtomTypes,
    ) {
        self.each_output(frames, types, |time, kind, data| {
            if kind != types.midi {
                return;
            }
            let time = time + offset;
            match data {
                [0xF0, ..] => {
                    out.push_sysex(time, 0, data);
                }
                [status, rest @ ..] if rest.len() <= 2 => {
                    let mut message = [*status, 0, 0];
                    message[1..1 + rest.len()].copy_from_slice(rest);
                    out.push(Event {
                        time,
                        kind: EventKind::Midi {
                            port: 0,
                            data: message,
                        },
                    });
                }
                _ => {}
            }
        });
    }
}

/// MIDI 1.0's All Sound Off and All Notes Off controllers.
const ALL_SOUND_OFF: u8 = 120;
const ALL_NOTES_OFF: u8 = 123;

/// An event as MIDI 1.0 messages, if it is a note or MIDI message: a note on every
/// channel (channel -1) is one a channel, and a note off or choke for every key (key -1)
/// is All Notes Off or All Sound Off.
fn each_midi(event: &Event, mut each: impl FnMut(&[u8])) {
    let (target, velocity, on, every_key) = match event.kind {
        EventKind::NoteOn { note, velocity } => (note, velocity, true, None),
        EventKind::NoteOff { note, velocity } => (note, velocity, false, Some(ALL_NOTES_OFF)),
        EventKind::NoteChoke { note } => (note, 0.0, false, Some(ALL_SOUND_OFF)),
        EventKind::Midi { data, .. } => return each(&data[..message_length(data[0])]),
        _ => return,
    };
    let channels = if target.channel == -1 {
        0..=15
    } else {
        let channel = target.channel.clamp(0, 15) as u8;
        channel..=channel
    };
    for channel in channels {
        if target.key == -1 {
            if let Some(controller) = every_key {
                each(&[0xB0 | channel, controller, 0]);
            }
        } else if let Some(key) = u8::try_from(target.key).ok().filter(|key| *key <= 127) {
            let message = if on {
                note_on_unit(channel, key, velocity)
            } else {
                note_off_unit(channel, key, velocity)
            };
            each(&message);
        }
    }
}

/// How many bytes a MIDI 1.0 message with this status has.
fn message_length(status: u8) -> usize {
    match status & 0xF0 {
        0xC0 | 0xD0 => 2,
        0xF0 => match status {
            0xF1 | 0xF3 => 2,
            0xF2 => 3,
            _ => 1,
        },
        _ => 3,
    }
}

#[cfg(test)]
mod tests {
    use nova_graph::NoteTarget;

    use super::*;

    #[test]
    fn a_note_for_every_key_or_channel_is_a_message_for_each() {
        let messages = |kind| {
            let mut found = Vec::new();
            each_midi(&Event { time: 0, kind }, |message| {
                found.push(message.to_vec())
            });
            found
        };
        let target = |channel, key| NoteTarget {
            note_id: -1,
            port: 0,
            channel,
            key,
        };
        assert_eq!(
            messages(EventKind::NoteChoke {
                note: target(2, -1)
            }),
            [vec![0xB2, ALL_SOUND_OFF, 0]]
        );
        let every = messages(EventKind::NoteOff {
            note: target(-1, -1),
            velocity: 0.0,
        });
        assert_eq!(every.len(), 16);
        assert_eq!(every[15], [0xBF, ALL_NOTES_OFF, 0]);
        assert_eq!(
            messages(EventKind::NoteOn {
                note: target(0, -1),
                velocity: 1.0
            }),
            Vec::<Vec<u8>>::new(),
            "no note on for every key"
        );
    }

    #[test]
    fn midi_goes_in_as_a_sequence_and_comes_back_out() {
        let types = AtomTypes::new();
        let mut events = EventBuffer::default();
        events.push(Event {
            time: 3,
            kind: EventKind::NoteOn {
                note: NoteTarget {
                    note_id: -1,
                    port: 0,
                    channel: 1,
                    key: 60,
                },
                velocity: 1.0,
            },
        });
        events.push(Event {
            time: 7,
            kind: EventKind::Midi {
                port: 0,
                data: [0xC2, 5, 0],
            },
        });
        events.push_sysex(9, 0, &[0xF0, 1, 2, 3, 0xF7]);
        let mut sequence = Sequence::new(1024);
        sequence.write_input(Some(&events), 64, types, std::iter::empty());
        // A plugin that echoes its input writes the same sequence out.
        let mut out = EventBuffer::default();
        sequence.read_output(&mut out, (0, 64), types);
        let read: Vec<_> = out.iter().map(|event| (event.time, event.kind)).collect();
        assert_eq!(read.len(), 3, "{read:?}");
        assert_eq!(
            read[0],
            (
                3,
                EventKind::Midi {
                    port: 0,
                    data: [0x91, 60, 127]
                }
            )
        );
        assert_eq!(
            read[1],
            (
                7,
                EventKind::Midi {
                    port: 0,
                    data: [0xC2, 5, 0]
                }
            )
        );
        assert_eq!(
            out.sysex(&out.as_slice()[2]),
            Some(&[0xF0, 1, 2, 3, 0xF7][..])
        );
    }

    #[test]
    fn a_later_piece_of_a_block_reads_out_later_and_state_changes_are_recognised() {
        let types = AtomTypes::new();
        let mut events = EventBuffer::default();
        events.push(Event {
            time: 5,
            kind: EventKind::Midi {
                port: 0,
                data: [0x90, 60, 100],
            },
        });
        let changed = [0_u32.to_ne_bytes(), types.state_changed.to_ne_bytes()].concat();
        let other = [0_u32.to_ne_bytes(), types.midi.to_ne_bytes()].concat();
        let mut sequence = Sequence::new(1024);
        sequence.write_input(
            Some(&events),
            16,
            types,
            [(types.object, &changed[..]), (types.object, &other[..])].into_iter(),
        );
        let mut out = EventBuffer::default();
        sequence.read_output(&mut out, (100, 16), types);
        assert_eq!(out.as_slice()[0].time, 105);
        let mut seen = Vec::new();
        sequence.each_output(16, types, |_, kind, body| {
            seen.push(types.is_state_changed(kind, body));
        });
        assert_eq!(seen, [true, false, false]);
    }

    #[test]
    fn what_doesnt_fit_is_dropped_and_a_bad_output_reads_as_nothing() {
        let types = AtomTypes::new();
        let mut events = EventBuffer::default();
        for time in 0..100 {
            events.push(Event {
                time,
                kind: EventKind::Midi {
                    port: 0,
                    data: [0x90, 60, 100],
                },
            });
        }
        let mut sequence = Sequence::new(HEADER + 3 * 24);
        sequence.write_input(Some(&events), 128, types, std::iter::empty());
        let mut out = EventBuffer::default();
        sequence.read_output(&mut out, (0, 128), types);
        assert_eq!(out.len(), 3);
        // An output the plugin left as the host prepared it (a chunk) holds nothing.
        sequence.prepare_output(types);
        let mut out = EventBuffer::default();
        sequence.read_output(&mut out, (0, 128), types);
        assert!(out.is_empty());
    }
}
