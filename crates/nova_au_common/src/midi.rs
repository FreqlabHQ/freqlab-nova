//! MIDI between the host and the core: the host's MIDI 1.0 bytes, system messages, MIDI
//! 2.0 packets, SysEx and MusicDevice notes as the core's input events, and the plugin's
//! notes and MIDI as the lists AU hosts take ([`MidiOutput`]). The MIDI 1.0 conversions
//! match the wrapper builds', so plugin and host see the same events in every Nova AU
//! build.

mod output;

use nova_plugin_api::{
    HostNote, InputEvent, InputEventBlock, Midi2Event, MidiEvent, MidiSysexEvent, NoteDialects,
    NoteExpression, NoteExpressionEvent,
};

pub use output::{MidiOutput, output_port};

use crate::pending::{HostEvent, Pending, Taken};
use crate::sys::{MIDIEventList, MIDIEventPacket, SAMPLE_OFFSET_MASK, midi_event_packet_next};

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
        // Clock, start, continue, stop, song position and the other system common and
        // real-time messages, as they arrived.
        0xf if nova_midi::message::is_system_message(data[0]) => push(raw()),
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

/// Queues a host's MIDI 1.0 or 2.0 Universal MIDI Packets (v2 `MusicDeviceMIDIEventList`,
/// a v3 `AURenderEventMIDIEventList`), each at `offset` plus its packet's time stamp. MIDI 2.0
/// channel voice messages reach a plugin that takes MIDI 2.0 as such and are converted to MIDI
/// 1.0 for the rest; system messages arrive as their bytes; SysEx7 is reassembled.
/// `[realtime-safe]`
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
                // MIDI 1.0 channel voice and system messages, as their bytes.
                0x1 | 0x2 => {
                    let w0 = message[0];
                    pending.push(HostEvent::Midi {
                        data: [(w0 >> 16) as u8, (w0 >> 8) as u8 & 0x7f, w0 as u8 & 0x7f],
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
