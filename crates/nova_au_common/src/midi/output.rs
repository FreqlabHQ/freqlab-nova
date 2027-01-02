//! The plugin's notes and MIDI as the lists AU hosts take: a `MIDIPacketList` of MIDI 1.0
//! bytes, and a `MIDIEventList` in the protocol the host asked for (`HostMIDIProtocol`):
//! MIDI 2.0 packets at full resolution for a host that takes them, with note expressions
//! as per-note controllers, or MIDI 1.0 packets.

use nova_midi::message::{fixed_length, is_channel_message, note_off_unit, note_on_unit};
use nova_midi::ump::{self, midi2};
use nova_plugin_api::{NoteExpression, NoteExpressionEvent, OutputEvent};

use super::ump_words;
use crate::sys::{
    MIDIEventList, MIDIEventListAdd, MIDIEventListInit, MIDIEventPacket, MIDIPacket,
    MIDIPacketList, MIDIPacketListAdd, MIDIPacketListInit, MIDIProtocolID,
};

/// Bytes of each packet list a MIDI output keeps per block.
pub(super) const PACKET_LIST_BYTES: usize = 2048;

/// The pitch-bend range a channel's bend spans (semitones), as MIDI 1.0 assumes before
/// a controller sets one.
const CHANNEL_BEND_RANGE: f64 = 2.0;

/// The per-note pitch-bend range MIDI 2.0 assumes before a controller sets one
/// (semitones), which the plugin core reads incoming per-note bends with.
const PER_NOTE_BEND_RANGE: f64 = 48.0;

/// The controller (registered per-note controller in MIDI 2.0, control change in MIDI
/// 1.0) each expression other than tuning and pressure goes out as: volume, pan,
/// expression, brightness (sound controller 5) and vibrato depth (sound controller 8).
fn expression_controller(expression: NoteExpression) -> Option<u8> {
    match expression {
        NoteExpression::Volume => Some(7),
        NoteExpression::Pan => Some(10),
        NoteExpression::Expression => Some(11),
        NoteExpression::Brightness => Some(74),
        NoteExpression::Vibrato => Some(77),
        _ => None,
    }
}

/// A 0..=1 value as MIDI 2.0's 32 bits. A volume above unity goes out as the maximum,
/// the value a MIDI 2.0 volume controller is read back as.
fn unit_to_32bit(value: f64) -> u32 {
    (value.clamp(0.0, 1.0) * f64::from(u32::MAX)).round() as u32
}

/// An expression's channel: 0 when the plugin names none.
fn expression_channel(event: &NoteExpressionEvent) -> u8 {
    u8::try_from(event.channel).map_or(0, |channel| channel & 0x0f)
}

/// A note expression as MIDI 1.0, on the note's channel (as MPE carries per-note
/// expression): pressure as poly or channel pressure, tuning as pitch bend over ±2
/// semitones, the rest as their controllers.
fn expression_to_midi1(event: &NoteExpressionEvent) -> Option<[u8; 3]> {
    let channel = expression_channel(event);
    let seven_bit = nova_midi::message::unit_to_7bit;
    match event.expression {
        NoteExpression::Pressure => Some(if event.key >= 0 {
            [
                0xa0 | channel,
                (event.key & 0x7f) as u8,
                seven_bit(event.value),
            ]
        } else {
            [0xd0 | channel, seven_bit(event.value), 0]
        }),
        NoteExpression::Tuning => {
            let normalized = (event.value / CHANNEL_BEND_RANGE).clamp(-1.0, 1.0);
            let bend = (((normalized + 1.0) * 8192.0) as u32).min(16383);
            Some([
                0xe0 | channel,
                (bend & 0x7f) as u8,
                ((bend >> 7) & 0x7f) as u8,
            ])
        }
        expression => {
            let controller = expression_controller(expression)?;
            Some([0xb0 | channel, controller, seven_bit(event.value)])
        }
    }
}

