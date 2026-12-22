//! MIDI 1.0 messages as bytes, built and described as text: channel voice and mode
//! messages, bank-selected program changes, system common and real-time messages, and the
//! universal SysEx messages plugins send most (GM System On, master volume, MIDI Machine
//! Control, MTC full frame).
//!
//! Channel messages are `[status, data1, data2]`, the shape of
//! [`TrackEvent::Midi`](crate::file::TrackEvent::Midi); `data2` is 0 for the two-byte
//! messages (program change, channel pressure) and [`length`] says how many bytes count.
//! Channels are 0..=15 and data bytes are masked to 7 bits. Nothing allocates.

use crate::mpe::Value;

/// How many bytes a message with this status byte has (1, 2 or 3); 0 where
/// [`fixed_length`] has none.
pub const fn length(status: u8) -> usize {
    match fixed_length(status) {
        Some(length) => length,
        None => 0,
    }
}

/// How many bytes the message `status` starts has, status byte included. `None` for
/// SysEx (F0, F7), whose length is in the message, for the statuses MIDI 1.0 leaves
/// undefined (F4, F5, F9, FD), which start no message, and for data bytes (below 0x80).
pub const fn fixed_length(status: u8) -> Option<usize> {
    match status {
        0x80..=0xbf | 0xe0..=0xef | 0xf2 => Some(3),
        0xc0..=0xdf | 0xf1 | 0xf3 => Some(2),
        0xf6 | 0xf8 | 0xfa..=0xfc | 0xfe | 0xff => Some(1),
        _ => None,
    }
}

/// Whether `bytes` is exactly one message a MIDI 1.0 device can be sent: a channel or
/// system message of its status's length, or a SysEx from F0 to F7, with every data byte
/// in seven bits. A data byte with its top bit set would read as a status byte on the
/// wire and start another message there.
pub fn is_well_formed(bytes: &[u8]) -> bool {
    let seven_bit = |data: &[u8]| data.iter().all(|&byte| byte < 0x80);
    match bytes {
        [0xf0, data @ .., 0xf7] => seven_bit(data),
        [status, data @ ..] => fixed_length(*status) == Some(bytes.len()) && seven_bit(data),
        [] => false,
    }
}

/// Whether `status` begins a channel message.
pub const fn is_channel_message(status: u8) -> bool {
    matches!(status, 0x80..=0xef)
}

/// Whether `status` is a system common or real-time message MIDI 1.0 defines. F4, F5, F9
/// and FD are undefined, and F0 and F7 frame a SysEx message.
pub const fn is_system_message(status: u8) -> bool {
    status >= 0xf0 && fixed_length(status).is_some()
}

const fn channel_status(kind: u8, channel: u8) -> u8 {
    kind | (channel & 0x0f)
}

/// Note on. A velocity of 0 is a note off in MIDI 1.0, so it is sent as 1.
pub const fn note_on(channel: u8, key: u8, velocity: u8) -> [u8; 3] {
    let velocity = if velocity & 0x7f == 0 {
        1
    } else {
        velocity & 0x7f
    };
    [channel_status(0x90, channel), key & 0x7f, velocity]
}

/// Note off with a release velocity (64 when the sender has none).
pub const fn note_off(channel: u8, key: u8, velocity: u8) -> [u8; 3] {
    [channel_status(0x80, channel), key & 0x7f, velocity & 0x7f]
}

/// A value from 0..=1 in seven bits, rounded: anything outside is the nearest end, and
/// NaN is 0.
pub fn unit_to_7bit(value: f64) -> u8 {
    (value.clamp(0.0, 1.0) * 127.0).round() as u8
}

/// A seven-bit value as 0..=1: the inverse of [`unit_to_7bit`].
pub fn unit_from_7bit(value: u8) -> f64 {
    f64::from(value & 0x7f) / 127.0
}

/// [`note_on`] with a velocity from 0..=1 ([`unit_to_7bit`]): never the velocity 0 that
/// is a note off.
pub fn note_on_unit(channel: u8, key: u8, velocity: f64) -> [u8; 3] {
    note_on(channel, key, unit_to_7bit(velocity))
}

