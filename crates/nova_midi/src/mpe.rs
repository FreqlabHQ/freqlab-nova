//! Sending MPE: the MIDI a plugin needs to drive an MPE synth downstream (zone
//! configuration, a member channel for each note, 14-bit expression values), merge several
//! MPE sources into one stream, or set another device's pitch-bend range.

pub use crate::rpn::{null_parameter, parameter_number};

/// RPN 0 on `channel`: pitch-bend range in semitones and cents (cents 0..=99).
pub fn pitch_bend_range(channel: u8, semitones: u8, cents: u8) -> [[u8; 3]; 4] {
    parameter_number(
        channel,
        true,
        0,
        (u16::from(semitones & 0x7f) << 7) | u16::from(cents.min(99)),
    )
}

/// An MPE zone: which end of the channels it takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zone {
    /// Master channel 1 (index 0), members upward from channel 2.
    Lower,
    /// Master channel 16 (index 15), members downward from channel 15.
    Upper,
}

impl Zone {
    /// The zone's master channel (0 or 15).
    pub const fn master(self) -> u8 {
        match self {
            Zone::Lower => 0,
            Zone::Upper => 15,
        }
    }
}

/// The MPE Configuration Message for `zone` with `members` channels (0 turns the zone
/// off, 15 takes every channel): RPN 6 on the zone's master channel.
pub fn configure_zone(zone: Zone, members: u8) -> [[u8; 3]; 4] {
    parameter_number(zone.master(), true, 6, u16::from(members.min(15)) << 7)
}

/// Picks member channels for outgoing MPE notes. A note goes to a channel with nothing
/// sounding, the one used longest ago, so each note gets its own bend and pressure; when
/// every channel is busy it shares the one with the fewest notes. A key played again goes
/// to the channel it last used if that's free. Allocates in `new` only.
#[derive(Debug, Clone)]
pub struct ChannelAssigner {
    /// Member channels, in order.
    channels: Vec<u8>,
    /// Per member channel: notes sounding, the last key, and when it was last used.
    busy: Vec<u8>,
    last_key: Vec<Option<u8>>,
    last_used: Vec<u64>,
    clock: u64,
}

impl ChannelAssigner {
    /// For `zone` with `members` member channels (1..=15).
    pub fn new(zone: Zone, members: u8) -> Self {
        let members = members.clamp(1, 15);
        let channels: Vec<u8> = match zone {
            Zone::Lower => (1..=members).collect(),
            Zone::Upper => (15 - members..15).rev().collect(),
        };
        let count = channels.len();
        Self {
            channels,
            busy: vec![0; count],
            last_key: vec![None; count],
            last_used: vec![0; count],
            clock: 0,
        }
    }

    /// The channel for a new note on `key`.
    pub fn note_on(&mut self, key: u8) -> u8 {
        self.clock += 1;
        let free = |index: &usize| self.busy[*index] == 0;
        let index = (0..self.channels.len())
            .find(|index| free(index) && self.last_key[*index] == Some(key))
            .or_else(|| {
                (0..self.channels.len())
                    .filter(free)
                    .min_by_key(|&index| self.last_used[index])
            })
            .unwrap_or_else(|| {
                (0..self.channels.len())
                    .min_by_key(|&index| (self.busy[index], self.last_used[index]))
                    .unwrap_or(0)
            });
        self.busy[index] = self.busy[index].saturating_add(1);
        self.last_key[index] = Some(key);
        self.last_used[index] = self.clock;
        self.channels[index]
    }

    /// A note on `channel` ended.
    pub fn note_off(&mut self, channel: u8) {
        if let Some(index) = self.channels.iter().position(|&c| c == channel) {
            self.busy[index] = self.busy[index].saturating_sub(1);
        }
    }

    /// Forgets every sounding note.
    pub fn reset(&mut self) {
        self.busy.fill(0);
    }
}