/// A note expression as MIDI 2.0: a note's own as a per-note message (poly pressure,
/// per-note pitch bend over ±48 semitones, a registered per-note controller), one for
/// every note as the channel's (channel pressure, pitch bend over ±2 semitones, a
/// 32-bit control change).
fn expression_to_midi2(event: &NoteExpressionEvent) -> Option<[u32; 2]> {
    let channel = expression_channel(event);
    let key = u8::try_from(event.key).ok().map(|key| key & 0x7f);
    let value = event.value;
    Some(match (event.expression, key) {
        (NoteExpression::Pressure, Some(key)) => {
            midi2::poly_pressure(0, channel, key, unit_to_32bit(value))
        }
        (NoteExpression::Pressure, None) => {
            midi2::channel_pressure(0, channel, unit_to_32bit(value))
        }
        (NoteExpression::Tuning, Some(key)) => midi2::per_note_pitch_bend(
            0,
            channel,
            key,
            midi2::bend_value(value / PER_NOTE_BEND_RANGE),
        ),
        (NoteExpression::Tuning, None) => {
            midi2::pitch_bend(0, channel, midi2::bend_value(value / CHANNEL_BEND_RANGE))
        }
        (expression, Some(key)) => midi2::registered_per_note_controller(
            0,
            channel,
            key,
            expression_controller(expression)?,
            unit_to_32bit(value),
        ),
        (expression, None) => midi2::control_change(
            0,
            channel,
            expression_controller(expression)?,
            unit_to_32bit(value),
        ),
    })
}

/// A note velocity (0..=1) as MIDI 2.0's 16 bits.
fn velocity_16bit(velocity: f64) -> u16 {
    (velocity.clamp(0.0, 1.0) * f64::from(u16::MAX)).round() as u16
}

/// One note output port's MIDI for a block, as a `MIDIPacketList` of MIDI 1.0 bytes and
/// as a `MIDIEventList` of the host's protocol, each event at its sample offset. A message
/// a list has no room for is left out of that list and counted
/// ([`take_dropped`](Self::take_dropped)); later, shorter messages still go in. A message
/// with no form in one list's protocol (a per-note controller in MIDI 1.0) goes in the
/// other alone.
pub struct MidiOutput {
    packets: Box<[u64; PACKET_LIST_BYTES / 8]>,
    events: Box<[u64; PACKET_LIST_BYTES / 8]>,
    current_packet: *mut MIDIPacket,
    current_event: *mut MIDIEventPacket,
    /// The event list is MIDI 2.0.
    midi2: bool,
    count: u32,
    dropped: u32,
}

// SAFETY: the cursors point into the output's own boxed storage, which moves with it.
unsafe impl Send for MidiOutput {}

impl std::fmt::Debug for MidiOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MidiOutput")
            .field("midi2", &self.midi2)
            .field("count", &self.count)
            .field("dropped", &self.dropped)
            .finish_non_exhaustive()
    }
}

impl Default for MidiOutput {
    fn default() -> Self {
        Self::new(false)
    }
}

impl MidiOutput {
    /// Both lists, empty; the event list is MIDI 2.0 when `midi2` (the host asked for
    /// it), MIDI 1.0 otherwise. Allocates; make it off the render thread.
    pub fn new(midi2: bool) -> Self {
        let mut output = Self {
            packets: Box::new([0; PACKET_LIST_BYTES / 8]),
            events: Box::new([0; PACKET_LIST_BYTES / 8]),
            current_packet: std::ptr::null_mut(),
            current_event: std::ptr::null_mut(),
            midi2,
            count: 0,
            dropped: 0,
        };
        output.clear();
        output
    }

    /// The block's `MIDIPacketList`, valid until the next add or [`clear`](Self::clear).
    pub fn packet_list(&self) -> *const MIDIPacketList {
        self.packets.as_ptr().cast()
    }

