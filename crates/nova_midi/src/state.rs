//! The MIDI state of a receiver, per channel, which MIDI-CI's process inquiry reports.
//!
//! It tracks which notes are down and how hard, controllers, program and bank, pressure,
//! pitch bend, per-note pressure and bend, registered and assignable controllers
//! (RPN/NRPN), and the system messages that leave state behind (MTC quarter frames, song
//! position, song select). Feed it the MIDI 1.0 bytes or Universal MIDI Packets a plugin
//! receives; it answers MIDI-CI's MIDI message report ([`MidiState::report`]) in either
//! protocol, in the order MIDI-CI 1.2 section 9.7 asks for.
//!
//! Values are kept at MIDI 2.0 resolution (16-bit velocity, 32-bit controllers), with
//! MIDI 1.0 input scaled up by the specification's rule ([`crate::ump::scale_up`]), so a
//! report in MIDI 1.0 gives back the values that came in.
//!
//! Allocates in [`MidiState::new`] only.

use crate::rpn::{ParameterNumbers, null_parameter, parameter_number};
use crate::ump::{midi1_bytes, scale_down, scale_up};

/// Which protocol a report is sent in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    /// MIDI 1.0 messages (`[status, data1, data2]`).
    Midi1,
    /// MIDI 2.0 Universal MIDI Packets (type 4 channel voice, type 1 system).
    Midi2,
}

/// The bitmaps of a MIDI-CI MIDI message report request (0x42) or reply (0x43): which
/// kinds of message to report. Bits are in [`report`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReportSelection {
    /// How much to report: [`report::NO_DATA`], [`report::NON_DEFAULT`] or
    /// [`report::FULL`]. Not part of a reply (0 when parsed from one).
    pub data_control: u8,
    /// [`report::MTC_QUARTER_FRAME`], [`report::SONG_POSITION`], [`report::SONG_SELECT`].
    pub system: u8,
    /// [`report::PITCH_BEND`] … [`report::CHANNEL_PRESSURE`].
    pub channel_controllers: u8,
    /// [`report::NOTES`] … [`report::ASSIGNABLE_PER_NOTE`].
    pub notes: u8,
}

/// Bits and values of a [`ReportSelection`] (MIDI-CI 1.2 tables 43 and 44).
pub mod report {
    /// Message data control: only the reply's bitmaps, no messages.
    pub const NO_DATA: u8 = 0x00;
    /// Message data control: controllers away from their defaults, notes that are down.
    pub const NON_DEFAULT: u8 = 0x01;
    /// Message data control: everything requested and supported.
    pub const FULL: u8 = 0x7f;

    /// System bitmap: MIDI Time Code quarter frames (status F1), all eight pieces.
    pub const MTC_QUARTER_FRAME: u8 = 1 << 0;
    /// System bitmap: song position pointer (status F2).
    pub const SONG_POSITION: u8 = 1 << 1;
    /// System bitmap: song select (status F3).
    pub const SONG_SELECT: u8 = 1 << 2;

    /// Channel controller bitmap: pitch bend.
    pub const PITCH_BEND: u8 = 1 << 0;
    /// Channel controller bitmap: control changes, other than those reported as bank or (N)RPN.
    pub const CONTROL_CHANGE: u8 = 1 << 1;
    /// RPN (MIDI 1.0) / registered controller (MIDI 2.0).
    pub const REGISTERED: u8 = 1 << 2;
    /// NRPN (MIDI 1.0) / assignable controller (MIDI 2.0).
    pub const ASSIGNABLE: u8 = 1 << 3;
    /// Channel controller bitmap: program change, with its bank select.
    pub const PROGRAM_CHANGE: u8 = 1 << 4;
    /// Channel controller bitmap: channel pressure.
    pub const CHANNEL_PRESSURE: u8 = 1 << 5;

