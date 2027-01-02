//! The event ports: MIDI (SysEx included) in from `control`, and MIDI out and
//! `state:StateChanged` to `notify`.
//!
//! Either port may be unconnected, in which case nothing is read or written. The output's
//! capacity is read from its atom header at every `run` (hosts set it there, and some
//! change it between calls); what doesn't fit is dropped and counted.

use std::ffi::c_void;

use nova_lv2_sys::atom::{ATOM_HEADER, SEQUENCE_HEADER, SequenceWriter, get_u32};
use nova_midi::message::{note_off_unit, note_on_unit};
use nova_plugin_api::{HostNote, InputEvent, MidiSysexEvent, OutputEvent};

/// MIDI 1.0's All Sound Off and All Notes Off controllers.
const ALL_SOUND_OFF: u8 = 120;
const ALL_NOTES_OFF: u8 = 123;

/// The bytes of the atom sequence at `data` (the `control` port), header included.
///
/// # Safety
///
/// `data` must be null or the host's atom buffer for this `run`, whose header's size is
/// the body the host wrote.
pub(crate) unsafe fn sequence_bytes<'a>(data: *mut c_void) -> Option<&'a [u8]> {
    if data.is_null() {
        return None;
    }
    let data = data.cast::<u8>().cast_const();
    // SAFETY: an atom starts with its 8-byte header.
    let header = unsafe { std::slice::from_raw_parts(data, ATOM_HEADER) };
    let size = get_u32(header, 0) as usize;
    // SAFETY: the header's size is the body that follows it.
    Some(unsafe { std::slice::from_raw_parts(data, ATOM_HEADER + size) })
}

/// A MIDI event's bytes as the core takes them, at `time` in the block.
pub(crate) fn midi_event(time: u32, bytes: &[u8]) -> Option<InputEvent<'_>> {
    match bytes {
        [0xF0, ..] => Some(InputEvent::MidiSysex(MidiSysexEvent {
            time,
            port_index: 0,
            data: bytes,
        })),
        [status, rest @ ..] if *status >= 0x80 && rest.len() <= 2 => {
            let mut data = [*status, 0, 0];
            data[1..1 + rest.len()].copy_from_slice(rest);
            Some(InputEvent::from_midi1(time, 0, data))
        }
        _ => None,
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

/// The `notify` port, open for one `run`.
pub(crate) struct Notify<'a> {
    writer: Option<SequenceWriter<'a>>,
    midi: u32,
    /// Events that didn't fit.
    pub(crate) dropped: u32,
}