/// [`note_off`] with a release velocity from 0..=1 ([`unit_to_7bit`]).
pub fn note_off_unit(channel: u8, key: u8, velocity: f64) -> [u8; 3] {
    note_off(channel, key, unit_to_7bit(velocity))
}

/// Polyphonic key pressure (aftertouch) for one key.
pub const fn poly_pressure(channel: u8, key: u8, pressure: u8) -> [u8; 3] {
    [channel_status(0xa0, channel), key & 0x7f, pressure & 0x7f]
}

/// Control change.
pub const fn control_change(channel: u8, controller: u8, value: u8) -> [u8; 3] {
    [
        channel_status(0xb0, channel),
        controller & 0x7f,
        value & 0x7f,
    ]
}

/// Program change (two bytes).
pub const fn program_change(channel: u8, program: u8) -> [u8; 3] {
    [channel_status(0xc0, channel), program & 0x7f, 0]
}

/// Channel pressure (two bytes).
pub const fn channel_pressure(channel: u8, pressure: u8) -> [u8; 3] {
    [channel_status(0xd0, channel), pressure & 0x7f, 0]
}

/// Pitch bend from its 14-bit value (8192 is centre).
pub const fn pitch_bend(channel: u8, value: u16) -> [u8; 3] {
    let value = if value > 0x3fff { 0x3fff } else { value };
    [
        channel_status(0xe0, channel),
        (value & 0x7f) as u8,
        (value >> 7) as u8,
    ]
}

/// Pitch bend from -1..=1, converted as [`Value::from_signed`](crate::mpe::Value::from_signed)
/// does: clamped, -1 is 0, 0 is the centre, 1 is 16383.
pub fn pitch_bend_unit(channel: u8, bend: f32) -> [u8; 3] {
    pitch_bend(channel, Value::from_signed(bend).as_14bit())
}

/// The 14-bit value of a pitch bend message's data bytes.
pub const fn pitch_bend_value(message: [u8; 3]) -> u16 {
    ((message[2] as u16 & 0x7f) << 7) | (message[1] as u16 & 0x7f)
}

/// All Sound Off (CC 120): silence at once, without release tails.
pub const fn all_sound_off(channel: u8) -> [u8; 3] {
    control_change(channel, 120, 0)
}

/// Reset All Controllers (CC 121): controllers to their defaults (RP-015).
pub const fn reset_all_controllers(channel: u8) -> [u8; 3] {
    control_change(channel, 121, 0)
}

/// Local Control on or off (CC 122).
pub const fn local_control(channel: u8, on: bool) -> [u8; 3] {
    control_change(channel, 122, if on { 127 } else { 0 })
}

/// All Notes Off (CC 123): release every note, keeping release tails.
pub const fn all_notes_off(channel: u8) -> [u8; 3] {
    control_change(channel, 123, 0)
}

/// Omni mode off (CC 124) or on (CC 125).
pub const fn omni(channel: u8, on: bool) -> [u8; 3] {
    control_change(channel, if on { 125 } else { 124 }, 0)
}

/// Mono mode on (CC 126) with `channels` voices (0: as many as the receiver has).
pub const fn mono_mode(channel: u8, channels: u8) -> [u8; 3] {
    control_change(channel, 126, channels)
}

/// Poly mode on (CC 127).
pub const fn poly_mode(channel: u8) -> [u8; 3] {
    control_change(channel, 127, 0)
}

/// Bank select: CC 0 (MSB) then CC 32 (LSB) of the 14-bit `bank`. Send a program change
/// after it; the bank applies from that program change.
pub const fn bank_select(channel: u8, bank: u16) -> [[u8; 3]; 2] {
    [
        control_change(channel, 0, ((bank >> 7) & 0x7f) as u8),
        control_change(channel, 32, (bank & 0x7f) as u8),
    ]
}

