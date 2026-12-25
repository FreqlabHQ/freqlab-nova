//! MIDI between the host and the core: the host's MIDI 1.0 bytes, MIDI 2.0 packets, SysEx
//! and MusicDevice notes as the core's input events, and the plugin's notes and MIDI as
//! the packet lists AU hosts take. The conversions match the wrapper builds', so plugin and
//! host see the same events in every Nova AU build.

use nova_midi::message::{note_off_unit, note_on_unit};
use nova_plugin_api::{
    HostNote, InputEvent, InputEventBlock, Midi2Event, MidiEvent, MidiSysexEvent, NoteDialects,
    NoteExpression, NoteExpressionEvent, OutputEvent,
};

use crate::pending::{HostEvent, Pending, Taken};
use crate::sys::{
    MIDIEventList, MIDIEventListAdd, MIDIEventListInit, MIDIEventPacket, MIDIPacket,
    MIDIPacketList, MIDIPacketListAdd, MIDIPacketListInit, MIDIProtocolID, SAMPLE_OFFSET_MASK,
    midi_event_packet_next,
};

/// How the plugin's note input takes what the host sends.
#[derive(Debug, Clone, Copy)]
pub struct Dialect {
    /// The dialect MIDI 1.0 notes become: note events, or raw MIDI.
    pub notes_as_events: bool,
    /// Pressure and pitch bend become note expressions: only for a plugin that takes no
    /// MIDI at all (a bend as a channel-wide tuning breaks MPE, and one sent before its
    /// note is lost).
    pub expressions: bool,
    /// MIDI 2.0 channel voice messages reach the plugin as such, not converted.
    pub midi2: bool,
}

impl Dialect {
    /// From the note input's preferred and supported dialects, as clap-wrapper's
    /// `chooseInputDialect` picks.
    pub fn new(preferred: NoteDialects, supported: NoteDialects) -> Self {
        let chosen = if supported.is_empty() || supported.intersects(preferred) {
            preferred
        } else {
            [
                NoteDialects::NOTE,
                NoteDialects::MIDI,
                NoteDialects::MIDI_MPE,
                NoteDialects::MIDI2,
            ]
            .into_iter()
            .find(|dialect| supported.contains(*dialect))
            .unwrap_or(preferred)
        };
        let notes_as_events = chosen == NoteDialects::NOTE;
        Self {
            notes_as_events,
            expressions: notes_as_events
                && !supported.intersects(NoteDialects::MIDI | NoteDialects::MIDI_MPE),
            midi2: supported.contains(NoteDialects::MIDI2),
        }
    }
}

/// A note's velocity in 0..=1 from MIDI's 0..=127, computed in single precision as the
/// wrapper builds did, so the plugin gets the same value.
fn velocity(value: u8) -> f64 {
    f64::from(f32::from(value & 0x7f) / 127.0)
}

/// The core's events for every host event in `taken`, at their offsets in a block of
/// `frames`. `[realtime-safe]`
pub fn translate_taken<'a>(
    taken: &'a Taken,
    frames: u32,
    dialect: Dialect,
    events: &mut InputEventBlock<'a>,
) {
    for event in &taken.events {
        translate(event, frames, dialect, taken, |event| {
            events.push(event);
        });
    }
}