/// Both zones in one go: the lower zone with `lower` members, then the upper with `upper`
/// (0 switches a zone off). The upper zone is configured last, so when the two overlap the
/// receiver shrinks the lower one, as MPE says.
pub fn configure_zones(lower: u8, upper: u8) -> [[u8; 3]; 8] {
    let [a, b, c, d] = configure_zone(Zone::Lower, lower);
    let [e, f, g, h] = configure_zone(Zone::Upper, upper);
    [a, b, c, d, e, f, g, h]
}

/// Merges MPE from several sources into one zone: a source keeps its member channel while
/// it's free, and a note from another source on a channel already in use moves to a free
/// member channel, or the one used longest ago. The source that channel is taken from
/// still has a note sounding there, so its note off (and the expression it sends until
/// then) keeps going to that channel. A note off from a source that holds no channel
/// passes unchanged and takes none. Messages on the master channel and system messages
/// pass unchanged; All Notes Off or Reset All Controllers on the master channel forgets
/// the source. Doesn't allocate.
#[derive(Debug, Clone)]
pub struct ChannelRemapper {
    /// The first member channel; the rest follow it, away from the master channel.
    first: u8,
    /// How many member channels the zone has.
    members: u8,
    zone: Zone,
    /// Per channel: the source and original channel it carries (`source << 4 | channel`).
    owner: [Option<u64>; 16],
    /// Per channel: the owner it was last taken from, until that owner's note off.
    displaced: [Option<u64>; 16],
    last_used: [u64; 16],
    counter: u64,
}

impl ChannelRemapper {
    /// For `zone` with `members` member channels (1..=15).
    pub fn new(zone: Zone, members: u8) -> Self {
        let members = members.clamp(1, 15);
        Self {
            first: match zone {
                Zone::Lower => 1,
                Zone::Upper => 14,
            },
            members,
            zone,
            owner: [None; 16],
            displaced: [None; 16],
            last_used: [0; 16],
            counter: 0,
        }
    }

    fn channels(&self) -> impl Iterator<Item = u8> + use<> {
        let (first, members, zone) = (self.first, self.members, self.zone);
        (0..members).map(move |index| match zone {
            Zone::Lower => first + index,
            Zone::Upper => first - index,
        })
    }

    fn is_member(&self, channel: u8) -> bool {
        self.channels().any(|member| member == channel)
    }

    /// Rewrites the channel of `bytes` (a MIDI 1.0 message from `source`) if it has to
    /// move.
    pub fn remap(&mut self, source: u32, bytes: &mut [u8; 3]) {
        let status = bytes[0];
        if !(0x80..0xf0).contains(&status) {
            return;
        }
        let channel = status & 15;
        if channel == self.zone.master() {
            if status & 0xf0 == 0xb0 && matches!(bytes[1], 121 | 123) {
                self.owner
                    .iter_mut()
                    .chain(&mut self.displaced)
                    .filter(|owner| owner.is_some_and(|id| id >> 4 == u64::from(source)))
                    .for_each(|owner| *owner = None);
            }
            return;
        }
        if !self.is_member(channel) {
            return;
        }
        self.counter += 1;
        let id = (u64::from(source) << 4) | u64::from(channel);
        let note_on = status & 0xf0 == 0x90 && bytes[2] != 0;
        let note_off = status & 0xf0 == 0x80 || (status & 0xf0 == 0x90 && bytes[2] == 0);
        let held_in = |holders: &[Option<u64>; 16]| {
            std::iter::once(channel)
                .chain(self.channels())
                .find(|&member| holders[usize::from(member)] == Some(id))
        };
        let target = if let Some(member) = held_in(&self.owner) {
            if note_off {
                self.owner[usize::from(member)] = None;
            } else {
                self.last_used[usize::from(member)] = self.counter;
            }
            member
        } else if let Some(member) = held_in(&self.displaced).filter(|_| !note_on) {
            // Its channel was taken while its note sounded: what belongs to that note
            // goes where the note is. A new note takes a channel of its own instead.
            if note_off {
                self.displaced[usize::from(member)] = None;
            }
            member
        } else if note_off {
            // Nothing of this source's is sounding on another channel: the note off
            // stays where it is, and holds no channel afterwards.
            channel
        } else {
            let target = if self.owner[usize::from(channel)].is_none() {
                channel
            } else {
                self.channels()
                    .find(|&member| self.owner[usize::from(member)].is_none())
                    .unwrap_or_else(|| {
                        self.channels()
                            .min_by_key(|&member| self.last_used[usize::from(member)])
                            .unwrap_or(channel)
                    })
            };
            if let Some(previous) = self.owner[usize::from(target)].replace(id) {
                self.displaced[usize::from(target)] = Some(previous);
            }
            self.last_used[usize::from(target)] = self.counter;
            target
        };
        bytes[0] = (status & 0xf0) | target;
    }