/// A program in a bank: [`bank_select`] and the program change, in sending order.
pub const fn bank_program(channel: u8, bank: u16, program: u8) -> [[u8; 3]; 3] {
    let [msb, lsb] = bank_select(channel, bank);
    [msb, lsb, program_change(channel, program)]
}

/// A 14-bit controller (0..=31) as its MSB and then its LSB (the controller 32 above).
pub const fn control_change_14bit(channel: u8, controller: u8, value: u16) -> [[u8; 3]; 2] {
    let controller = controller & 0x1f;
    [
        control_change(channel, controller, ((value >> 7) & 0x7f) as u8),
        control_change(channel, controller + 32, (value & 0x7f) as u8),
    ]
}

/// MIDI Time Code quarter frame: `piece` 0..=7, `value` its four bits.
pub const fn mtc_quarter_frame(piece: u8, value: u8) -> [u8; 3] {
    [0xf1, ((piece & 7) << 4) | (value & 0x0f), 0]
}

/// Song position pointer, in sixteenth notes (MIDI beats) from the start (14 bits).
pub const fn song_position(sixteenths: u16) -> [u8; 3] {
    [
        0xf2,
        (sixteenths & 0x7f) as u8,
        ((sixteenths >> 7) & 0x7f) as u8,
    ]
}

/// Song select.
pub const fn song_select(song: u8) -> [u8; 3] {
    [0xf3, song & 0x7f, 0]
}

/// Tune request (F6): analogue synthesisers retune their oscillators.
pub const TUNE_REQUEST: [u8; 3] = [0xf6, 0, 0];
/// Timing clock (F8), sent 24 times per quarter note.
pub const TIMING_CLOCK: [u8; 3] = [0xf8, 0, 0];
/// Start (FA): play from the beginning of the song.
pub const START: [u8; 3] = [0xfa, 0, 0];
/// Continue (FB): play on from where the song stopped.
pub const CONTINUE: [u8; 3] = [0xfb, 0, 0];
/// Stop (FC).
pub const STOP: [u8; 3] = [0xfc, 0, 0];
/// Active sensing (FE): once a receiver has seen one, 300 ms of silence means the connection
/// is lost.
pub const ACTIVE_SENSING: [u8; 3] = [0xfe, 0, 0];
/// System reset (FF): back to power-up state.
pub const SYSTEM_RESET: [u8; 3] = [0xff, 0, 0];

/// The SysEx device ID that addresses every device.
pub const ALL_DEVICES: u8 = 0x7f;

/// General MIDI System On (universal non-real-time).
pub const fn gm_system_on(device: u8) -> [u8; 6] {
    [0xf0, 0x7e, device & 0x7f, 0x09, 0x01, 0xf7]
}

/// General MIDI System Off.
pub const fn gm_system_off(device: u8) -> [u8; 6] {
    [0xf0, 0x7e, device & 0x7f, 0x09, 0x02, 0xf7]
}

/// Master volume (universal real-time device control), 14 bits.
pub const fn master_volume(device: u8, volume: u16) -> [u8; 8] {
    [
        0xf0,
        0x7f,
        device & 0x7f,
        0x04,
        0x01,
        (volume & 0x7f) as u8,
        ((volume >> 7) & 0x7f) as u8,
        0xf7,
    ]
}

/// MIDI Machine Control commands (MMC, universal real-time sub-ID 6).
pub mod mmc {
    /// Stop the transport (0x01).
    pub const STOP: u8 = 0x01;
    /// Play from the current position (0x02).
    pub const PLAY: u8 = 0x02;
    /// Play once the transport has finished locating (0x03).
    pub const DEFERRED_PLAY: u8 = 0x03;
    /// Fast forward (0x04).
    pub const FAST_FORWARD: u8 = 0x04;
    /// Rewind (0x05).
    pub const REWIND: u8 = 0x05;
    /// Start recording on the armed tracks: punch in (0x06).
    pub const RECORD_STROBE: u8 = 0x06;
    /// Stop recording and keep playing: punch out (0x07).
    pub const RECORD_EXIT: u8 = 0x07;
    /// Pause with recording armed (0x08).
    pub const RECORD_PAUSE: u8 = 0x08;
    /// Pause playback (0x09).
    pub const PAUSE: u8 = 0x09;
}