/// The core's events for one host event, at its offset in a block of `frames`.
pub fn translate<'a>(
    event: &HostEvent,
    frames: u32,
    dialect: Dialect,
    taken: &'a Taken,
    mut push: impl FnMut(InputEvent<'a>),
) {
    let at = |offset: u32| offset.min(frames.saturating_sub(1));
    match *event {
        HostEvent::Param { id, value, offset } => push(param(id, f64::from(value), at(offset))),
        HostEvent::Ramp {
            id,
            start_offset,
            duration,
            start,
            end,
        } => ramp(id, start_offset, duration, start, end, frames, &mut push),
        HostEvent::Midi { data, offset } => midi1(data, at(offset), dialect, &mut push),
        HostEvent::Midi2 { words, offset } => push(InputEvent::Midi2(Midi2Event {
            time: at(offset),
            port_index: 0,
            data: words,
        })),
        HostEvent::Sysex { start, len, offset } => push(InputEvent::MidiSysex(MidiSysexEvent {
            time: at(offset),
            port_index: 0,
            data: taken.sysex_bytes(start, len),
        })),
        HostEvent::StartNote {
            note_id,
            channel,
            pitch,
            velocity,
            offset,
        } => {
            let key = (note_id & 0x7f) as i16;
            let time = at(offset);
            if dialect.notes_as_events {
                push(InputEvent::NoteOn(HostNote {
                    time,
                    note_id,
                    port_index: 0,
                    channel,
                    key,
                    velocity: f64::from(velocity) / 127.0,
                }));
                let fraction = f64::from(pitch) - f64::from(key);
                if fraction != 0.0 {
                    push(InputEvent::NoteExpression(NoteExpressionEvent {
                        time,
                        expression: NoteExpression::Tuning,
                        note_id,
                        port_index: 0,
                        channel,
                        key,
                        value: fraction,
                    }));
                }
            } else {
                let velocity = velocity.clamp(0.0, 127.0) as u8;
                push(InputEvent::from_midi1(
                    time,
                    0,
                    [0x90 | (channel as u8 & 0x0f), key as u8, velocity],
                ));
            }
        }
        HostEvent::StopNote {
            note_id,
            channel,
            offset,
        } => {
            let key = (note_id & 0x7f) as i16;
            let time = at(offset);
            if dialect.notes_as_events {
                push(InputEvent::NoteOff(HostNote {
                    time,
                    note_id,
                    port_index: 0,
                    channel,
                    key,
                    velocity: 0.0,
                }));
            } else {
                push(InputEvent::from_midi1(
                    time,
                    0,
                    [0x80 | (channel as u8 & 0x0f), key as u8, 0],
                ));
            }
        }
    }
}

fn param<'a>(id: u32, value: f64, time: u32) -> InputEvent<'a> {
    InputEvent::ParamValue(nova_plugin_api::ParamValueEvent {
        time,
        param_id: id,
        value,
        note_id: -1,
        port_index: -1,
        channel: -1,
        key: -1,
    })
}

/// Frames between the points a ramp becomes; the plugin's smoothing joins them.
const RAMP_STEP: i64 = 32;

/// A scheduled ramp as values at its start, every 32 frames, and its end, as far as each
/// lies in this block. AU hosts schedule a ramp again for every block it spans (the list is
/// cleared after each render), so nothing carries over.
fn ramp<'a>(
    id: u32,
    start_offset: i32,
    duration: u32,
    start: f32,
    end: f32,
    frames: u32,
    push: &mut impl FnMut(InputEvent<'a>),
) {
    let first = i64::from(start_offset);
    let last = first + i64::from(duration);
    let value_at = |frame: i64| {
        if duration == 0 {
            return f64::from(end);
        }
        let position = (frame - first) as f64 / f64::from(duration);
        f64::from(start) + (f64::from(end) - f64::from(start)) * position.clamp(0.0, 1.0)
    };
    let block_end = i64::from(frames);
    let mut frame = first.max(0);
    // The first point on the ramp's 32-frame grid at or after the block's start.
    if frame > first {
        let steps = (frame - first + RAMP_STEP - 1) / RAMP_STEP;
        frame = first + steps * RAMP_STEP;
    }
    while frame < block_end && frame < last {
        push(param(id, value_at(frame), frame as u32));
        frame += RAMP_STEP;
    }
    if (0..block_end).contains(&last) {
        push(param(id, f64::from(end), last as u32));
    }
}