    /// Note bitmap: a note-on for each note that is down, with its velocity, and its note-off
    /// before the report ends.
    pub const NOTES: u8 = 1 << 0;
    /// Note bitmap: poly pressure of each note.
    pub const POLY_PRESSURE: u8 = 1 << 1;
    /// Note bitmap: per-note pitch bend (MIDI 2.0 only).
    pub const PER_NOTE_PITCH_BEND: u8 = 1 << 2;
    /// Note bitmap: registered per-note controllers (MIDI 2.0 only;
    /// [`MidiState`](super::MidiState) keeps none).
    pub const REGISTERED_PER_NOTE: u8 = 1 << 3;
    /// Note bitmap: assignable per-note controllers (MIDI 2.0 only;
    /// [`MidiState`](super::MidiState) keeps none).
    pub const ASSIGNABLE_PER_NOTE: u8 = 1 << 4;
}

/// One message of a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reported {
    /// A MIDI 1.0 message, `[status, data1, data2]` (unused bytes 0).
    Midi1([u8; 3]),
    /// A Universal MIDI Packet: two words for MIDI 2.0 channel voice, one (and a 0) for
    /// system messages.
    Ump([u32; 2]),
}

/// Registered and assignable controllers remembered per channel.
pub const PARAMETERS_PER_CHANNEL: usize = 32;

const CENTRE: u32 = 0x8000_0000;

/// A controller's value at power-up (MIDI-CI 1.2 section 9.5.1: 100 for volume, 64 for
/// pan and balance, 0 for most others; expression is 127 by RP-015).
fn default_controller(controller: u8) -> u32 {
    match controller {
        7 => scale_up(100, 7, 32),
        8 | 10 => CENTRE,
        11 => u32::MAX,
        _ => 0,
    }
}

/// The controllers Reset All Controllers (CC 121) puts back to their defaults, by RP-015:
/// modulation, breath, foot, portamento time, expression and the pedals. Volume, pan,
/// bank, effects and sound controllers stay.
pub(crate) const RESET_CONTROLLERS: [u8; 11] = [1, 2, 4, 5, 11, 64, 65, 66, 67, 68, 69];

/// [`default_controller`] as a MIDI 1.0 value.
pub(crate) fn default_controller_7bit(controller: u8) -> u8 {
    scale_down(default_controller(controller), 32, 7) as u8
}

