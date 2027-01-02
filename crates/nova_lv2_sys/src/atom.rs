//! Atom sequences and objects: how LV2 plugins take and send events in time with a block.
//!
//! A sequence is an atom header (`size`, `type`), a body header (`unit`, `pad`), then
//! events: a frame time (64 bits), an atom header and its bytes, each padded to 8 bytes.
//! The host fills an input sequence before `run`; for an output it sets the capacity in
//! the header (`size`, with any type), and the plugin writes its events over it.
//!
//! An object body is its subject (an ID, 0 for none) and its class, then properties: a key
//! and a context (32 bits each), then an atom (header and bytes), padded to 8 bytes.
//!
//! Everything here works in place on byte buffers and never allocates.

/// Bytes of the atom header and the sequence body header before the first event.
pub const SEQUENCE_HEADER: usize = 16;
/// An event's frame time and atom header, before its bytes.
pub const EVENT_HEADER: usize = 16;
/// An atom's header: its body's size and its type.
pub const ATOM_HEADER: usize = 8;
/// An object body's subject and class, before its properties.
pub const OBJECT_HEADER: usize = 8;
/// A property's key and context, then its value's atom header.
pub const PROPERTY_HEADER: usize = 16;

/// Writes a 32-bit word in native order. `bytes` must hold `at + 4`.
pub fn put_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_ne_bytes());
}

/// Reads a 32-bit word in native order. `bytes` must hold `at + 4`.
pub fn get_u32(bytes: &[u8], at: usize) -> u32 {
    let mut word = [0; 4];
    word.copy_from_slice(&bytes[at..at + 4]);
    u32::from_ne_bytes(word)
}

/// The class of an object body (its second word), if it is long enough to have one.
pub fn object_class(body: &[u8]) -> Option<u32> {
    (body.len() >= OBJECT_HEADER).then(|| get_u32(body, 4))
}

/// Writes events into a sequence buffer, in time order. What doesn't fit is refused.
#[derive(Debug)]
pub struct SequenceWriter<'a> {
    bytes: &'a mut [u8],
    at: usize,
}

impl<'a> SequenceWriter<'a> {
    /// Starts an empty sequence of type `sequence` (the mapped `atom:Sequence`) in `bytes`,
    /// which is the whole buffer, headers included. `None` when it can't hold even the
    /// headers: the buffer is then left alone.
    pub fn new(bytes: &'a mut [u8], sequence: u32) -> Option<Self> {
        if bytes.len() < SEQUENCE_HEADER {
            return None;
        }
        put_u32(bytes, 0, 8);
        put_u32(bytes, 4, sequence);
        put_u32(bytes, 8, 0);
        put_u32(bytes, 12, 0);
        Some(Self {
            bytes,
            at: SEQUENCE_HEADER,
        })
    }

    /// Adds one event (an atom of type `kind` with `body`) at frame `time`, and updates the
    /// sequence's size. False when it doesn't fit.
    pub fn push(&mut self, time: i64, kind: u32, body: &[u8]) -> bool {
        let size = EVENT_HEADER + body.len();
        let Some(next) = self.at.checked_add(size.next_multiple_of(8)) else {
            return false;
        };
        let Ok(length) = u32::try_from(body.len()) else {
            return false;
        };
        if next > self.bytes.len() {
            return false;
        }
        let at = self.at;
        self.bytes[at..at + 8].copy_from_slice(&time.to_ne_bytes());
        put_u32(self.bytes, at + 8, length);
        put_u32(self.bytes, at + 12, kind);
        self.bytes[at + EVENT_HEADER..at + size].copy_from_slice(body);
        self.bytes[at + size..next].fill(0);
        self.at = next;
        put_u32(self.bytes, 0, (next - ATOM_HEADER) as u32);
        true
    }

    /// Bytes still free for events, headers included.
    pub fn remaining(&self) -> usize {
        self.bytes.len() - self.at
    }
}

