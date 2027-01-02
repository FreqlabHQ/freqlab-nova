//! Sequencer events to and from MIDI 1.0 bytes, decoded and encoded here rather than by
//! `snd_midi_event`, which keeps state between calls.

use super::ffi::*;
use nova_midi::message::fixed_length;

impl Event {
    pub(super) fn byte(&self, at: usize) -> u8 {
        self.data[at]
    }

    /// `data.control.param`.
    fn param(&self) -> u32 {
        u32::from_ne_bytes([self.data[4], self.data[5], self.data[6], self.data[7]])
    }

    /// `data.control.value`.
    fn value(&self) -> i32 {
        i32::from_ne_bytes([self.data[8], self.data[9], self.data[10], self.data[11]])
    }

    fn set_control(&mut self, channel: u8, param: u32, value: i32) {
        self.data = [0; 12];
        self.data[0] = channel;
        self.data[4..8].copy_from_slice(&param.to_ne_bytes());
        self.data[8..12].copy_from_slice(&value.to_ne_bytes());
    }

    /// `data.ext`: a variable event's bytes.
    ///
    /// # Safety
    /// The event is variable-length, as ALSA delivered it, before the next input call.
    pub(super) unsafe fn ext(&self) -> &[u8] {
        let len =
            u32::from_ne_bytes([self.data[0], self.data[1], self.data[2], self.data[3]]) as usize;
        // SAFETY: the pointer sits unaligned after the length (the union member is packed).
        let ptr =
            unsafe { std::ptr::read_unaligned(self.data.as_ptr().add(4) as *const *const u8) };
        if ptr.is_null() || len == 0 {
            return &[];
        }
        // SAFETY: the caller's: ALSA's buffer holds `len` bytes there.
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }

    pub(super) fn set_ext(&mut self, bytes: &[u8]) {
        self.flags = LENGTH_VARIABLE;
        self.data = [0; 12];
        self.data[..4].copy_from_slice(&(bytes.len() as u32).to_ne_bytes());
        // SAFETY: 8 (or 4) bytes after the length, within `data`.
        unsafe {
            std::ptr::write_unaligned(
                self.data.as_mut_ptr().add(4) as *mut *const u8,
                bytes.as_ptr(),
            );
        }
    }
}

/// Whether `words` is one or more whole Universal MIDI Packets, none cut short.
pub(super) fn whole_packets(words: &[u32]) -> bool {
    let mut at = 0;
    while at < words.len() {
        at += nova_midi::ump::MessageType::of(words[at]).words();
    }
    at == words.len() && !words.is_empty()
}

/// The MIDI 1.0 bytes of a short event (not SysEx), appended to `out`. Unknown events add
/// nothing; a 14-bit controller adds two messages, an (N)RPN four.
pub(super) fn decode(event: &Event, out: &mut Vec<u8>) {
    let channel = event.byte(0) & 0x0f;
    let seven = |value: i32| (value & 0x7f) as u8;
    match event.kind {
        kind::NOTEON | kind::NOTEOFF | kind::KEYPRESS => {
            let status = match event.kind {
                kind::NOTEON => 0x90,
                kind::NOTEOFF => 0x80,
                _ => 0xa0,
            };
            out.extend([status | channel, event.byte(1) & 0x7f, event.byte(2) & 0x7f]);
        }
        kind::CONTROLLER => {
            out.extend([
                0xb0 | channel,
                (event.param() & 0x7f) as u8,
                seven(event.value()),
            ]);
        }
        kind::PGMCHANGE => out.extend([0xc0 | channel, seven(event.value())]),
        kind::CHANPRESS => out.extend([0xd0 | channel, seven(event.value())]),
        kind::PITCHBEND => {
            let bend = (event.value() + 8192).clamp(0, 16383);
            out.extend([0xe0 | channel, seven(bend), seven(bend >> 7)]);
        }
        kind::CONTROL14 => {
            let (param, value) = (event.param() as u8 & 0x7f, event.value());
            if param < 32 {
                out.extend([0xb0 | channel, param, seven(value >> 7)]);
                out.extend([0xb0 | channel, param + 32, seven(value)]);
            } else {
                out.extend([0xb0 | channel, param, seven(value)]);
            }
        }
        kind::NONREGPARAM | kind::REGPARAM => {
            let (msb, lsb) = if event.kind == kind::NONREGPARAM {
                (99, 98)
            } else {
                (101, 100)
            };
            let (param, value) = (event.param() as i32, event.value());
            let status = 0xb0 | channel;
            out.extend([status, msb, seven(param >> 7), status, lsb, seven(param)]);
            out.extend([status, 6, seven(value >> 7), status, 38, seven(value)]);
        }
        kind::SONGPOS => out.extend([0xf2, seven(event.value()), seven(event.value() >> 7)]),
        kind::SONGSEL => out.extend([0xf3, seven(event.value())]),
        kind::QFRAME => out.extend([0xf1, seven(event.value())]),
        kind::TUNE_REQUEST => out.push(0xf6),
        kind::CLOCK => out.push(0xf8),
        kind::START => out.push(0xfa),
        kind::CONTINUE => out.push(0xfb),
        kind::STOP => out.push(0xfc),
        kind::SENSING => out.push(0xfe),
        kind::RESET => out.push(0xff),
        _ => {}
    }
}