/// Controllers a MIDI 1.0 report leaves out of the controller list: bank select, data
/// entry and the (N)RPN selectors, reported with program change and (N)RPNs instead, and
/// the channel mode messages (120–127).
fn reported_controller(controller: u8) -> bool {
    !matches!(controller, 0 | 6 | 32 | 38 | 98..=101 | 120..=127)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Parameter {
    registered: bool,
    /// MIDI 2.0 bank (RPN MSB) and index (RPN LSB): `bank << 7 | index`.
    number: u16,
    value: u32,
}

#[derive(Debug, Clone)]
struct Channel {
    controllers: [u32; 128],
    program: Option<u8>,
    /// Bank select as it applied to the last program change.
    bank: Option<(u8, u8)>,
    /// Bank select MSB and LSB received since (CC 0 and 32).
    bank_msb: Option<u8>,
    bank_lsb: Option<u8>,
    pressure: u32,
    bend: u32,
    notes_on: u128,
    velocity: [u16; 128],
    attribute: [(u8, u16); 128],
    poly_pressure: [u32; 128],
    note_bend: [u32; 128],
    parameters: [Parameter; PARAMETERS_PER_CHANNEL],
    parameter_count: usize,
}

impl Default for Channel {
    fn default() -> Self {
        Self {
            controllers: std::array::from_fn(|index| default_controller(index as u8)),
            program: None,
            bank: None,
            bank_msb: None,
            bank_lsb: None,
            pressure: 0,
            bend: CENTRE,
            notes_on: 0,
            velocity: [0; 128],
            attribute: [(0, 0); 128],
            poly_pressure: [0; 128],
            note_bend: [CENTRE; 128],
            parameters: [Parameter {
                registered: false,
                number: 0,
                value: 0,
            }; PARAMETERS_PER_CHANNEL],
            parameter_count: 0,
        }
    }
}

impl Channel {
    fn set_parameter(&mut self, registered: bool, number: u16, value: impl FnOnce(u32) -> u32) {
        let count = self.parameter_count;
        if let Some(parameter) = self.parameters[..count]
            .iter_mut()
            .find(|p| p.registered == registered && p.number == number)
        {
            parameter.value = value(parameter.value);
        } else if count < PARAMETERS_PER_CHANNEL {
            self.parameters[count] = Parameter {
                registered,
                number,
                value: value(0),
            };
            self.parameter_count += 1;
        }
    }

    fn note_off(&mut self, key: usize) {
        self.notes_on &= !(1 << key);
    }

    fn reset_controllers(&mut self) {
        // Reset All Controllers (CC 121, RP-015) also resets pressure and bend. The (N)RPN
        // selection it clears is the parameter-number reader's.
        for controller in RESET_CONTROLLERS {
            self.controllers[usize::from(controller)] = default_controller(controller);
        }
        self.pressure = 0;
        self.bend = CENTRE;
        self.poly_pressure = [0; 128];
        self.note_bend = [CENTRE; 128];
    }
}

/// The MIDI state of one UMP group (16 channels). See the [module docs](self).
#[derive(Debug, Clone)]
pub struct MidiState {
    group: u8,
    channels: Box<[Channel; 16]>,
    parameter_numbers: ParameterNumbers,
    /// The last quarter-frame message of each of the eight pieces, and which arrived.
    mtc: [u8; 8],
    mtc_seen: u8,
    song_position: Option<u16>,
    song: Option<u8>,
}

impl Default for MidiState {
    fn default() -> Self {
        Self::new(0)
    }
}

impl MidiState {
    /// Every channel at power-up values; `group` (0..=15) is put in reported packets.
    pub fn new(group: u8) -> Self {
        Self {
            group: group & 15,
            channels: Box::new(std::array::from_fn(|_| Channel::default())),
            parameter_numbers: ParameterNumbers::new(),
            mtc: [0; 8],
            mtc_seen: 0,
            song_position: None,
            song: None,
        }
    }

    /// Back to power-up values, in place: safe on the audio thread.
    pub fn reset(&mut self) {
        for channel in self.channels.iter_mut() {
            *channel = Channel::default();
        }
        self.parameter_numbers.reset();
        self.mtc = [0; 8];
        self.mtc_seen = 0;
        self.song_position = None;
        self.song = None;
    }

    /// Whether `key` is down on `channel`, with its 16-bit velocity.
    pub fn note_velocity(&self, channel: u8, key: u8) -> Option<u16> {
        let channel = &self.channels[usize::from(channel & 15)];
        let key = usize::from(key & 0x7f);
        (channel.notes_on & (1 << key) != 0).then_some(channel.velocity[key])
    }

    /// A controller's 32-bit value.
    pub fn controller(&self, channel: u8, controller: u8) -> u32 {
        self.channels[usize::from(channel & 15)].controllers[usize::from(controller & 0x7f)]
    }

    /// The last program change, with the bank select (MSB, LSB) it carried.
    pub fn program(&self, channel: u8) -> Option<(u8, Option<(u8, u8)>)> {
        let channel = &self.channels[usize::from(channel & 15)];
        channel.program.map(|program| (program, channel.bank))
    }

    /// 32-bit pitch bend (centre `0x8000_0000`).
    pub fn pitch_bend(&self, channel: u8) -> u32 {
        self.channels[usize::from(channel & 15)].bend
    }

    /// 32-bit channel pressure.
    pub fn pressure(&self, channel: u8) -> u32 {
        self.channels[usize::from(channel & 15)].pressure
    }

    /// 32-bit polyphonic pressure of `key`.
    pub fn poly_pressure(&self, channel: u8, key: u8) -> u32 {
        self.channels[usize::from(channel & 15)].poly_pressure[usize::from(key & 0x7f)]
    }

    /// 32-bit per-note pitch bend of `key` (centre `0x8000_0000`).
    pub fn note_pitch_bend(&self, channel: u8, key: u8) -> u32 {
        self.channels[usize::from(channel & 15)].note_bend[usize::from(key & 0x7f)]
    }

    /// A registered (RPN) or assignable (NRPN) controller's 32-bit value, by MIDI 2.0 bank
    /// and index (RPN MSB and LSB). `None` until one arrives.
    pub fn parameter(&self, channel: u8, registered: bool, bank: u8, index: u8) -> Option<u32> {
        let channel = &self.channels[usize::from(channel & 15)];
        let number = (u16::from(bank & 0x7f) << 7) | u16::from(index & 0x7f);
        channel.parameters[..channel.parameter_count]
            .iter()
            .find(|p| p.registered == registered && p.number == number)
            .map(|p| p.value)
    }

    /// The song position pointer (MIDI beats), once one arrived.
    pub fn song_position(&self) -> Option<u16> {
        self.song_position
    }

    /// The song selected, once one was.
    pub fn song(&self) -> Option<u8> {
        self.song
    }

    /// The eight MTC quarter-frame messages' data bytes, once all eight arrived.
    pub fn time_code(&self) -> Option<[u8; 8]> {
        (self.mtc_seen == 0xff).then_some(self.mtc)
    }

    /// One MIDI 1.0 message: a channel message or a system common message (`[status,
    /// data1, data2]`, unused bytes ignored). SysEx and real-time messages leave no state.
    pub fn feed_midi1(&mut self, bytes: [u8; 3]) {
        let [status, data1, data2] = bytes;
        let (data1, data2) = (data1 & 0x7f, data2 & 0x7f);
        match status {
            0xf1 => self.quarter_frame(data1),
            0xf2 => self.song_position = Some(u16::from(data1) | (u16::from(data2) << 7)),
            0xf3 => self.song = Some(data1),
            0x80..=0xef => {}
            _ => return,
        }
        if status >= 0xf0 {
            return;
        }
        let number = status & 15;
        let state = &mut self.channels[usize::from(number)];
        let key = usize::from(data1);
        match status >> 4 {
            0x8 => state.note_off(key),
            0x9 if data2 == 0 => state.note_off(key),
            0x9 => {
                state.notes_on |= 1 << key;
                state.velocity[key] = scale_up(u32::from(data2), 7, 16) as u16;
                state.attribute[key] = (0, 0);
            }
            0xa => state.poly_pressure[key] = scale_up(u32::from(data2), 7, 32),
            0xb => {
                state.controllers[key] = scale_up(u32::from(data2), 7, 32);
                match data1 {
                    0 => state.bank_msb = Some(data2),
                    32 => state.bank_lsb = Some(data2),
                    120 | 123 => state.notes_on = 0,
                    121 => state.reset_controllers(),
                    _ => {}
                }
                if let Some(change) = self.parameter_numbers.feed(number, data1, data2) {
                    // The 14-bit data entry, at 32 bits as the MIDI 2.0 translation has it.
                    let value = scale_up(u32::from(change.value()), 14, 32);
                    state.set_parameter(change.registered, change.number, |_| value);
                }
            }
            0xc => {
                state.program = Some(data1);
                state.bank = match (state.bank_msb, state.bank_lsb) {
                    (None, None) => None,
                    (msb, lsb) => Some((msb.unwrap_or(0), lsb.unwrap_or(0))),
                };
            }
            0xd => state.pressure = scale_up(u32::from(data1), 7, 32),
            _ => {
                state.bend = scale_up((u32::from(data2) << 7) | u32::from(data1), 14, 32);
            }
        }
    }

    fn quarter_frame(&mut self, data: u8) {
        let piece = usize::from((data >> 4) & 7);
        self.mtc[piece] = data;
        self.mtc_seen |= 1 << piece;
    }

    /// One Universal MIDI Packet (its first one or two words): system (type 1), MIDI 1.0
    /// channel voice (type 2) and MIDI 2.0 channel voice (type 4). Other types, and
    /// packets for other groups, are ignored.
    pub fn feed_ump(&mut self, words: &[u32]) {
        let Some(&word0) = words.first() else {
            return;
        };
        if (word0 >> 24) & 15 != u32::from(self.group) {
            return;
        }
        match word0 >> 28 {
            0x1 | 0x2 => self.feed_midi1(midi1_bytes(word0)),
            0x4 => {
                let Some(&data) = words.get(1) else {
                    return;
                };
                self.feed_midi2(word0, data);
            }
            _ => {}
        }
    }

    fn feed_midi2(&mut self, word0: u32, data: u32) {
        let state = &mut self.channels[((word0 >> 16) & 15) as usize];
        let byte2 = ((word0 >> 8) & 0x7f) as u8;
        let byte3 = (word0 & 0xff) as u8;
        let key = usize::from(byte2);
        match (word0 >> 20) & 15 {
            0x0 | 0x1 => {} // per-note controllers: not kept (16 KiB per channel each)
            0x2..=0x5 => {
                let kind = (word0 >> 20) & 15;
                let number = (u16::from(byte2) << 7) | u16::from(byte3 & 0x7f);
                let registered = kind == 0x2 || kind == 0x4;
                if kind <= 0x3 {
                    state.set_parameter(registered, number, |_| data);
                } else {
                    // Relative: a signed change, clamped at the ends.
                    let delta = i64::from(data as i32);
                    state.set_parameter(registered, number, |old| {
                        (i64::from(old) + delta).clamp(0, i64::from(u32::MAX)) as u32
                    });
                }
            }
            0x6 => state.note_bend[key] = data,
            0x8 => state.note_off(key),
            0x9 => {
                // MIDI 2.0: velocity 0 is still a note on.
                state.notes_on |= 1 << key;
                state.velocity[key] = (data >> 16) as u16;
                state.attribute[key] = (byte3, data as u16);
            }
            0xa => state.poly_pressure[key] = data,
            0xb => {
                state.controllers[key] = data;
                match byte2 {
                    120 | 123 => state.notes_on = 0,
                    121 => state.reset_controllers(),
                    _ => {}
                }
            }
            0xc => {
                state.program = Some((data >> 24) as u8 & 0x7f);
                if byte3 & 1 != 0 {
                    state.bank = Some((((data >> 8) & 0x7f) as u8, (data & 0x7f) as u8));
                }
            }
            0xd => state.pressure = data,
            0xe => state.bend = data,
            // Per-note management: S resets the note's controllers to their defaults.
            0xf if byte3 & 1 != 0 => {
                state.poly_pressure[key] = 0;
                state.note_bend[key] = CENTRE;
            }
            _ => {}
        }
    }

    /// The part of `requested` a report in `protocol` can hold.
    ///
    /// That is everything but per-note controllers (not kept) and, in MIDI 1.0, per-note
    /// bend (no such message). System messages are included only for a whole-function-block
    /// request (`channel` `None`), as MIDI-CI asks. `data_control` is kept.
    pub fn supported(
        requested: ReportSelection,
        protocol: Protocol,
        channel: Option<u8>,
    ) -> ReportSelection {
        let mut notes = report::NOTES | report::POLY_PRESSURE;
        if protocol == Protocol::Midi2 {
            notes |= report::PER_NOTE_PITCH_BEND;
        }
        ReportSelection {
            data_control: requested.data_control,
            system: if channel.is_none() {
                requested.system & 0x07
            } else {
                0
            },
            channel_controllers: requested.channel_controllers & 0x3f,
            notes: requested.notes & notes,
        }
    }

    /// The messages of a MIDI message report for `selection` (as [`supported`] returned
    /// it): system messages, then each channel's controllers and notes in turn (channel
    /// `Some(n)` alone, or all 16), each kind in bitmap order, then a note off for every
    /// note on reported (MIDI-CI 1.2 section 9.7). Nothing for [`report::NO_DATA`]; with
    /// [`report::NON_DEFAULT`], controllers away from their defaults, notes that are down,
    /// and system messages that arrived.
    ///
    /// [`supported`]: Self::supported
    pub fn report(
        &self,
        selection: ReportSelection,
        protocol: Protocol,
        channel: Option<u8>,
        mut emit: impl FnMut(Reported),
    ) {
        if selection.data_control == report::NO_DATA {
            return;
        }
        let full = selection.data_control != report::NON_DEFAULT;
        let group = u32::from(self.group) << 24;
        let system = |emit: &mut dyn FnMut(Reported), bytes: [u8; 3]| match protocol {
            Protocol::Midi1 => emit(Reported::Midi1(bytes)),
            Protocol::Midi2 => emit(Reported::Ump([
                0x1000_0000
                    | group
                    | (u32::from(bytes[0]) << 16)
                    | (u32::from(bytes[1]) << 8)
                    | u32::from(bytes[2]),
                0,
            ])),
        };
        if selection.system & report::MTC_QUARTER_FRAME != 0 && (full || self.mtc_seen != 0) {
            // All eight pieces, to declare the whole time.
            for piece in 0..8 {
                let data = if self.mtc_seen & (1 << piece) != 0 {
                    self.mtc[piece]
                } else {
                    (piece as u8) << 4
                };
                system(&mut emit, [0xf1, data, 0]);
            }
        }
        if selection.system & report::SONG_POSITION != 0 && (full || self.song_position.is_some()) {
            let position = self.song_position.unwrap_or(0);
            system(
                &mut emit,
                [
                    0xf2,
                    (position & 0x7f) as u8,
                    ((position >> 7) & 0x7f) as u8,
                ],
            );
        }
        if selection.system & report::SONG_SELECT != 0 && (full || self.song.is_some()) {
            system(&mut emit, [0xf3, self.song.unwrap_or(0), 0]);
        }
        let channels = match channel {
            Some(channel) => (channel & 15)..(channel & 15) + 1,
            None => 0..16,
        };
        for number in channels.clone() {
            self.report_channel(selection, protocol, number, full, &mut emit);
        }
        // Every note on reported gets its note off before the end of the report.
        if selection.notes & report::NOTES != 0 {
            for number in channels {
                let state = &self.channels[usize::from(number)];
                for key in 0..128u8 {
                    if state.notes_on & (1 << key) != 0 {
                        emit(self.voice(protocol, 0x8, number, key, 0, 0));
                    }
                }
            }
        }
    }

    /// A channel-voice message in `protocol`: MIDI 1.0 bytes from the 32-bit `value`
    /// scaled down (notes take 16-bit velocity in `value`), or a MIDI 2.0 packet.
    fn voice(
        &self,
        protocol: Protocol,
        kind: u8,
        channel: u8,
        index: u8,
        extra: u8,
        value: u32,
    ) -> Reported {
        match protocol {
            Protocol::Midi1 => {
                let status = (kind << 4) | channel;
                Reported::Midi1(match kind {
                    0x8 => [status, index, 0],
                    0x9 => [status, index, (scale_down(value, 16, 7) as u8).max(1)],
                    0xc | 0xd => [status, scale_down(value, 32, 7) as u8, 0],
                    0xe => {
                        let bend = scale_down(value, 32, 14);
                        [status, (bend & 0x7f) as u8, (bend >> 7) as u8]
                    }
                    _ => [status, index, scale_down(value, 32, 7) as u8],
                })
            }
            Protocol::Midi2 => Reported::Ump([
                0x4000_0000
                    | (u32::from(self.group) << 24)
                    | (u32::from(kind) << 20)
                    | (u32::from(channel) << 16)
                    | (u32::from(index & 0x7f) << 8)
                    | u32::from(extra),
                value,
            ]),
        }
    }

    fn report_channel(
        &self,
        selection: ReportSelection,
        protocol: Protocol,
        number: u8,
        full: bool,
        emit: &mut impl FnMut(Reported),
    ) {
        let state = &self.channels[usize::from(number)];
        let controllers = selection.channel_controllers;
        let midi1 = |bytes: [u8; 3]| Reported::Midi1(bytes);
        if controllers & report::PITCH_BEND != 0 && (full || state.bend != CENTRE) {
            emit(self.voice(protocol, 0xe, number, 0, 0, state.bend));
        }
        if controllers & report::CONTROL_CHANGE != 0 {
            for controller in 0..120u8 {
                let value = state.controllers[usize::from(controller)];
                if (protocol == Protocol::Midi1 && !reported_controller(controller))
                    // MIDI 2.0 program change carries the bank itself.
                    || (protocol == Protocol::Midi2 && matches!(controller, 0 | 32))
                    || !(full || value != default_controller(controller))
                {
                    continue;
                }
                emit(self.voice(protocol, 0xb, number, controller, 0, value));
            }
        }
        for (bit, registered) in [(report::REGISTERED, true), (report::ASSIGNABLE, false)] {
            if controllers & bit == 0 {
                continue;
            }
            let mut sent = false;
            for parameter in state.parameters[..state.parameter_count]
                .iter()
                .filter(|p| p.registered == registered)
            {
                sent = true;
                match protocol {
                    Protocol::Midi1 => {
                        let value = scale_down(parameter.value, 32, 14) as u16;
                        for bytes in parameter_number(number, registered, parameter.number, value) {
                            emit(midi1(bytes));
                        }
                    }
                    Protocol::Midi2 => emit(self.voice(
                        protocol,
                        if registered { 0x2 } else { 0x3 },
                        number,
                        (parameter.number >> 7) as u8,
                        (parameter.number & 0x7f) as u8,
                        parameter.value,
                    )),
                }
            }
            // MIDI 1.0: deselect after the list (the null function).
            if sent && protocol == Protocol::Midi1 {
                for bytes in null_parameter(number) {
                    emit(midi1(bytes));
                }
            }
        }
        if controllers & report::PROGRAM_CHANGE != 0 && (full || state.program.is_some()) {
            let program = state.program.unwrap_or(0);
            match protocol {
                Protocol::Midi1 => {
                    if let Some((msb, lsb)) = state.bank {
                        emit(midi1([0xb0 | number, 0, msb]));
                        emit(midi1([0xb0 | number, 32, lsb]));
                    }
                    emit(midi1([0xc0 | number, program, 0]));
                }
                Protocol::Midi2 => {
                    let (flags, bank) = match state.bank {
                        Some((msb, lsb)) => (1, (u32::from(msb) << 8) | u32::from(lsb)),
                        None => (0, 0),
                    };
                    emit(self.voice(
                        protocol,
                        0xc,
                        number,
                        0,
                        flags,
                        (u32::from(program) << 24) | bank,
                    ));
                }
            }
        }
        if controllers & report::CHANNEL_PRESSURE != 0 && (full || state.pressure != 0) {
            emit(self.voice(protocol, 0xd, number, 0, 0, state.pressure));
        }
        let notes = selection.notes;
        if notes & report::NOTES != 0 {
            for key in 0..128u8 {
                let index = usize::from(key);
                if state.notes_on & (1 << key) != 0 {
                    let (attribute, data) = state.attribute[index];
                    let value = (u32::from(state.velocity[index]) << 16) | u32::from(data);
                    emit(match protocol {
                        Protocol::Midi1 => self.voice(protocol, 0x9, number, key, 0, value >> 16),
                        Protocol::Midi2 => self.voice(protocol, 0x9, number, key, attribute, value),
                    });
                } else if full {
                    emit(self.voice(protocol, 0x8, number, key, 0, 0));
                }
            }
        }
        if notes & report::POLY_PRESSURE != 0 {
            for key in 0..128u8 {
                let value = state.poly_pressure[usize::from(key)];
                if full || value != 0 {
                    emit(self.voice(protocol, 0xa, number, key, 0, value));
                }
            }
        }
        if notes & report::PER_NOTE_PITCH_BEND != 0 && protocol == Protocol::Midi2 {
            for key in 0..128u8 {
                let value = state.note_bend[usize::from(key)];
                if full || value != CENTRE {
                    emit(self.voice(protocol, 0x6, number, key, 0, value));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