fn midi1<'a>(data: [u8; 3], time: u32, dialect: Dialect, push: &mut impl FnMut(InputEvent<'a>)) {
    let raw = || {
        InputEvent::Midi(MidiEvent {
            time,
            port_index: 0,
            data,
        })
    };
    let channel = i16::from(data[0] & 0x0f);
    match data[0] >> 4 {
        0x8 | 0x9 => {
            if !dialect.notes_as_events {
                push(InputEvent::from_midi1(time, 0, data));
                return;
            }
            let note = HostNote {
                time,
                note_id: -1,
                port_index: 0,
                channel,
                key: i16::from(data[1] & 0x7f),
                velocity: velocity(data[2]),
            };
            if data[0] >> 4 == 0x9 && data[2] & 0x7f != 0 {
                push(InputEvent::NoteOn(note));
            } else {
                push(InputEvent::NoteOff(note));
            }
        }
        0xa if dialect.expressions => push(InputEvent::NoteExpression(NoteExpressionEvent {
            time,
            expression: NoteExpression::Pressure,
            note_id: -1,
            port_index: 0,
            channel,
            key: i16::from(data[1] & 0x7f),
            value: f64::from(data[2] & 0x7f) / 127.0,
        })),
        0xd if dialect.expressions => push(InputEvent::NoteExpression(NoteExpressionEvent {
            time,
            expression: NoteExpression::Pressure,
            note_id: -1,
            port_index: 0,
            channel,
            key: -1,
            value: f64::from(data[1] & 0x7f) / 127.0,
        })),
        0xe if dialect.expressions => {
            let bend = (i32::from(data[2] & 0x7f) << 7) | i32::from(data[1] & 0x7f);
            push(InputEvent::NoteExpression(NoteExpressionEvent {
                time,
                expression: NoteExpression::Tuning,
                note_id: -1,
                port_index: 0,
                channel,
                key: -1,
                value: f64::from(bend - 8192) / 8192.0 * 2.0,
            }));
        }
        0xa..=0xe => push(raw()),
        _ => {}
    }
}

/// The number of 32-bit words of the UMP message that starts with `word`.
pub fn ump_words(word: u32) -> usize {
    match word >> 28 {
        0x3 | 0x4 | 0x8 | 0x9 | 0xa => 2,
        0xb | 0xc => 3,
        0x5 | 0xd | 0xe | 0xf => 4,
        _ => 1,
    }
}

/// A MIDI 2.0 channel voice message as MIDI 1.0 (values scaled down by dropping low bits,
/// a note on never becoming a note off), and how many of the bytes count.
pub fn midi2_to_midi1(words: &[u32]) -> Option<([u8; 3], usize)> {
    let w0 = *words.first()?;
    let w1 = words.get(1).copied().unwrap_or(0);
    if w0 >> 28 != 0x4 {
        return None;
    }
    let status = ((w0 >> 16) & 0xf0) as u8;
    let channel = ((w0 >> 16) & 0x0f) as u8;
    let index = ((w0 >> 8) & 0x7f) as u8;
    match status {
        0x80 | 0x90 => {
            let mut velocity = ((w1 >> 16) >> 9) as u8;
            if status == 0x90 && velocity == 0 {
                velocity = 1;
            }
            Some(([status | channel, index, velocity], 3))
        }
        0xa0 | 0xb0 => Some(([status | channel, index, (w1 >> 25) as u8], 3)),
        0xc0 => Some(([status | channel, ((w1 >> 24) & 0x7f) as u8, 0], 2)),
        0xd0 => Some(([status | channel, (w1 >> 25) as u8, 0], 2)),
        0xe0 => {
            let bend = w1 >> 18;
            Some((
                [
                    status | channel,
                    (bend & 0x7f) as u8,
                    ((bend >> 7) & 0x7f) as u8,
                ],
                3,
            ))
        }
        _ => None,
    }
}