/// Readies an output buffer for a plugin: its whole length, less the atom header, is the
/// capacity, with `chunk` (the mapped `atom:Chunk`) as the type. A buffer too short for the
/// header is left alone.
pub fn prepare_output(bytes: &mut [u8], chunk: u32) {
    if bytes.len() < ATOM_HEADER {
        return;
    }
    let capacity = u32::try_from(bytes.len() - ATOM_HEADER).unwrap_or(u32::MAX);
    put_u32(bytes, 0, capacity);
    put_u32(bytes, 4, chunk);
}

/// The events of the sequence in `bytes`, if it is one (its type is `sequence`): each
/// event's frame time, atom type and body, in order. An event that runs past the buffer,
/// or past the sequence's own size, ends the list.
pub fn events(bytes: &[u8], sequence: u32) -> Events<'_> {
    let end = if bytes.len() >= SEQUENCE_HEADER && get_u32(bytes, 4) == sequence {
        (ATOM_HEADER + get_u32(bytes, 0) as usize).min(bytes.len())
    } else {
        0
    };
    Events {
        bytes,
        at: SEQUENCE_HEADER,
        end,
    }
}

/// The events of a sequence ([`events`]).
#[derive(Debug, Clone)]
pub struct Events<'a> {
    bytes: &'a [u8],
    at: usize,
    end: usize,
}

impl<'a> Iterator for Events<'a> {
    type Item = (i64, u32, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let at = self.at;
        if at + EVENT_HEADER > self.end {
            return None;
        }
        let mut time = [0; 8];
        time.copy_from_slice(&self.bytes[at..at + 8]);
        let size = get_u32(self.bytes, at + 8) as usize;
        let kind = get_u32(self.bytes, at + 12);
        let body_end = (at + EVENT_HEADER).checked_add(size)?;
        if body_end > self.end {
            self.at = self.end;
            return None;
        }
        self.at = (at + EVENT_HEADER + size).next_multiple_of(8);
        Some((
            i64::from_ne_bytes(time),
            kind,
            &self.bytes[at + EVENT_HEADER..body_end],
        ))
    }
}

/// The properties of an object body: each key, value type and value bytes, in order. A
/// property that runs past the body ends the list.
pub fn properties(body: &[u8]) -> Properties<'_> {
    Properties {
        body,
        at: OBJECT_HEADER,
    }
}

/// The properties of an object ([`properties`]).
#[derive(Debug, Clone)]
pub struct Properties<'a> {
    body: &'a [u8],
    at: usize,
}

impl<'a> Iterator for Properties<'a> {
    type Item = (u32, u32, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let at = self.at;
        if at + PROPERTY_HEADER > self.body.len() {
            return None;
        }
        let key = get_u32(self.body, at);
        let size = get_u32(self.body, at + 8) as usize;
        let kind = get_u32(self.body, at + 12);
        let end = (at + PROPERTY_HEADER).checked_add(size)?;
        if end > self.body.len() {
            self.at = self.body.len();
            return None;
        }
        self.at = end.next_multiple_of(8);
        Some((key, kind, &self.body[at + PROPERTY_HEADER..end]))
    }
}

/// Appends a property (its key, no context, an atom of type `kind`) to an object body,
/// padded to 8 bytes. Allocates only beyond `body`'s capacity.
pub fn push_property(body: &mut Vec<u8>, key: u32, kind: u32, value: &[u8]) {
    body.extend_from_slice(&key.to_ne_bytes());
    body.extend_from_slice(&0_u32.to_ne_bytes());
    body.extend_from_slice(&(value.len() as u32).to_ne_bytes());
    body.extend_from_slice(&kind.to_ne_bytes());
    body.extend_from_slice(value);
    body.resize(body.len().next_multiple_of(8), 0);
}

/// Starts an object body: no subject, then its class.
pub fn start_object(body: &mut Vec<u8>, class: u32) {
    body.extend_from_slice(&0_u32.to_ne_bytes());
    body.extend_from_slice(&class.to_ne_bytes());
}

/// The numeric atom types, mapped, for reading a number whatever type it was sent as.
#[derive(Debug, Clone, Copy)]
pub struct NumberTypes {
    /// `atom:Int`.
    pub int: u32,
    /// `atom:Long`.
    pub long: u32,
    /// `atom:Float`.
    pub float: u32,
    /// `atom:Double`.
    pub double: u32,
    /// `atom:Bool`.
    pub boolean: u32,
}