    /// The block's `MIDIEventList`, valid until the next add or [`clear`](Self::clear).
    pub fn event_list(&self) -> *const MIDIEventList {
        self.events.as_ptr().cast()
    }

    /// Whether either list holds a message.
    pub fn has_events(&self) -> bool {
        self.count > 0
    }

    /// Messages a list had no room for since the last call. `[realtime-safe]`
    pub fn take_dropped(&mut self) -> u32 {
        std::mem::take(&mut self.dropped)
    }

    /// Empties both lists for the next block; the dropped count is kept. `[realtime-safe]`
    pub fn clear(&mut self) {
        let protocol = if self.midi2 {
            MIDIProtocolID::Protocol_2_0
        } else {
            MIDIProtocolID::Protocol_1_0
        };
        // SAFETY: each list is initialised in its own boxed storage, which is larger than
        // an empty list.
        unsafe {
            self.current_packet = MIDIPacketListInit(self.packets.as_mut_ptr().cast());
            self.current_event = MIDIEventListInit(self.events.as_mut_ptr().cast(), protocol);
        }
        self.count = 0;
    }

    /// Adds `bytes` to the packet list; false when it has no room.
    fn add_packet(&mut self, bytes: &[u8], time: u32) -> bool {
        // SAFETY: the list and its cursor are in our own storage of `PACKET_LIST_BYTES`,
        // the size given; CoreMIDI answers null and leaves the list as it was when the
        // message doesn't fit, and the cursor is kept only when it isn't null.
        let next = unsafe {
            MIDIPacketListAdd(
                self.packets.as_mut_ptr().cast(),
                PACKET_LIST_BYTES,
                self.current_packet,
                u64::from(time),
                bytes.len(),
                bytes.as_ptr(),
            )
        };
        if next.is_null() {
            return false;
        }
        self.current_packet = next;
        true
    }

    /// Adds one Universal MIDI Packet to the event list; false when it has no room.
    fn add_words(&mut self, words: &[u32], time: u32) -> bool {
        // SAFETY: as in `add_packet`, for the event list.
        let next = unsafe {
            MIDIEventListAdd(
                self.events.as_mut_ptr().cast(),
                PACKET_LIST_BYTES,
                self.current_event,
                u64::from(time),
                words.len(),
                words.as_ptr(),
            )
        };
        if next.is_null() {
            return false;
        }
        self.current_event = next;
        true
    }

    /// Counts a message by which lists took it: `None` for a list it has no form in.
    fn count(&mut self, in_packets: Option<bool>, in_events: Option<bool>) {
        if in_packets == Some(true) || in_events == Some(true) {
            self.count += 1;
        }
        if in_packets == Some(false) || in_events == Some(false) {
            self.dropped = self.dropped.saturating_add(1);
        }
    }

    /// A message with its MIDI 1.0 bytes (if it has them) and its packet in the event
    /// list's protocol (if it has one). `[realtime-safe]`
    fn add(&mut self, bytes: Option<&[u8]>, words: Option<&[u32]>, time: u32) {
        let in_packets = bytes.map(|bytes| self.add_packet(bytes, time));
        let in_events = words.map(|words| self.add_words(words, time));
        self.count(in_packets, in_events);
    }

    /// A MIDI 1.0 channel or system message (its length by its status). `[realtime-safe]`
    fn add_midi(&mut self, data: [u8; 3], time: u32) {
        let Some(length) = fixed_length(data[0]) else {
            return;
        };
        let mut data = data;
        data[length..].fill(0);
        let words = self.midi1_packet(data);
        self.add(Some(&data[..length]), Some(&words.0[..words.1]), time);
    }