/// A MIDI Machine Control command ([`mmc`]) to `device`.
pub const fn mmc_command(device: u8, command: u8) -> [u8; 6] {
    [0xf0, 0x7f, device & 0x7f, 0x06, command & 0x7f, 0xf7]
}

/// The MMC command in a message, if it is one.
pub fn parse_mmc(sysex: &[u8]) -> Option<u8> {
    match *sysex {
        [0xf0, 0x7f, _, 0x06, command, 0xf7] => Some(command),
        _ => None,
    }
}

/// MIDI Time Code frame rates (the two top bits of the hours byte).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MtcRate {
    /// 24 frames per second (film).
    Fps24 = 0,
    /// 25 frames per second (PAL video).
    Fps25 = 1,
    /// 29.97 frames per second, drop-frame (NTSC colour video).
    Fps30Drop = 2,
    /// 30 frames per second, non-drop.
    Fps30 = 3,
}

/// An MTC full-frame message (universal real-time sub-ID 1): where the timecode is now.
pub const fn mtc_full_frame(
    rate: MtcRate,
    hours: u8,
    minutes: u8,
    seconds: u8,
    frames: u8,
) -> [u8; 10] {
    [
        0xf0,
        0x7f,
        ALL_DEVICES,
        0x01,
        0x01,
        ((rate as u8) << 5) | (hours & 0x1f),
        minutes & 0x3f,
        seconds & 0x3f,
        frames & 0x1f,
        0xf7,
    ]
}

/// A readable description of a channel or system message, for logs and MIDI monitors
/// (`"Note on C4 velocity 100, channel 1"`; channels shown 1..=16, middle C as C4). Writes
/// through `Display`, so it doesn't allocate unless you collect it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Describe(pub [u8; 3]);

