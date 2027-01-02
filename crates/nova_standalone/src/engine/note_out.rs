//! The plugin's note events as MIDI for the output ports, the way a DAW's MIDI track would
//! carry them: notes on and off; a choke as the note off of that note, or All Sound Off
//! for a whole channel; a voice's end as the note off its note never got; and note
//! expressions as the controllers MIDI has for them. Where the MIDI API sends MIDI 2.0,
//! notes carry 16-bit velocities and expressions go out per note (registered per-note
//! controllers, per-note pitch bend), which a Nova plugin reads back as the same
//! expressions. Otherwise they go out on the note's channel, as MPE does.
//!
//! Held notes are tracked in a fixed table, so a note ID resolves to its key and a voice's
//! end knows whether its note is still on. Nothing allocates.

use nova_midi::message;
use nova_midi::ump::midi2;
use nova_plugin_api::{HostNote, NoteExpression, NoteExpressionEvent, OutputEvent};

/// Notes tracked at once; past that, a note's end or ID can't be matched to it.
const HELD_NOTES: usize = 256;
/// Semitones of a MIDI 2.0 per-note pitch bend, as a Nova plugin reads it, and of a
/// channel's pitch bend in MPE.
const WIDE_BEND: f64 = 48.0;
/// Semitones of a channel's pitch bend outside MPE (the General MIDI default).
const NARROW_BEND: f64 = 2.0;

/// One message for an output port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoteMessage {
    /// A MIDI 1.0 channel message.
    Midi1([u8; 3]),
    /// A MIDI 2.0 channel voice packet.
    Ump([u32; 4]),
}

/// How the output port takes notes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoteOutput {
    /// The MIDI API sends MIDI 2.0 as it is.
    pub midi2: bool,
    /// The plugin's output is MPE: one note a channel, channel pressure and a wide bend.
    pub mpe: bool,
}

#[derive(Debug, Clone, Copy)]
struct Held {
    port: i16,
    channel: u8,
    key: u8,
    note_id: i32,
}

/// Turns note events into MIDI. `[realtime-safe]` after [`new`](Self::new).
#[derive(Debug)]
pub(crate) struct NoteOut {
    output: NoteOutput,
    held: [Option<Held>; HELD_NOTES],
}

fn unit32(value: f64) -> u32 {
    (value.clamp(0.0, 1.0) * f64::from(u32::MAX)).round() as u32
}

fn velocity16(value: f64) -> u16 {
    (value.clamp(0.0, 1.0) * f64::from(u16::MAX)).round() as u16
}

fn ump([first, second]: [u32; 2]) -> NoteMessage {
    NoteMessage::Ump([first, second, 0, 0])
}

/// The MIDI 1.0 controller, and MIDI 2.0 registered per-note controller, for an
/// expression carried as a plain 0..=1 value.
fn controller(expression: NoteExpression) -> Option<u8> {
    match expression {
        NoteExpression::Volume => Some(7),
        NoteExpression::Pan => Some(10),
        NoteExpression::Expression => Some(11),
        NoteExpression::Brightness => Some(74),
        NoteExpression::Vibrato => Some(77),
        NoteExpression::Tuning | NoteExpression::Pressure => None,
    }
}

impl NoteOut {
    pub(crate) fn new(output: NoteOutput) -> Self {
        Self {
            output,
            held: [None; HELD_NOTES],
        }
    }

    /// `event` as MIDI, each message to `emit` with its note port (0 for "every port") and
    /// its frame. Events that aren't notes give nothing.
    pub(crate) fn convert(
        &mut self,
        event: &OutputEvent<'_>,
        mut emit: impl FnMut(u16, u32, NoteMessage),
    ) {
        match event {
            OutputEvent::NoteOn(note) => {
                let Some((channel, key)) = note_place(note) else {
                    return;
                };
                if let Some(slot) = self.held.iter_mut().find(|slot| slot.is_none()) {
                    *slot = Some(Held {
                        port: note.port_index,
                        channel,
                        key,
                        note_id: note.note_id,
                    });
                }
                emit(
                    port(note.port_index),
                    note.time,
                    self.note_on(channel, key, note.velocity),
                );
            }
            OutputEvent::NoteOff(note) => {
                let Some((channel, key)) = note_place(note) else {
                    return;
                };
                self.release(note);
                emit(
                    port(note.port_index),
                    note.time,
                    self.note_off(channel, key, note.velocity),
                );
            }
            OutputEvent::NoteEnd(note) => {
                // Only a note still on: a released note already had its note off, and a
                // note off now could cut a new note on the same key.
                if let Some(held) = self.release(note) {
                    emit(
                        port(held.port),
                        note.time,
                        self.note_off(held.channel, held.key, 0.0),
                    );
                }
            }
            OutputEvent::NoteChoke(note) => {
                if note.key >= 0 || note.note_id >= 0 {
                    if let Some(held) = self.release(note) {
                        emit(
                            port(held.port),
                            note.time,
                            self.note_off(held.channel, held.key, 0.0),
                        );
                    }
                    return;
                }
                // A whole channel, or every channel: All Sound Off cuts the release tails too.
                for channel in channels(note.channel) {
                    for slot in &mut self.held {
                        if slot.is_some_and(|held| {
                            held.channel == channel
                                && (note.port_index < 0 || held.port == note.port_index)
                        }) {
                            *slot = None;
                        }
                    }
                    emit(
                        port(note.port_index),
                        note.time,
                        self.all_sound_off(channel),
                    );
                }
            }
            OutputEvent::NoteExpression(expression) => self.expression(expression, &mut emit),
            _ => {}
        }
    }

