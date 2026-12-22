//! The UMP specification's default translations between the protocols (UMP 1.1 appendix
//! D), with the state they need: MIDI 1.0 (N)RPN sequences become one MIDI 2.0 registered
//! or assignable controller, bank select rides on the program change, and back again.

use super::{midi1_bytes, midi1_to_midi2, midi2_to_midi1, scale_down, scale_up};
use crate::rpn::{Selection, parameter_number};

#[derive(Debug, Clone, Copy, Default)]
struct Channel {
    selection: Selection,
    /// Data entry MSB (CC 6), which a data entry LSB refines.
    data_msb: Option<u8>,
    bank_msb: Option<u8>,
    bank_lsb: Option<u8>,
}

/// MIDI 1.0 channel messages to MIDI 2.0 channel-voice packets, per the specification's
/// default translation.
///
/// Note, pressure, controller, program and bend values are scaled up as
/// [`midi1_to_midi2`] does. CC 6/38/98–101 go out as a registered (RPN) or assignable
/// (NRPN) controller, once for the data entry MSB and again when an LSB refines it, as
/// [`ParameterNumbers`](crate::rpn::ParameterNumbers) reports them. Selections follow the
/// [crate's (N)RPN rules](crate::rpn), so nothing is sent for the null function. CC 0/32
/// are held and sent with the next program change, with the bank-valid bit.
///
/// The specification holds the MSB until an LSB, another MSB or a new selection arrives.
/// Sending it at once means a sender that never follows it up (an MSB alone is a whole
/// value) is still heard.
///
/// One group, 16 channels; doesn't allocate.
#[derive(Debug, Clone, Default)]
pub struct Midi1ToMidi2 {
    group: u8,
    channels: [Channel; 16],
}

impl Midi1ToMidi2 {
    /// Packets go out in `group` (0..=15).
    pub fn new(group: u8) -> Self {
        Self {
            group: group & 15,
            ..Self::default()
        }
    }

    /// One MIDI 1.0 channel message; `emit` gets the packet it completes, if any.
    pub fn translate(&mut self, bytes: [u8; 3], mut emit: impl FnMut([u32; 2])) {
        let [status, controller, value] = bytes;
        if !(0x80..0xf0).contains(&status) {
            return;
        }
        let number = status & 15;
        let (controller, value) = (controller & 0x7f, value & 0x7f);
        match status >> 4 {
            0xb => match controller {
                0 => self.channels[usize::from(number)].bank_msb = Some(value),
                32 => self.channels[usize::from(number)].bank_lsb = Some(value),
                98..=101 => {
                    let state = &mut self.channels[usize::from(number)];
                    state.selection.select(controller, value);
                    state.data_msb = None;
                }
                6 => {
                    self.channels[usize::from(number)].data_msb = Some(value);
                    self.send(number, u16::from(value) << 7, &mut emit);
                }
                38 => {
                    if let Some(msb) = self.channels[usize::from(number)].data_msb {
                        self.send(number, (u16::from(msb) << 7) | u16::from(value), &mut emit);
                    }
                }
                121 => {
                    // Reset All Controllers deselects the parameter as well.
                    let state = &mut self.channels[usize::from(number)];
                    state.selection.reset();
                    state.data_msb = None;
                    self.pass(bytes, &mut emit);
                }
                _ => self.pass(bytes, &mut emit),
            },
            0xc => {
                let state = &self.channels[usize::from(number)];
                let (flags, bank) = match (state.bank_msb, state.bank_lsb) {
                    (None, None) => (0, 0),
                    (msb, lsb) => (
                        1,
                        (u32::from(msb.unwrap_or(0)) << 8) | u32::from(lsb.unwrap_or(0)),
                    ),
                };
                emit([
                    (0x4 << 28) | (u32::from(self.group) << 24) | (u32::from(status) << 16) | flags,
                    (u32::from(controller) << 24) | bank,
                ]);
            }
            _ => self.pass(bytes, &mut emit),
        }
    }

    /// A type-2 UMP (MIDI 1.0 in a packet); other types are ignored.
    pub fn translate_ump(&mut self, word: u32, emit: impl FnMut([u32; 2])) {
        if word >> 28 == 0x2 {
            self.translate(midi1_bytes(word), emit);
        }
    }

    /// A message that translates on its own.
    fn pass(&self, bytes: [u8; 3], emit: &mut impl FnMut([u32; 2])) {
        if let Some(packet) = midi1_to_midi2(self.group, bytes) {
            emit(packet);
        }
    }