/// A note expression as MIDI 1.0: pressure as poly or channel pressure, tuning as pitch
/// bend over ±2 semitones; `None` for the rest.
fn expression_to_midi1(event: &NoteExpressionEvent) -> Option<[u8; 3]> {
    let channel = if event.channel >= 0 {
        (event.channel & 0x0f) as u8
    } else {
        0
    };
    match event.expression {
        NoteExpression::Pressure => {
            let value = nova_midi::message::unit_to_7bit(event.value);
            Some(if event.key >= 0 {
                [0xa0 | channel, (event.key & 0x7f) as u8, value]
            } else {
                [0xd0 | channel, value, 0]
            })
        }
        NoteExpression::Tuning => {
            let normalized = (event.value / 2.0).clamp(-1.0, 1.0);
            let bend = (((normalized + 1.0) * 8192.0) as u32).min(16383);
            Some([
                0xe0 | channel,
                (bend & 0x7f) as u8,
                ((bend >> 7) & 0x7f) as u8,
            ])
        }
        _ => None,
    }
}

/// Bytes of each packet list a MIDI output keeps per block.
const PACKET_LIST_BYTES: usize = 2048;

/// One note output port's MIDI for a block, as a `MIDIPacketList` and as a MIDI 1.0
/// protocol `MIDIEventList` (the host's framework converts it to the protocol it asked
/// for), each event at its sample offset. A message a list has no room for is left out of
/// that list and counted ([`take_dropped`](Self::take_dropped)); later, shorter messages
/// still go in.
pub struct MidiOutput {
    packets: Box<[u64; PACKET_LIST_BYTES / 8]>,
    events: Box<[u64; PACKET_LIST_BYTES / 8]>,
    current_packet: *mut MIDIPacket,
    current_event: *mut MIDIEventPacket,
    count: u32,
    dropped: u32,
}

// SAFETY: the cursors point into the output's own boxed storage, which moves with it.
unsafe impl Send for MidiOutput {}

impl std::fmt::Debug for MidiOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MidiOutput")
            .field("count", &self.count)
            .field("dropped", &self.dropped)
            .finish_non_exhaustive()
    }
}

impl Default for MidiOutput {
    fn default() -> Self {
        Self::new()
    }
}