/// The event for one complete short MIDI 1.0 message (not SysEx), addressed later.
pub(super) fn encode(bytes: &[u8]) -> Option<Event> {
    let status = *bytes.first()?;
    if bytes.len() < fixed_length(status)? {
        return None;
    }
    let data = |at: usize| i32::from(bytes[at] & 0x7f);
    let channel = status & 0x0f;
    let mut event = Event::default();
    match status & 0xf0 {
        0x80 | 0x90 | 0xa0 => {
            event.kind = match status & 0xf0 {
                0x80 => kind::NOTEOFF,
                0x90 => kind::NOTEON,
                _ => kind::KEYPRESS,
            };
            event.data[0] = channel;
            event.data[1] = bytes[1] & 0x7f;
            event.data[2] = bytes[2] & 0x7f;
            return Some(event);
        }
        0xb0 => {
            event.kind = kind::CONTROLLER;
            event.set_control(channel, data(1) as u32, data(2));
            return Some(event);
        }
        0xc0 | 0xd0 => {
            event.kind = if status & 0xf0 == 0xc0 {
                kind::PGMCHANGE
            } else {
                kind::CHANPRESS
            };
            event.set_control(channel, 0, data(1));
            return Some(event);
        }
        0xe0 => {
            event.kind = kind::PITCHBEND;
            event.set_control(channel, 0, (data(1) | (data(2) << 7)) - 8192);
            return Some(event);
        }
        _ => {}
    }
    let (kind, value) = match status {
        0xf1 => (kind::QFRAME, data(1)),
        0xf2 => (kind::SONGPOS, data(1) | (data(2) << 7)),
        0xf3 => (kind::SONGSEL, data(1)),
        0xf6 => (kind::TUNE_REQUEST, 0),
        0xf8 => (kind::CLOCK, 0),
        0xfa => (kind::START, 0),
        0xfb => (kind::CONTINUE, 0),
        0xfc => (kind::STOP, 0),
        0xfe => (kind::SENSING, 0),
        0xff => (kind::RESET, 0),
        _ => return None,
    };
    event.kind = kind;
    event.set_control(0, 0, value);
    Some(event)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decoded(event: &Event) -> Vec<u8> {
        let mut bytes = Vec::new();
        decode(event, &mut bytes);
        bytes
    }

    #[test]
    fn short_messages_round_trip_through_events() {
        let messages: [&[u8]; 16] = [
            &[0x93, 60, 100],
            &[0x80, 61, 0],
            &[0xa2, 62, 30],
            &[0xb1, 7, 127],
            &[0xc4, 12],
            &[0xd5, 99],
            &[0xe0, 0x00, 0x40],
            &[0xef, 0x7f, 0x7f],
            &[0xe0, 0, 0],
            &[0xf1, 0x35],
            &[0xf2, 0x10, 0x22],
            &[0xf3, 5],
            &[0xf6],
            &[0xf8],
            &[0xfa],
            &[0xff],
        ];
        for message in messages {
            let event = encode(message).unwrap_or_else(|| panic!("{message:02x?} didn't encode"));
            assert_eq!(decoded(&event), message, "{message:02x?}");
        }
    }

    #[test]
    fn only_whole_packets_are_sent() {
        assert!(whole_packets(&[0x2090_3c40]));
        assert!(whole_packets(&[0x4090_3c00, 0xffff_0000, 0x2080_3c00]));
        assert!(!whole_packets(&[0x4090_3c00]));
        assert!(!whole_packets(&[]));
    }

    #[test]
    fn pitch_bend_is_signed_around_the_centre() {
        let event = encode(&[0xe0, 0x00, 0x40]).unwrap();
        assert_eq!((event.kind, event.value()), (kind::PITCHBEND, 0));
        assert_eq!(encode(&[0xe0, 0, 0]).unwrap().value(), -8192);
        assert_eq!(encode(&[0xe0, 0x7f, 0x7f]).unwrap().value(), 8191);
    }

    #[test]
    fn fourteen_bit_controllers_and_rpns_decode_to_their_messages() {
        let mut event = Event {
            kind: kind::CONTROL14,
            ..Event::default()
        };
        event.set_control(2, 1, 0x2001);
        assert_eq!(decoded(&event), [0xb2, 1, 0x40, 0xb2, 33, 0x01]);
        event.set_control(2, 64, 127);
        assert_eq!(decoded(&event), [0xb2, 64, 127]);

        event.kind = kind::REGPARAM;
        event.set_control(0, 0, 2 << 7);
        assert_eq!(
            decoded(&event),
            [0xb0, 101, 0, 0xb0, 100, 0, 0xb0, 6, 2, 0xb0, 38, 0]
        );
        event.kind = kind::NONREGPARAM;
        event.set_control(15, (3 << 7) | 4, 5);
        assert_eq!(
            decoded(&event),
            [0xbf, 99, 3, 0xbf, 98, 4, 0xbf, 6, 0, 0xbf, 38, 5]
        );
    }

    #[test]
    fn incomplete_and_unknown_messages_do_not_encode() {
        assert!(encode(&[]).is_none());
        assert!(encode(&[0x90, 60]).is_none());
        assert!(encode(&[0xf4]).is_none());
        assert!(encode(&[0x40, 1, 2]).is_none());
        assert!(
            decoded(&Event {
                kind: 99,
                ..Event::default()
            })
            .is_empty()
        );
    }

    #[test]
    fn variable_events_carry_their_bytes() {
        let sysex = [0xf0, 0x7e, 0x7f, 0x06, 0x01, 0xf7];
        let mut event = Event {
            kind: kind::SYSEX,
            ..Event::default()
        };
        event.set_ext(&sysex);
        assert_eq!(event.flags, LENGTH_VARIABLE);
        // SAFETY: the bytes it points at are alive.
        assert_eq!(unsafe { event.ext() }, sysex);
    }
}