    fn send(&self, number: u8, value: u16, emit: &mut impl FnMut([u32; 2])) {
        let Some(selected) = self.channels[usize::from(number)].selection.selected() else {
            return;
        };
        let kind = if selected.registered { 0x2 } else { 0x3 };
        // The 14-bit number as a bank (its MSB) and an index (its LSB), a byte each.
        let (bank, index) = (selected.number >> 7, selected.number & 0x7f);
        emit([
            (0x4 << 28)
                | (u32::from(self.group) << 24)
                | (kind << 20)
                | (u32::from(number) << 16)
                | (u32::from(bank) << 8)
                | u32::from(index),
            scale_up(u32::from(value), 14, 32),
        ]);
    }
}

/// A MIDI 2.0 channel-voice packet as the MIDI 1.0 messages the default translation gives
/// (UMP 1.1 appendix D.2): a registered or assignable controller as its four (N)RPN
/// controllers, a program change with the bank-valid bit as bank select MSB, LSB and the
/// program, everything [`midi2_to_midi1`] converts as that one message. Messages with no
/// MIDI 1.0 form (per-note controllers and bend, relative controllers, per-note
/// management) emit nothing.
pub fn midi2_to_midi1_messages(packet: [u32; 2], mut emit: impl FnMut([u8; 3])) {
    let [word0, word1] = packet;
    if word0 >> 28 != 0x4 {
        return;
    }
    let channel = ((word0 >> 16) & 15) as u8;
    let control = |controller: u8, value: u8| [0xb0 | channel, controller, value & 0x7f];
    match (word0 >> 20) & 15 {
        kind @ (0x2 | 0x3) => {
            let number = (((word0 >> 8) & 0x7f) << 7 | (word0 & 0x7f)) as u16;
            let value = scale_down(word1, 32, 14) as u16;
            parameter_number(channel, kind == 0x2, number, value)
                .into_iter()
                .for_each(emit);
        }
        0xc if word0 & 1 != 0 => {
            emit(control(0, (word1 >> 8) as u8));
            emit(control(32, word1 as u8));
            emit([0xc0 | channel, (word1 >> 24) as u8 & 0x7f, 0]);
        }
        _ => {
            if let Some(bytes) = midi2_to_midi1(packet) {
                emit(bytes);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_midi2(words: &[u32]) -> Vec<[u32; 2]> {
        let mut translator = Midi1ToMidi2::new(0);
        let mut out = Vec::new();
        for &word in words {
            // The vectors carry the group in the packet; keep it.
            translator.group = ((word >> 24) & 15) as u8;
            translator.translate_ump(word, |packet| out.push(packet));
        }
        out
    }

    fn to_midi1(packet: [u32; 2]) -> Vec<u32> {
        let group = (packet[0] >> 24) & 15;
        let mut out = Vec::new();
        midi2_to_midi1_messages(packet, |[status, data1, data2]| {
            out.push(
                (0x2 << 28)
                    | (group << 24)
                    | (u32::from(status) << 16)
                    | (u32::from(data1) << 8)
                    | u32::from(data2),
            )
        });
        out
    }

    #[test]
    fn midi1_to_midi2_matches_the_reference_vectors() {
        let to32 = |value: u32, bits: u32| scale_up(value, bits, 32);
        assert_eq!(
            to_midi2(&[0x2090_4040]),
            [[0x4090_4000, scale_up(0x40, 7, 16) << 16]]
        );
        // Velocity 0 is a note off, with the velocity 0x8000 the specification (D.3.1)
        // gives it.
        assert_eq!(to_midi2(&[0x2393_5100]), [[0x4383_5100, 0x8000_0000]]);
        assert_eq!(
            to_midi2(&[0x2183_1020]),
            [[0x4183_1000, scale_up(0x20, 7, 16) << 16]]
        );
        assert_eq!(to_midi2(&[0x20af_7330]), [[0x40af_7300, to32(0x30, 7)]]);
        for controller in [6u32, 38, 98, 99, 100, 101, 0, 32] {
            assert!(to_midi2(&[0x20b0_0000 | (controller << 8)]).is_empty());
        }
        assert_eq!(to_midi2(&[0x29b1_017f]), [[0x49b1_0100, u32::MAX]]);
        // The specification's vectors send one controller for MSB and LSB; the MSB goes
        // out on its own first, and the LSB's packet is the vector's.
        assert_eq!(
            to_midi2(&[0x20b0_6301, 0x20b0_6223, 0x20b0_0645, 0x20b0_2667]),
            [
                [0x4030_0123, to32(0x45 << 7, 14)],
                [0x4030_0123, to32((0x45 << 7) | 0x67, 14)]
            ]
        );
        assert_eq!(
            to_midi2(&[0x20b0_6543, 0x20b0_6421, 0x20b0_0601, 0x20b0_2623]),
            [
                [0x4020_4321, to32(0x01 << 7, 14)],
                [0x4020_4321, to32((0x01 << 7) | 0x23, 14)]
            ]
        );
        assert_eq!(
            to_midi2(&[0x2bb2_0030, 0x2bb2_2010, 0x2bc2_4000, 0x20c0_1000]),
            [[0x4bc2_0001, 0x4000_3010], [0x40c0_0000, 0x1000_0000]]
        );
        assert_eq!(to_midi2(&[0x20df_3000]), [[0x40df_0000, to32(0x30, 7)]]);
        assert_eq!(
            to_midi2(&[0x20e7_4567]),
            [[0x40e7_0000, to32((0x67 << 7) | 0x45, 14)]]
        );
    }

    #[test]
    fn data_entry_without_an_lsb_is_sent_at_once() {
        // RPN 0/0 (bend range): data MSB 12 and nothing after it, as senders setting
        // whole semitones do.
        assert_eq!(
            to_midi2(&[0x20b0_6500, 0x20b0_6400, 0x20b0_060c]),
            [[0x4020_0000, scale_up(12 << 7, 14, 32)]]
        );
        // A second MSB is sent too; a new selection forgets the MSB, so a stray LSB after
        // it sends nothing.
        assert_eq!(
            to_midi2(&[
                0x20b0_6500,
                0x20b0_6400,
                0x20b0_060c,
                0x20b0_0618,
                0x20b0_6400,
                0x20b0_2601,
            ]),
            [
                [0x4020_0000, scale_up(12 << 7, 14, 32)],
                [0x4020_0000, scale_up(24 << 7, 14, 32)],
            ]
        );
        // The null function is never sent.
        assert!(to_midi2(&[0x20b0_657f, 0x20b0_647f, 0x20b0_0601, 0x20b0_2601]).is_empty());
        // NRPN 127/127 is a parameter like any other: assignable controller 127/127.
        assert_eq!(
            to_midi2(&[0x20b0_637f, 0x20b0_627f, 0x20b0_0601, 0x20b0_2601]),
            [
                [0x4030_7f7f, scale_up(1 << 7, 14, 32)],
                [0x4030_7f7f, scale_up((1 << 7) | 1, 14, 32)]
            ]
        );
        // Data entry with no selection is dropped.
        assert!(to_midi2(&[0x20b1_0601, 0x20b1_2601]).is_empty());
    }

    // (N)RPNs, then program change with bank select.
    #[test]
    fn midi2_to_midi1_matches_the_reference_vectors() {
        assert_eq!(
            to_midi1([0x4424_0123, 0x4567_89ab]),
            [0x24b4_6501, 0x24b4_6423, 0x24b4_0622, 0x24b4_2659]
        );
        assert_eq!(
            to_midi1([0x4834_7f7f, 0xffff_ffff]),
            [0x28b4_637f, 0x28b4_627f, 0x28b4_067f, 0x28b4_267f]
        );
        assert_eq!(to_midi1([0x4cc1_0000, 0x7000_4020]), [0x2cc1_7000]);
        assert_eq!(
            to_midi1([0x4bc2_0001, 0x7000_4020]),
            [0x2bb2_0040, 0x2bb2_2020, 0x2bc2_7000]
        );
        // Per-note bend has no MIDI 1.0 form.
        assert!(to_midi1([0x4060_3c00, 0x9000_0000]).is_empty());
    }

    #[test]
    fn reset_all_controllers_deselects() {
        // RPN 0 selected and a data entry MSB, then the reset.
        let packets = to_midi2(&[0x20b0_6500, 0x20b0_6400, 0x20b0_0640, 0x20b0_7900]);
        assert_eq!(
            packets,
            [[0x4020_0000, scale_up(64 << 7, 14, 32)], [0x40b0_7900, 0]]
        );
        // Data entry after the reset has no parameter to go to.
        let after = to_midi2(&[
            0x20b0_6500,
            0x20b0_6400,
            0x20b0_7900,
            0x20b0_0640,
            0x20b0_2601,
        ]);
        assert_eq!(after, [[0x40b0_7900, 0]]);
    }
}
