//! The notes a plugin holds: notes started and not yet released, tracked on the audio
//! thread as its events go in, so that they can be released rather than left sounding for
//! good: when a slot stops hearing one of its sources (the chain rewired), and when a
//! chain's plugin is swapped out, unloaded or bypassed (see `slot::notes`). Where a note
//! came from isn't tracked: every held note is released, a note still held through a
//! source the slot keeps included (it sounds again at its next note-on).
//!
//! Notes are tracked by port (the first four), channel and key, as note events or as raw
//! MIDI, and released the way they were started. Nothing allocates.

use nova_graph::{Event, EventBuffer, EventKind, NoteTarget};

/// Note ports tracked; notes on others aren't (a plugin with more is rare).
const PORTS: usize = 4;
const KEYS: usize = PORTS * 16 * 128;
const WORDS: usize = KEYS / 64;

/// Which notes are held, as note events and as raw MIDI.
pub(crate) struct Held {
    notes: [u64; WORDS],
    midi: [u64; WORDS],
}

impl Held {
    pub(crate) const fn new() -> Self {
        Self {
            notes: [0; WORDS],
            midi: [0; WORDS],
        }
    }

    /// Notes what `event` starts or ends.
    pub(crate) fn follow(&mut self, event: &Event) {
        match event.kind {
            EventKind::NoteOn { note, velocity } => {
                if let Some(at) = index(note.port, note.channel, note.key) {
                    set(&mut self.notes, at, velocity > 0.0);
                }
            }
            EventKind::NoteOff { note, .. } | EventKind::NoteChoke { note } => {
                self.release_matching(note);
            }
            EventKind::Midi { port, data } => {
                let channel = i16::from(data[0] & 0x0f);
                let key = i16::from(data[1] & 0x7f);
                let Ok(port) = i16::try_from(port) else {
                    return;
                };
                match data[0] & 0xf0 {
                    0x90 if data[2] > 0 => {
                        if let Some(at) = index(port, channel, key) {
                            set(&mut self.midi, at, true);
                        }
                    }
                    0x80 | 0x90 => {
                        if let Some(at) = index(port, channel, key) {
                            set(&mut self.midi, at, false);
                        }
                    }
                    // All notes off, all sound off.
                    0xb0 if matches!(data[1], 120 | 123) => {
                        for key in 0..128 {
                            if let Some(at) = index(port, channel, key) {
                                set(&mut self.midi, at, false);
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// A note-off, or a choke, may name several notes (`-1` in a field is any). One that
    /// names a note by its ID alone (no key) isn't matched: its key isn't known here, and
    /// the note stays held until released by key.
    fn release_matching(&mut self, note: NoteTarget) {
        if note.key == -1 && note.note_id >= 0 {
            return;
        }
        let ports = range(note.port, PORTS);
        let channels = range(note.channel, 16);
        let keys = range(note.key, 128);
        for port in ports {
            for channel in channels.clone() {
                for key in keys.clone() {
                    if let Some(at) = index(port, channel, key) {
                        set(&mut self.notes, at, false);
                    }
                }
            }
        }
    }

    /// Writes a release for every held note into `out` at time 0, and forgets them all.
    /// Returns how many were released.
    pub(crate) fn release_all(&mut self, out: &mut EventBuffer) -> usize {
        let mut released = 0;
        for (word, bits) in self.notes.iter_mut().enumerate() {
            while *bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                *bits &= *bits - 1;
                let (port, channel, key) = place(word * 64 + bit);
                out.push(Event {
                    time: 0,
                    kind: EventKind::NoteOff {
                        note: NoteTarget {
                            port,
                            channel,
                            key,
                            note_id: -1,
                        },
                        velocity: 0.0,
                    },
                });
                released += 1;
            }
        }
        for (word, bits) in self.midi.iter_mut().enumerate() {
            while *bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                *bits &= *bits - 1;
                let (port, channel, key) = place(word * 64 + bit);
                out.push(Event {
                    time: 0,
                    kind: EventKind::Midi {
                        port: port as u16,
                        data: [0x80 | channel as u8, key as u8, 0],
                    },
                });
                released += 1;
            }
        }
        released
    }
}

/// The indexes a field covers: all of them for `-1`, else the one (none if out of range).
fn range(field: i16, count: usize) -> std::ops::Range<i16> {
    match field {
        -1 => 0..count as i16,
        field if field >= 0 && (field as usize) < count => field..field + 1,
        _ => 0..0,
    }
}

fn index(port: i16, channel: i16, key: i16) -> Option<usize> {
    let port = usize::try_from(port).ok().filter(|port| *port < PORTS)?;
    let channel = usize::try_from(channel)
        .ok()
        .filter(|channel| *channel < 16)?;
    let key = usize::try_from(key).ok().filter(|key| *key < 128)?;
    Some((port * 16 + channel) * 128 + key)
}

fn place(at: usize) -> (i16, i16, i16) {
    let key = at % 128;
    let channel = (at / 128) % 16;
    let port = at / (128 * 16);
    (port as i16, channel as i16, key as i16)
}

fn set(bits: &mut [u64; WORDS], at: usize, on: bool) {
    let (word, bit) = (at / 64, at % 64);
    if on {
        bits[word] |= 1 << bit;
    } else {
        bits[word] &= !(1 << bit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(port: i16, channel: i16, key: i16) -> Event {
        Event {
            time: 0,
            kind: EventKind::NoteOn {
                note: NoteTarget {
                    port,
                    channel,
                    key,
                    note_id: 7,
                },
                velocity: 0.8,
            },
        }
    }

    #[test]
    fn notes_still_held_are_released_as_they_were_started() {
        let mut held = Held::new();
        held.follow(&on(0, 0, 60));
        held.follow(&on(1, 3, 64));
        held.follow(&on(0, 0, 67));
        held.follow(&Event {
            time: 0,
            kind: EventKind::Midi {
                port: 0,
                data: [0x92, 48, 100],
            },
        });
        // Released: 67 by a note-off, nothing else by a choke of another key.
        held.follow(&Event {
            time: 0,
            kind: EventKind::NoteOff {
                note: NoteTarget::key(67),
                velocity: 0.0,
            },
        });
        let mut out = EventBuffer::with_capacity(64, 0);
        assert_eq!(held.release_all(&mut out), 3);
        let kinds: Vec<EventKind> = out.iter().map(|event| event.kind).collect();
        assert!(kinds.contains(&EventKind::NoteOff {
            note: NoteTarget {
                port: 1,
                channel: 3,
                key: 64,
                note_id: -1
            },
            velocity: 0.0
        }));
        assert!(kinds.contains(&EventKind::Midi {
            port: 0,
            data: [0x82, 48, 0]
        }));
        let mut again = EventBuffer::with_capacity(64, 0);
        assert_eq!(held.release_all(&mut again), 0, "forgotten once released");
    }

    #[test]
    fn a_wildcard_release_and_all_notes_off_forget_every_matching_note() {
        let mut held = Held::new();
        held.follow(&on(0, 0, 60));
        held.follow(&on(0, 5, 61));
        held.follow(&Event {
            time: 0,
            kind: EventKind::NoteChoke {
                note: NoteTarget::ALL,
            },
        });
        held.follow(&Event {
            time: 0,
            kind: EventKind::Midi {
                port: 0,
                data: [0x90, 40, 100],
            },
        });
        held.follow(&Event {
            time: 0,
            kind: EventKind::Midi {
                port: 0,
                data: [0xb0, 123, 0],
            },
        });
        let mut out = EventBuffer::with_capacity(64, 0);
        assert_eq!(held.release_all(&mut out), 0);
    }
}