    /// A MIDI 1.0 message as a packet of the event list's protocol, and its length in
    /// words: a channel message as MIDI 2.0 (values scaled up) or MIDI 1.0, a system
    /// message as such in either.
    fn midi1_packet(&self, data: [u8; 3]) -> ([u32; 2], usize) {
        if self.midi2
            && let Some(words) = ump::midi1_to_midi2(0, data)
        {
            return (words, 2);
        }
        let kind: u32 = if is_channel_message(data[0]) {
            0x2
        } else {
            0x1
        };
        let word = (kind << 28)
            | (u32::from(data[0]) << 16)
            | (u32::from(data[1] & 0x7f) << 8)
            | u32::from(data[2] & 0x7f);
        ([word, 0], 1)
    }

    /// One of the plugin's Universal MIDI Packets: whole in a MIDI 2.0 list (a MIDI 1.0
    /// channel message scaled up), as the closest MIDI 1.0 message in the packet list and
    /// a MIDI 1.0 list. `[realtime-safe]`
    fn add_ump(&mut self, words: &[u32; 4], time: u32) {
        let length = ump_words(words[0]);
        let packet = &words[..length];
        let group = (words[0] >> 24) as u8 & 0x0f;
        let bytes = ump::packet_to_midi1(packet);
        let event: Option<([u32; 4], usize)> = match (self.midi2, words[0] >> 28) {
            (true, 0x2) => ump::ump_to_midi1(words[0])
                .and_then(|data| ump::midi1_to_midi2(group, data))
                .map(|[w0, w1]| ([w0, w1, 0, 0], 2)),
            // System, SysEx7, MIDI 2.0 channel voice, SysEx8 and flex data in MIDI 2.0;
            // system, MIDI 1.0 channel voice and SysEx7 in MIDI 1.0.
            (true, 0x1 | 0x3 | 0x4 | 0x5 | 0xd) | (false, 0x1..=0x3) => Some((*words, length)),
            (false, 0x4) => ump::midi2_to_midi1([words[0], words[1]])
                .and_then(|data| ump::midi1_to_ump(group, data))
                .map(|word| ([word, 0, 0, 0], 1)),
            _ => None,
        };
        if bytes.is_none() && event.is_none() {
            return;
        }
        self.add(
            bytes.as_ref().map(|(data, length)| &data[..*length]),
            event.as_ref().map(|(words, length)| &words[..*length]),
            time,
        );
    }

    /// A whole SysEx message with its framing. `[realtime-safe]`
    fn add_sysex(&mut self, data: &[u8], time: u32) {
        if data.is_empty() {
            return;
        }
        let in_packets = self.add_packet(data, time);
        let in_events = self.add_sysex7(data, time);
        self.count(Some(in_packets), Some(in_events));
    }