    /// The held note `note` names (by ID when it has one, else by port, channel and key),
    /// taken off the table.
    fn release(&mut self, note: &HostNote) -> Option<Held> {
        let slot = self.held.iter_mut().find(|slot| {
            slot.is_some_and(|held| {
                (note.port_index < 0 || held.port == note.port_index)
                    && if note.note_id >= 0 {
                        held.note_id == note.note_id
                    } else {
                        i16::from(held.channel) == note.channel && i16::from(held.key) == note.key
                    }
            })
        })?;
        slot.take()
    }

    fn note_on(&self, channel: u8, key: u8, velocity: f64) -> NoteMessage {
        if self.output.midi2 {
            ump(midi2::note_on(
                0,
                channel,
                key,
                velocity16(velocity),
                midi2::Attribute::None,
            ))
        } else {
            NoteMessage::Midi1(message::note_on_unit(channel, key, velocity))
        }
    }

    fn note_off(&self, channel: u8, key: u8, velocity: f64) -> NoteMessage {
        if self.output.midi2 {
            ump(midi2::note_off(
                0,
                channel,
                key,
                velocity16(velocity),
                midi2::Attribute::None,
            ))
        } else {
            NoteMessage::Midi1(message::note_off_unit(channel, key, velocity))
        }
    }

    fn all_sound_off(&self, channel: u8) -> NoteMessage {
        if self.output.midi2 {
            ump(midi2::control_change(0, channel, 120, 0))
        } else {
            NoteMessage::Midi1(message::all_sound_off(channel))
        }
    }

    /// An expression, on the note its ID names (where it is held) or on the channel and key
    /// it gives; a wildcard channel is every channel.
    fn expression(
        &self,
        event: &NoteExpressionEvent,
        emit: &mut impl FnMut(u16, u32, NoteMessage),
    ) {
        let held = (event.note_id >= 0)
            .then(|| {
                self.held.iter().flatten().find(|held| {
                    held.note_id == event.note_id
                        && (event.port_index < 0 || held.port == event.port_index)
                })
            })
            .flatten();
        let (channel, key) = match held {
            Some(held) => (i16::from(held.channel), i16::from(held.key)),
            None if event.note_id >= 0 && event.key < 0 => return,
            None => (event.channel, event.key),
        };
        let key = u8::try_from(key).ok().filter(|key| *key < 128);
        for channel in channels(channel) {
            if let Some(message) = self.expression_message(event, channel, key) {
                emit(port(event.port_index), event.time, message);
            }
        }
    }

    fn expression_message(
        &self,
        event: &NoteExpressionEvent,
        channel: u8,
        key: Option<u8>,
    ) -> Option<NoteMessage> {
        let value = event.value;
        let per_note = key.filter(|_| self.output.midi2 && !self.output.mpe);
        let channel_bend = if self.output.mpe {
            WIDE_BEND
        } else {
            NARROW_BEND
        };
        Some(match (event.expression, per_note) {
            (NoteExpression::Tuning, Some(key)) => ump(midi2::per_note_pitch_bend(
                0,
                channel,
                key,
                midi2::bend_value(value / WIDE_BEND),
            )),
            (NoteExpression::Pressure, Some(key)) => {
                ump(midi2::poly_pressure(0, channel, key, unit32(value)))
            }
            (expression, Some(key)) => ump(midi2::registered_per_note_controller(
                0,
                channel,
                key,
                controller(expression)?,
                unit32(value),
            )),
            (NoteExpression::Tuning, None) if self.output.midi2 => ump(midi2::pitch_bend(
                0,
                channel,
                midi2::bend_value(value / channel_bend),
            )),
            (NoteExpression::Tuning, None) => NoteMessage::Midi1(message::pitch_bend_unit(
                channel,
                (value / channel_bend) as f32,
            )),
            (NoteExpression::Pressure, None) => {
                // MPE's pressure is the channel's; elsewhere a known key gets its own.
                match key.filter(|_| !self.output.mpe) {
                    Some(key) => {
                        NoteMessage::Midi1([0xa0 | channel, key, message::unit_to_7bit(value)])
                    }
                    None if self.output.midi2 => {
                        ump(midi2::channel_pressure(0, channel, unit32(value)))
                    }
                    None => NoteMessage::Midi1([0xd0 | channel, message::unit_to_7bit(value), 0]),
                }
            }
            (expression, None) => {
                let controller = controller(expression)?;
                if self.output.midi2 {
                    ump(midi2::control_change(0, channel, controller, unit32(value)))
                } else {
                    NoteMessage::Midi1(message::control_change(
                        channel,
                        controller,
                        message::unit_to_7bit(value),
                    ))
                }
            }
        })
    }
}

/// A note's channel and key, when both are real ones.
fn note_place(note: &HostNote) -> Option<(u8, u8)> {
    let channel = u8::try_from(note.channel)
        .ok()
        .filter(|channel| *channel < 16)?;
    let key = u8::try_from(note.key).ok().filter(|key| *key < 128)?;
    Some((channel, key))
}

/// The output port of an event's note port (-1, every port, is the first).
fn port(port_index: i16) -> u16 {
    u16::try_from(port_index).unwrap_or(0)
}

/// `channel`, or all sixteen for -1.
fn channels(channel: i16) -> std::ops::Range<u8> {
    match u8::try_from(channel) {
        Ok(channel) if channel < 16 => channel..channel + 1,
        _ => 0..16,
    }
}

#[cfg(test)]
mod tests;