    /// Forgets every source.
    pub fn reset(&mut self) {
        self.owner = [None; 16];
        self.displaced = [None; 16];
    }
}

/// An MPE expression value at 14-bit resolution, convertible to and from 7-bit MIDI and
/// normalised floats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Value(u16);

impl Value {
    /// 0, the bottom of the range.
    pub const MIN: Value = Value(0);
    /// 8192, the rest position of a bipolar value (no pitch bend).
    pub const CENTRE: Value = Value(8192);
    /// 16383, the top of the range.
    pub const MAX: Value = Value(16383);

    /// From a 7-bit MIDI value, as the top seven bits (64 is the centre).
    pub fn from_7bit(value: u8) -> Self {
        Self(u16::from(value & 0x7f) << 7)
    }

    /// From a 14-bit MIDI value (a pitch bend's, say).
    pub fn from_14bit(value: u16) -> Self {
        Self(value & 0x3fff)
    }

    /// From -1..=1 (pitch bend), clamped: -1 is [`MIN`](Self::MIN), 0 is
    /// [`CENTRE`](Self::CENTRE) and 1 is [`MAX`](Self::MAX), each half scaled to its own
    /// range (8192 steps down, 8191 up). Not a number is the centre.
    pub fn from_signed(value: f32) -> Self {
        if value.is_nan() {
            return Self::CENTRE;
        }
        let value = value.clamp(-1.0, 1.0);
        Self(if value < 0.0 {
            (8192.0 * (1.0 + value)).round() as u16
        } else {
            (8192.0 + 8191.0 * value).round() as u16
        })
    }

    /// From 0..=1 (pressure, timbre), clamped. Not a number is 0.
    pub fn from_unsigned(value: f32) -> Self {
        if value.is_nan() {
            return Self::MIN;
        }
        Self((value.clamp(0.0, 1.0) * 16383.0).round() as u16)
    }

    /// The top seven bits.
    pub fn as_7bit(self) -> u8 {
        (self.0 >> 7) as u8
    }

    /// The 14-bit value.
    pub fn as_14bit(self) -> u16 {
        self.0
    }

    /// As -1..=1 with the centre at 0: the inverse of [`from_signed`](Self::from_signed).
    pub fn as_signed(self) -> f32 {
        if self.0 < 8192 {
            f32::from(self.0) / 8192.0 - 1.0
        } else {
            f32::from(self.0 - 8192) / 8191.0
        }
    }

    /// As 0..=1.
    pub fn as_unsigned(self) -> f32 {
        f32::from(self.0) / 16383.0
    }
}