impl Notify<'_> {
    /// Starts an empty sequence in the host's buffer at `data`, unless it is null or has
    /// no room for the sequence's headers.
    ///
    /// # Safety
    ///
    /// `data` must be null or the host's output atom buffer for this `run`, whose header's
    /// size is its capacity in bytes after the header.
    pub(crate) unsafe fn open(data: *mut c_void, sequence: u32, midi: u32) -> Self {
        let writer = (!data.is_null())
            .then(|| {
                let data = data.cast::<u8>();
                // SAFETY: an atom buffer starts with its 8-byte header.
                let capacity =
                    get_u32(unsafe { std::slice::from_raw_parts(data, ATOM_HEADER) }, 0) as usize;
                if capacity < SEQUENCE_HEADER - ATOM_HEADER {
                    return None;
                }
                // SAFETY: the header's size is the room after it (the contract above).
                let bytes = unsafe { std::slice::from_raw_parts_mut(data, ATOM_HEADER + capacity) };
                SequenceWriter::new(bytes, sequence)
            })
            .flatten();
        Self {
            writer,
            midi,
            dropped: 0,
        }
    }

    /// Writes an atom of type `kind` at `time`, or counts it dropped when it doesn't fit.
    pub(crate) fn push(&mut self, time: u32, kind: u32, body: &[u8]) {
        if let Some(writer) = &mut self.writer
            && !writer.push(i64::from(time), kind, body)
        {
            self.dropped += 1;
        }
    }

    /// `state:StateChanged`: an object of that class with no properties.
    pub(crate) fn state_changed(&mut self, object: u32, state_changed: u32) {
        let mut body = [0u8; 8];
        body[4..].copy_from_slice(&state_changed.to_ne_bytes());
        self.push(0, object, &body);
    }

    /// One of the plugin's output events at `time` in the host's block, when it is a note
    /// or MIDI: a note for every channel (channel -1) is one a channel, and a note off or
    /// choke for every key (key -1) is All Notes Off or All Sound Off.
    pub(crate) fn event(&mut self, time: u32, event: &OutputEvent<'_>) {
        let midi = self.midi;
        let (note, velocity, on, every_key): (HostNote, f64, bool, Option<u8>) = match event {
            OutputEvent::NoteOn(note) => (*note, note.velocity, true, None),
            OutputEvent::NoteOff(note) => (*note, note.velocity, false, Some(ALL_NOTES_OFF)),
            OutputEvent::NoteChoke(note) => (*note, 0.0, false, Some(ALL_SOUND_OFF)),
            OutputEvent::Midi(message) => {
                let length = message_length(message.data[0]);
                return self.push(time, midi, &message.data[..length]);
            }
            OutputEvent::MidiSysex(sysex) => return self.push(time, midi, sysex.data),
            _ => return,
        };
        let channels = if note.channel == -1 {
            0..=15
        } else {
            let channel = note.channel.clamp(0, 15) as u8;
            channel..=channel
        };
        for channel in channels {
            if note.key == -1 {
                if let Some(controller) = every_key {
                    self.push(time, midi, &[0xB0 | channel, controller, 0]);
                }
            } else if let Some(key) = u8::try_from(note.key).ok().filter(|key| *key <= 127) {
                let message = if on {
                    note_on_unit(channel, key, velocity)
                } else {
                    note_off_unit(channel, key, velocity)
                };
                self.push(time, midi, &message);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use nova_lv2_sys::atom::{events, put_u32};
    use nova_plugin_api::MidiEvent;

    use super::*;

    const SEQUENCE: u32 = 1;
    const MIDI: u32 = 2;

    #[test]
    fn midi_becomes_notes_and_sysex_stays_whole() {
        assert!(matches!(
            midi_event(3, &[0x91, 60, 100]),
            Some(InputEvent::NoteOn(HostNote {
                time: 3,
                channel: 1,
                key: 60,
                ..
            }))
        ));
        assert!(matches!(
            midi_event(0, &[0x90, 60, 0]),
            Some(InputEvent::NoteOff(_))
        ));
        assert!(matches!(
            midi_event(0, &[0xC2, 5]),
            Some(InputEvent::Midi(MidiEvent {
                data: [0xC2, 5, 0],
                ..
            }))
        ));
        let sysex = [0xF0, 1, 2, 0xF7];
        assert!(
            matches!(midi_event(1, &sysex), Some(InputEvent::MidiSysex(event)) if event.data.len() == 4)
        );
        assert!(midi_event(0, &[0x40]).is_none(), "a data byte alone");
        assert!(midi_event(0, &[]).is_none());
    }

    #[test]
    fn notify_writes_what_fits_and_nothing_without_room_or_a_buffer() {
        let mut words = [0u64; 8];
        let buffer = words.as_mut_ptr().cast::<c_void>();
        // SAFETY: the words are 64 bytes; the header says 56 fit after it.
        unsafe {
            put_u32(std::slice::from_raw_parts_mut(buffer.cast(), 8), 0, 56);
            let mut notify = Notify::open(buffer, SEQUENCE, MIDI);
            notify.event(
                4,
                &OutputEvent::NoteOn(HostNote {
                    time: 0,
                    note_id: -1,
                    port_index: 0,
                    channel: 2,
                    key: 64,
                    velocity: 1.0,
                }),
            );
            notify.event(
                5,
                &OutputEvent::MidiSysex(MidiSysexEvent {
                    time: 0,
                    port_index: 0,
                    data: &[0xF0; 40],
                }),
            );
            assert_eq!(notify.dropped, 1);
        }
        // SAFETY: as above.
        let bytes = unsafe { std::slice::from_raw_parts(buffer.cast::<u8>(), 64) };
        let read: Vec<_> = events(bytes, SEQUENCE).collect();
        assert_eq!(read, [(4, MIDI, &[0x92, 64, 127][..])]);
        // A capacity too small for the headers: nothing is written at all.
        words = [0; 8];
        // SAFETY: as above.
        unsafe {
            put_u32(std::slice::from_raw_parts_mut(buffer.cast(), 8), 0, 4);
            Notify::open(buffer, SEQUENCE, MIDI).state_changed(7, 8);
            Notify::open(std::ptr::null_mut(), SEQUENCE, MIDI).state_changed(7, 8);
        }
        assert_eq!(words[0] >> 32, 0, "the type was left as it was");
    }
}