impl MidiOutput {
    /// Both lists, empty. Allocates; make it off the render thread.
    pub fn new() -> Self {
        let mut output = Self {
            packets: Box::new([0; PACKET_LIST_BYTES / 8]),
            events: Box::new([0; PACKET_LIST_BYTES / 8]),
            current_packet: std::ptr::null_mut(),
            current_event: std::ptr::null_mut(),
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

    /// The block's MIDI 1.0 `MIDIEventList`, valid until the next add or
    /// [`clear`](Self::clear).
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
        // SAFETY: each list is initialised in its own boxed storage, which is larger than
        // an empty list.
        unsafe {
            self.current_packet = MIDIPacketListInit(self.packets.as_mut_ptr().cast());
            self.current_event = MIDIEventListInit(
                self.events.as_mut_ptr().cast(),
                MIDIProtocolID::Protocol_1_0,
            );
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

    /// Counts a message by which lists took it.
    fn count(&mut self, in_packets: bool, in_events: bool) {
        if in_packets || in_events {
            self.count += 1;
        }
        if !(in_packets && in_events) {
            self.dropped = self.dropped.saturating_add(1);
        }
    }

    /// A channel message (2 or 3 bytes, by its status). `[realtime-safe]`
    fn add_midi(&mut self, data: [u8; 3], time: u32) {
        let length = match data[0] >> 4 {
            0x8 | 0x9 | 0xa | 0xb | 0xe => 3,
            0xc | 0xd => 2,
            _ => return,
        };
        let data2 = if length == 3 { data[2] } else { 0 };
        let word =
            (0x2 << 28) | (u32::from(data[0]) << 16) | (u32::from(data[1]) << 8) | u32::from(data2);
        let in_packets = self.add_packet(&data[..length], time);
        let in_events = self.add_words(&[word], time);
        self.count(in_packets, in_events);
    }

    /// A whole SysEx message with its framing. `[realtime-safe]`
    fn add_sysex(&mut self, data: &[u8], time: u32) {
        if data.is_empty() {
            return;
        }
        let in_packets = self.add_packet(data, time);
        let in_events = self.add_sysex7(data, time);
        self.count(in_packets, in_events);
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

    /// One of the plugin's output events, if it is MIDI this port carries. `[realtime-safe]`
    pub fn send(&mut self, event: &OutputEvent<'_>) {
        match event {
            OutputEvent::NoteOn(note) => {
                let message = note_on_unit(note.channel as u8, note.key as u8, note.velocity);
                self.add_midi(message, note.time);
            }
            OutputEvent::NoteOff(note) => {
                let message = note_off_unit(note.channel as u8, note.key as u8, note.velocity);
                self.add_midi(message, note.time);
            }
            OutputEvent::Midi(midi) => {
                self.add_midi(midi.data, midi.time);
            }
            OutputEvent::NoteExpression(expression) => {
                if let Some(data) = expression_to_midi1(expression) {
                    self.add_midi(data, expression.time);
                }
            }
            OutputEvent::MidiSysex(sysex) => {
                self.add_sysex(sysex.data, sysex.time);
            }
            OutputEvent::Midi2(midi2) => {
                if let Some((data, _)) = midi2_to_midi1(&midi2.data) {
                    self.add_midi(data, midi2.time);
                }
            }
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

/// Queues a host's MIDI 1.0 or 2.0 Universal MIDI Packets (v2 `MusicDeviceMIDIEventList`,
/// a v3 `AURenderEventMIDIEventList`), each at `offset` plus its packet's time stamp. MIDI 2.0
/// channel voice messages reach a plugin that takes MIDI 2.0 as such and are converted to MIDI
/// 1.0 for the rest; SysEx7 is reassembled. `[realtime-safe]`
///
/// # Safety
///
/// `list` must point at a live event list whose `numPackets` packets follow its header.
/// It is a pointer, not a reference, because the packets lie past the header's own size.
pub unsafe fn queue_event_list(
    pending: &mut Pending,
    list: *const MIDIEventList,
    offset: u32,
    dialect: Dialect,
) {
    // SAFETY: the list's header (guaranteed by the caller), read in place.
    let (midi2, packets) = unsafe { ((*list).protocol.0 == 2, (*list).numPackets) };
    // SAFETY: the first packet starts inside the header.
    let mut packet: *const MIDIEventPacket = unsafe { std::ptr::addr_of!((*list).packet).cast() };
    for index in 0..packets {
        // SAFETY: a packet of the host's list (guaranteed by the caller).
        let (time, count) = unsafe { ((*packet).timeStamp, (*packet).wordCount.min(64) as usize) };
        // SAFETY: as above; `count` words follow.
        let words = unsafe {
            std::slice::from_raw_parts(std::ptr::addr_of!((*packet).words).cast::<u32>(), count)
        };
        let at = offset.wrapping_add(time as u32) & SAMPLE_OFFSET_MASK;
        let mut word = 0;
        while word < count {
            let length = ump_words(words[word]);
            if word + length > count {
                break;
            }
            let message = &words[word..word + length];
            match words[word] >> 28 {
                0x4 if midi2 => {
                    if dialect.midi2 {
                        let mut data = [0u32; 4];
                        data[..length].copy_from_slice(message);
                        pending.push(HostEvent::Midi2 {
                            words: data,
                            offset: at,
                        });
                    } else if let Some((data, _)) = midi2_to_midi1(message) {
                        pending.push(HostEvent::Midi { data, offset: at });
                    }
                }
                0x2 => {
                    let w0 = message[0];
                    pending.push(HostEvent::Midi {
                        data: [(w0 >> 16) as u8, (w0 >> 8) as u8, w0 as u8],
                        offset: at,
                    });
                }
                0x3 => pending.push_sysex7(message[0], message.get(1).copied().unwrap_or(0), at),
                _ => {}
            }
            word += length;
        }
        if index + 1 < packets {
            // SAFETY: another packet follows.
            packet = unsafe { midi_event_packet_next(packet) };
        }
    }
}

#[cfg(test)]
mod tests;