impl NumberTypes {
    /// `value` as a number, if `kind` is a numeric type and the bytes are that wide.
    pub fn read(&self, kind: u32, value: &[u8]) -> Option<f64> {
        let bytes = |width: usize| value.get(..width);
        if kind == self.int || kind == self.boolean {
            let word: [u8; 4] = bytes(4)?.try_into().ok()?;
            Some(f64::from(i32::from_ne_bytes(word)))
        } else if kind == self.long {
            let word: [u8; 8] = bytes(8)?.try_into().ok()?;
            Some(i64::from_ne_bytes(word) as f64)
        } else if kind == self.float {
            let word: [u8; 4] = bytes(4)?.try_into().ok()?;
            Some(f64::from(f32::from_ne_bytes(word)))
        } else if kind == self.double {
            let word: [u8; 8] = bytes(8)?.try_into().ok()?;
            Some(f64::from_ne_bytes(word))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEQUENCE: u32 = 1;
    const CHUNK: u32 = 2;
    const MIDI: u32 = 3;

    #[test]
    fn events_written_read_back_in_order_and_what_doesnt_fit_is_refused() {
        let mut buffer = [0u8; SEQUENCE_HEADER + 2 * 24];
        let mut writer = SequenceWriter::new(&mut buffer, SEQUENCE).unwrap();
        assert!(writer.push(3, MIDI, &[0x90, 60, 100]));
        assert!(writer.push(7, MIDI, &[0xF0, 1, 2, 3, 4, 5, 0xF7]));
        assert!(!writer.push(9, MIDI, &[0x80, 60, 0]), "full");
        let read: Vec<_> = events(&buffer, SEQUENCE).collect();
        assert_eq!(read.len(), 2);
        assert_eq!(read[0], (3, MIDI, &[0x90, 60, 100][..]));
        assert_eq!(read[1].2.len(), 7);
    }

    #[test]
    fn an_output_the_plugin_left_alone_or_broke_reads_as_nothing() {
        let mut buffer = [0u8; 64];
        prepare_output(&mut buffer, CHUNK);
        assert_eq!(get_u32(&buffer, 0), 56);
        assert_eq!(events(&buffer, SEQUENCE).count(), 0);
        // A size claiming more than the buffer holds is cut to the buffer.
        let mut writer = SequenceWriter::new(&mut buffer, SEQUENCE).unwrap();
        writer.push(0, MIDI, &[1, 2, 3]);
        put_u32(&mut buffer, 0, u32::MAX);
        put_u32(&mut buffer, SEQUENCE_HEADER + 8, 1000);
        assert_eq!(events(&buffer, SEQUENCE).count(), 0);
        assert!(SequenceWriter::new(&mut [0u8; 8], SEQUENCE).is_none());
    }

    #[test]
    fn object_properties_and_numbers_of_any_type_are_read() {
        let types = NumberTypes {
            int: 10,
            long: 11,
            float: 12,
            double: 13,
            boolean: 14,
        };
        let mut body = Vec::new();
        start_object(&mut body, 99);
        push_property(&mut body, 1, types.int, &4_i32.to_ne_bytes());
        push_property(&mut body, 2, types.float, &1.5_f32.to_ne_bytes());
        push_property(&mut body, 3, types.long, &(-7_i64).to_ne_bytes());
        push_property(&mut body, 4, types.double, &0.25_f64.to_ne_bytes());
        push_property(&mut body, 5, 77, &[1, 2, 3]);
        assert_eq!(object_class(&body), Some(99));
        let read: Vec<_> = properties(&body)
            .map(|(key, kind, value)| (key, types.read(kind, value)))
            .collect();
        assert_eq!(
            read,
            [
                (1, Some(4.0)),
                (2, Some(1.5)),
                (3, Some(-7.0)),
                (4, Some(0.25)),
                (5, None)
            ]
        );
        // Cut short: the last property is dropped, not read past the end.
        assert_eq!(properties(&body[..body.len() - 6]).count(), 4);
    }
}