    /// The message as SysEx7 packets in the event list: all of them, or (when the list
    /// runs out of room part way) none, so a host never reads a message cut short.
    fn add_sysex7(&mut self, data: &[u8], time: u32) -> bool {
        let content = data.strip_prefix(&[0xf0]).unwrap_or(data);
        let content = content.strip_suffix(&[0xf7]).unwrap_or(content);
        let chunks = content.len().div_ceil(6).max(1);
        let list = self.events.as_mut_ptr().cast::<MIDIEventList>();
        // What an add changes besides writing past the end: the list's packet count, the
        // cursor, and the cursor packet's word count (words of one time stamp share a
        // packet). Restoring the three undoes a message that didn't fit whole.
        // SAFETY: the list header and the cursor's packet are inside our storage; the
        // packet is 4-byte packed, so its fields are read and written unaligned.
        let before = unsafe {
            (
                (*list).numPackets,
                self.current_event,
                std::ptr::addr_of!((*self.current_event).wordCount).read_unaligned(),
            )
        };
        for (index, chunk) in content
            .chunks(6)
            .chain(
                // An empty message is still one packet.
                std::iter::once(&[][..]).take(usize::from(content.is_empty())),
            )
            .enumerate()
        {
            let status: u32 = if chunks == 1 {
                0
            } else if index == 0 {
                1
            } else if index + 1 == chunks {
                3
            } else {
                2
            };
            let mut bytes = [0u8; 6];
            bytes[..chunk.len()].copy_from_slice(chunk);
            let w0 = (0x3 << 28)
                | (status << 20)
                | ((chunk.len() as u32) << 16)
                | (u32::from(bytes[0]) << 8)
                | u32::from(bytes[1]);
            let w1 = u32::from_be_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]);
            if !self.add_words(&[w0, w1], time) {
                // SAFETY: as above; the values are the ones read before the message.
                unsafe {
                    (*list).numPackets = before.0;
                    self.current_event = before.1;
                    std::ptr::addr_of_mut!((*self.current_event).wordCount)
                        .write_unaligned(before.2);
                }
                return false;
            }
        }
        true
    }

    /// A note on or off: MIDI 1.0 bytes, and a MIDI 2.0 note with a 16-bit velocity.
    fn add_note(&mut self, on: bool, channel: u8, key: u8, velocity: f64, time: u32) {
        let bytes = if on {
            note_on_unit(channel, key, velocity)
        } else {
            note_off_unit(channel, key, velocity)
        };
        if !self.midi2 {
            self.add_midi(bytes, time);
            return;
        }
        let velocity = velocity_16bit(velocity);
        let words = if on {
            midi2::note_on(0, channel, key, velocity, midi2::Attribute::None)
        } else {
            midi2::note_off(0, channel, key, velocity, midi2::Attribute::None)
        };
        self.add(Some(&bytes), Some(&words), time);
    }

    /// A note expression: its MIDI 1.0 form in the packet list (and a MIDI 1.0 event
    /// list), its MIDI 2.0 form in a MIDI 2.0 one. `[realtime-safe]`
    fn add_expression(&mut self, event: &NoteExpressionEvent) {
        if !event.value.is_finite() {
            return;
        }
        let bytes = expression_to_midi1(event);
        if !self.midi2 {
            if let Some(bytes) = bytes {
                self.add_midi(bytes, event.time);
            }
            return;
        }
        let words = expression_to_midi2(event);
        if bytes.is_none() && words.is_none() {
            return;
        }
        let length = bytes.map_or(0, |bytes| fixed_length(bytes[0]).unwrap_or(0));
        self.add(
            bytes.as_ref().map(|bytes| &bytes[..length]),
            words.as_ref().map(|words| &words[..]),
            event.time,
        );
    }

    /// One of the plugin's output events, if it is MIDI this port carries. `[realtime-safe]`
    pub fn send(&mut self, event: &OutputEvent<'_>) {
        match event {
            OutputEvent::NoteOn(note) | OutputEvent::NoteOff(note) => self.add_note(
                matches!(event, OutputEvent::NoteOn(_)),
                note.channel as u8,
                note.key as u8,
                note.velocity,
                note.time,
            ),
            OutputEvent::Midi(midi) => self.add_midi(midi.data, midi.time),
            OutputEvent::NoteExpression(expression) => self.add_expression(expression),
            OutputEvent::MidiSysex(sysex) => self.add_sysex(sysex.data, sysex.time),
            OutputEvent::Midi2(midi2) => self.add_ump(&midi2.data, midi2.time),
            _ => {}
        }
    }
}

/// The output port an output event names, if it is MIDI.
pub fn output_port(event: &OutputEvent<'_>) -> Option<usize> {
    let port = match event {
        OutputEvent::NoteOn(note) | OutputEvent::NoteOff(note) => i32::from(note.port_index),
        OutputEvent::NoteExpression(expression) => i32::from(expression.port_index),
        OutputEvent::Midi(midi) => i32::from(midi.port_index),
        OutputEvent::MidiSysex(sysex) => i32::from(sysex.port_index),
        OutputEvent::Midi2(midi2) => i32::from(midi2.port_index),
        _ => return None,
    };
    usize::try_from(port).ok()
}

#[cfg(test)]
mod tests;