/// The frequency of `key` bent by `bend` (as pitch bend: [`Value::as_signed`] of the
/// range) over `bend_range` semitones, with A4 (key 69) at `a4` Hz.
pub fn frequency(key: u8, bend: Value, bend_range: f32, a4: f32) -> f32 {
    let semitones = f32::from(key) - 69.0 + bend.as_signed() * bend_range;
    a4 * (semitones / 12.0).exp2()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bend_range_and_zone_configuration_are_registered_parameters() {
        let range = pitch_bend_range(1, 48, 50);
        assert_eq!(range[..2], [[0xb1, 101, 0], [0xb1, 100, 0]]);
        assert_eq!(range[2], [0xb1, 6, 48]);
        assert_eq!(range[3], [0xb1, 38, 50]);
        assert_eq!(configure_zone(Zone::Upper, 7)[1], [0xbf, 100, 6]);
        assert_eq!(configure_zone(Zone::Upper, 7)[2], [0xbf, 6, 7]);
    }

    // Channels are 0-based.
    #[test]
    fn several_sources_keep_their_notes_apart_in_one_zone() {
        let mut remapper = ChannelRemapper::new(Zone::Lower, 15);
        for channel in 1..16u8 {
            let mut on = [0x90 | channel, 60, 100];
            remapper.remap(0, &mut on);
            assert_eq!(on[0] & 15, channel, "the first source keeps its channels");
        }
        let mut on = [0x91, 60, 100];
        remapper.remap(1, &mut on);
        assert_eq!(on[0] & 15, 1, "onto the channel used longest ago");
        let mut on = [0x91, 60, 100];
        remapper.remap(2, &mut on);
        assert_eq!(on[0] & 15, 2);
        let mut off = [0x81, 60, 0];
        remapper.remap(2, &mut off);
        assert_eq!(off[0], 0x82, "the source's later messages follow it");
        let mut upper = ChannelRemapper::new(Zone::Upper, 15);
        for channel in (0..15u8).rev() {
            let mut on = [0x90 | channel, 60, 100];
            upper.remap(0, &mut on);
            assert_eq!(on[0] & 15, channel);
        }
        let mut on = [0x9e, 60, 100];
        upper.remap(1, &mut on);
        assert_eq!(on[0] & 15, 14);
        let mut on = [0x9e, 60, 100];
        upper.remap(2, &mut on);
        assert_eq!(on[0] & 15, 13);
        // The master channel passes; its All Notes Off forgets the source.
        let mut master = [0xb0, 123, 0];
        remapper.remap(2, &mut master);
        assert_eq!(master, [0xb0, 123, 0]);
        let mut again = [0x92, 60, 100];
        remapper.remap(2, &mut again);
        assert_eq!(again[0], 0x92, "freed by the third source's note off");
        assert_eq!(
            configure_zones(7, 7)[6..],
            [[0xbf, 6, 7], [0xbf, 38, 0]],
            "the upper zone last"
        );
    }

    /// `bytes` from `source` through the remapper: the status byte that comes out.
    fn remapped(remapper: &mut ChannelRemapper, source: u32, mut bytes: [u8; 3]) -> u8 {
        remapper.remap(source, &mut bytes);
        bytes[0]
    }

    #[test]
    fn a_note_whose_channel_was_taken_still_gets_its_note_off_there() {
        let mut remapper = ChannelRemapper::new(Zone::Lower, 2);
        // Three sources each play a note on channel 2 (index 1) of a two-member zone: the
        // first keeps it, the second moves to the free one, the third takes the first's.
        assert_eq!(remapped(&mut remapper, 0, [0x91, 60, 100]), 0x91);
        assert_eq!(remapped(&mut remapper, 1, [0x91, 64, 100]), 0x92);
        assert_eq!(remapped(&mut remapper, 2, [0x91, 67, 100]), 0x91);
        // The first source's bend and note off follow its note, which sounds on index 1.
        assert_eq!(remapped(&mut remapper, 0, [0xe1, 0, 80]), 0xe1);
        assert_eq!(remapped(&mut remapper, 0, [0x81, 60, 0]), 0x81);
        // Neither took a channel: the other two still own theirs.
        assert_eq!(remapped(&mut remapper, 1, [0x81, 64, 0]), 0x82);
        assert_eq!(remapped(&mut remapper, 2, [0x81, 67, 0]), 0x81);
    }

    #[test]
    fn a_note_off_from_a_source_with_no_channel_claims_none() {
        let mut remapper = ChannelRemapper::new(Zone::Lower, 2);
        // A stray note off (its note on came before the remapper was reset, say).
        assert_eq!(remapped(&mut remapper, 0, [0x81, 60, 0]), 0x81);
        assert_eq!(remapped(&mut remapper, 0, [0x91, 60, 0]), 0x91);
        // The channel is still free: another source's note stays on it.
        assert_eq!(remapped(&mut remapper, 1, [0x91, 64, 100]), 0x91);
        // A one-member zone: the taken channel's first note ends, then the taker's, and
        // the channel is free for a third source rather than held by a note off.
        let mut single = ChannelRemapper::new(Zone::Lower, 1);
        assert_eq!(remapped(&mut single, 0, [0x91, 60, 100]), 0x91);
        assert_eq!(remapped(&mut single, 1, [0x91, 64, 100]), 0x91);
        assert_eq!(remapped(&mut single, 1, [0x81, 64, 0]), 0x81);
        assert_eq!(remapped(&mut single, 0, [0x81, 60, 0]), 0x81);
        assert_eq!(single.owner, [None; 16]);
        assert_eq!(single.displaced, [None; 16]);
    }

    #[test]
    fn values_convert_with_exact_ends_and_centre() {
        assert_eq!(Value::from_7bit(64), Value::CENTRE);
        assert_eq!(Value::from_7bit(127).as_14bit(), 16256);
        assert_eq!(Value::from_signed(-1.0), Value::MIN);
        assert_eq!(Value::from_signed(0.0), Value::CENTRE);
        assert_eq!(Value::from_signed(1.0), Value::MAX);
        assert_eq!(Value::from_unsigned(1.0), Value::MAX);
        assert_eq!(Value::MAX.as_signed(), 1.0);
        assert_eq!(Value::MIN.as_signed(), -1.0);
        assert_eq!(Value::CENTRE.as_7bit(), 64);
        assert!((Value::from_unsigned(0.25).as_unsigned() - 0.25).abs() < 1e-4);
        // Not a number: no bend and no pressure, never full bend down.
        assert_eq!(Value::from_signed(f32::NAN), Value::CENTRE);
        assert_eq!(Value::from_unsigned(f32::NAN), Value::MIN);
        // The pitch bend message is built from the same conversion.
        for step in -100..=100 {
            let bend = step as f32 / 100.0;
            assert_eq!(
                crate::message::pitch_bend_value(crate::message::pitch_bend_unit(0, bend)),
                Value::from_signed(bend).as_14bit(),
                "{bend}"
            );
        }
        assert!((frequency(69, Value::CENTRE, 48.0, 440.0) - 440.0).abs() < 1e-3);
        // A quarter up of 48 semitones: an octave.
        let quarter = Value::from_signed(0.25);
        assert!((frequency(69, quarter, 48.0, 440.0) - 880.0).abs() < 0.2);
    }

    #[test]
    fn channels_are_spread_then_shared() {
        let mut assigner = ChannelAssigner::new(Zone::Lower, 3);
        let a = assigner.note_on(60);
        let b = assigner.note_on(64);
        let c = assigner.note_on(67);
        let mut distinct = [a, b, c];
        distinct.sort();
        assert_eq!(distinct, [1, 2, 3], "one note per channel");
        // All busy: the fourth shares the least-recently used.
        let d = assigner.note_on(72);
        assert_eq!(d, a);
        // A released channel is reused; the same key goes back to its channel.
        assigner.note_off(b);
        assert_eq!(assigner.note_on(64), b);
        let upper = ChannelAssigner::new(Zone::Upper, 2).note_on(60);
        assert_eq!(upper, 14, "the upper zone counts down from channel 15");
    }
}