impl std::fmt::Display for Describe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use crate::names::{Accidentals, controller_name, octave, pitch_class};
        let [status, data1, data2] = self.0;
        let channel = (status & 0x0f) + 1;
        let note = |f: &mut std::fmt::Formatter<'_>, key: u8| {
            write!(
                f,
                "{}{}",
                pitch_class(key, Accidentals::Sharps),
                octave(key, 4)
            )
        };
        match status & 0xf0 {
            0x90 if data2 > 0 => {
                f.write_str("Note on ")?;
                note(f, data1)?;
                write!(f, " velocity {data2}, channel {channel}")
            }
            0x80 | 0x90 => {
                f.write_str("Note off ")?;
                note(f, data1)?;
                write!(f, " velocity {data2}, channel {channel}")
            }
            0xa0 => {
                f.write_str("Aftertouch ")?;
                note(f, data1)?;
                write!(f, " {data2}, channel {channel}")
            }
            0xb0 => match controller_name(data1) {
                Some(name) => write!(f, "{name} ({data1}) {data2}, channel {channel}"),
                None => write!(f, "Controller {data1} {data2}, channel {channel}"),
            },
            0xc0 => write!(f, "Program change {data1}, channel {channel}"),
            0xd0 => write!(f, "Channel pressure {data1}, channel {channel}"),
            0xe0 => write!(
                f,
                "Pitch bend {}, channel {channel}",
                pitch_bend_value(self.0)
            ),
            _ => match status {
                0xf1 => write!(f, "MTC quarter frame {} {}", data1 >> 4, data1 & 0x0f),
                0xf2 => write!(
                    f,
                    "Song position {}",
                    (u16::from(data2 & 0x7f) << 7) | u16::from(data1 & 0x7f)
                ),
                0xf3 => write!(f, "Song select {data1}"),
                0xf6 => f.write_str("Tune request"),
                0xf8 => f.write_str("Clock"),
                0xfa => f.write_str("Start"),
                0xfb => f.write_str("Continue"),
                0xfc => f.write_str("Stop"),
                0xfe => f.write_str("Active sensing"),
                0xff => f.write_str("Reset"),
                _ => write!(f, "{status:02X} {data1:02X} {data2:02X}"),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_and_mode_messages() {
        assert_eq!(note_on(2, 60, 100), [0x92, 60, 100]);
        assert_eq!(
            note_on(0, 60, 0),
            [0x90, 60, 1],
            "never a disguised note off"
        );
        assert_eq!(note_off(15, 200, 64), [0x8f, 72, 64], "7-bit data");
        assert_eq!(unit_to_7bit(0.5), 64);
        assert_eq!(unit_to_7bit(7.0), 127);
        assert_eq!(unit_to_7bit(-1.0), 0);
        assert_eq!(unit_to_7bit(f64::NAN), 0);
        assert_eq!(note_on_unit(2, 60, 1.0), [0x92, 60, 127]);
        assert_eq!(
            note_on_unit(2, 60, 0.001),
            [0x92, 60, 1],
            "never a note off"
        );
        assert_eq!(note_off_unit(2, 60, 0.0), [0x82, 60, 0]);
        assert_eq!(poly_pressure(1, 61, 5), [0xa1, 61, 5]);
        assert_eq!(control_change(0, 7, 100), [0xb0, 7, 100]);
        assert_eq!(program_change(3, 12), [0xc3, 12, 0]);
        assert_eq!(channel_pressure(3, 99), [0xd3, 99, 0]);
        assert_eq!(pitch_bend(0, 8192), [0xe0, 0, 64]);
        assert_eq!(pitch_bend(0, 0xffff), [0xe0, 0x7f, 0x7f], "clamped");
        assert_eq!(pitch_bend_unit(0, 0.0), [0xe0, 0, 64]);
        assert_eq!(pitch_bend_value(pitch_bend_unit(0, 1.0)), 16383);
        assert_eq!(pitch_bend_value(pitch_bend_unit(0, -1.0)), 0);
        assert_eq!(pitch_bend_value(pitch_bend_unit(0, f32::NAN)), 8192);
        assert_eq!(all_sound_off(1), [0xb1, 120, 0]);
        assert_eq!(reset_all_controllers(1), [0xb1, 121, 0]);
        assert_eq!(local_control(1, true), [0xb1, 122, 127]);
        assert_eq!(all_notes_off(1), [0xb1, 123, 0]);
        assert_eq!(omni(0, false), [0xb0, 124, 0]);
        assert_eq!(omni(0, true), [0xb0, 125, 0]);
        assert_eq!(mono_mode(0, 4), [0xb0, 126, 4]);
        assert_eq!(poly_mode(0), [0xb0, 127, 0]);
        assert_eq!(
            bank_program(4, (2 << 7) | 5, 9),
            [[0xb4, 0, 2], [0xb4, 32, 5], [0xc4, 9, 0]]
        );
        assert_eq!(
            control_change_14bit(0, 1, 0x3fff),
            [[0xb0, 1, 0x7f], [0xb0, 33, 0x7f]]
        );
        assert_eq!(length(0x90), 3);
        assert_eq!(length(0xc5), 2);
        assert_eq!(length(0xd0), 2);
        assert_eq!(length(0xf2), 3);
        assert_eq!(length(0xf1), 2);
        assert_eq!(length(0xf8), 1);
        assert_eq!(length(0xf0), 0);
        assert_eq!(length(0x40), 0);
    }

    #[test]
    fn seven_bit_values_round_trip_through_the_unit_range() {
        assert_eq!(unit_from_7bit(0), 0.0);
        assert_eq!(unit_from_7bit(127), 1.0);
        assert_eq!(unit_from_7bit(0xff), 1.0, "the top bit is not data");
        for value in 0..=127 {
            assert_eq!(unit_to_7bit(unit_from_7bit(value)), value);
        }
    }

    #[test]
    fn undefined_statuses_start_no_message() {
        for status in [0xf4, 0xf5, 0xf9, 0xfd] {
            assert_eq!(fixed_length(status), None, "{status:#x}");
            assert_eq!(length(status), 0, "{status:#x}");
            assert!(!is_system_message(status), "{status:#x}");
        }
        for status in 0x80..=0xff_u8 {
            assert_eq!(
                fixed_length(status).is_some(),
                is_channel_message(status) || is_system_message(status),
                "{status:#x}"
            );
        }
        assert_eq!(fixed_length(0xf6), Some(1));
        assert_eq!(fixed_length(0xf7), None);
    }

    #[test]
    fn only_one_whole_message_with_seven_bit_data_is_well_formed() {
        for message in [
            &[0x90, 60, 100][..],
            &[0xc3, 7],
            &[0xf8],
            &[0xf2, 0x10, 0x20],
            &[0xf0, 0xf7],
            &[0xf0, 0x7e, 0x7f, 0x06, 0x01, 0xf7],
        ] {
            assert!(is_well_formed(message), "{message:02x?}");
        }
        for message in [
            &[][..],
            // Data with no status, a message cut short, one with bytes after it.
            &[0x40],
            &[0x90, 60],
            &[0x90, 60, 100, 62],
            &[0xc3, 7, 0],
            // A data byte with its top bit set, in a short message and in a SysEx.
            &[0x90, 0x80, 100],
            &[0xb0, 7, 0xff],
            &[0xf0, 1, 0x81, 0xf7],
            // A SysEx with no end, an end with no start, an undefined status.
            &[0xf0, 1, 2, 3],
            &[0xf7],
            &[0xf4],
            &[0xfd],
        ] {
            assert!(!is_well_formed(message), "{message:02x?}");
        }
    }

    #[test]
    fn system_and_universal_messages() {
        assert_eq!(song_position(0x81), [0xf2, 0x01, 0x01]);
        assert_eq!(mtc_quarter_frame(7, 0x13), [0xf1, 0x73, 0]);
        assert_eq!(song_select(3), [0xf3, 3, 0]);
        assert_eq!(gm_system_on(ALL_DEVICES), [0xf0, 0x7e, 0x7f, 9, 1, 0xf7]);
        assert_eq!(gm_system_off(0), [0xf0, 0x7e, 0, 9, 2, 0xf7]);
        assert_eq!(
            master_volume(ALL_DEVICES, 0x3fff),
            [0xf0, 0x7f, 0x7f, 4, 1, 0x7f, 0x7f, 0xf7]
        );
        let play = mmc_command(ALL_DEVICES, mmc::PLAY);
        assert_eq!(play, [0xf0, 0x7f, 0x7f, 6, 2, 0xf7]);
        assert_eq!(parse_mmc(&play), Some(mmc::PLAY));
        assert_eq!(parse_mmc(&gm_system_on(0)), None);
        assert_eq!(
            mtc_full_frame(MtcRate::Fps25, 1, 2, 3, 4),
            [0xf0, 0x7f, 0x7f, 1, 1, 0x21, 2, 3, 4, 0xf7]
        );
    }

    #[test]
    fn descriptions() {
        let text = |bytes| Describe(bytes).to_string();
        assert_eq!(
            text(note_on(0, 60, 100)),
            "Note on C4 velocity 100, channel 1"
        );
        assert_eq!(text([0x91, 61, 0]), "Note off C#4 velocity 0, channel 2");
        assert_eq!(
            text(control_change(15, 64, 127)),
            "Sustain Pedal (64) 127, channel 16"
        );
        assert_eq!(text(control_change(0, 3, 1)), "Controller 3 1, channel 1");
        assert_eq!(text(pitch_bend(0, 8192)), "Pitch bend 8192, channel 1");
        assert_eq!(text(program_change(0, 5)), "Program change 5, channel 1");
        assert_eq!(text(TIMING_CLOCK), "Clock");
        assert_eq!(text(song_position(16)), "Song position 16");
    }
}
