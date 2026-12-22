//! MIDI helpers: controller numbers, note names and value conversions.
//! `EventKind::Control` values are 0..=1 (the 7-bit value / 127).
//!
//! - [`ParameterNumbers`]: RPN/NRPN detection from controllers.
//! - [`ump`]: MIDI 2.0 Universal MIDI Packets, MIDI 1.0 ↔ 2.0 value scaling, UMP stream
//!   messages, and a byte stream reader.
//! - [`ci`]: MIDI-CI messages, a responder and an initiator; [`state`] tracks the MIDI
//!   state process inquiry reports.
//! - [`file`](mod@file): Standard MIDI Files, read and written, with the tempo map;
//!   [`file::sequence`] edits a track.
//! - [`message`]: MIDI 1.0 messages built as bytes and described as text.
//! - [`names`]: note names with flats and any octave numbering ([`note_name_with`]),
//!   General MIDI instrument and percussion names, controller names.

mod support;

pub use nova_dsp::pitch::{hz_to_note, note_to_hz};
pub use nova_midi::ci::PropertyStatus;
pub use nova_midi::names::Accidentals;
pub use nova_midi::{
    ParameterNumberChange, ParameterNumbers, ci, file, message, mpe, names, state, ump,
};
#[cfg(not(target_family = "wasm"))]
pub(crate) use support::PropertyHooks;
pub use support::{MidiCiHandler, MidiCiSupport};

/// MIDI-CI that Nova answers for a plugin ([`Dsp::MIDI_CI`](crate::Dsp::MIDI_CI)): a
/// [`ci::Responder`] with this device identity and these profiles, run by Nova. It
/// answers:
///
/// - discovery;
/// - profile inquiries and profile on/off (the DSP hears about changes in
///   [`MidiCiHandler::profile_changed`]);
/// - profile details inquiries ([`MidiCiHandler::profile_details`]);
/// - endpoint inquiries (with a product instance ID);
/// - property exchange for [`properties`](Self::properties): gets and sets through
///   [`MidiCiHandler::property`] and [`MidiCiHandler::set_property`], with subscribers
///   updated after each set and on
///   [`Block::notify_midi_ci_property`](crate::Block::notify_midi_ci_property);
/// - with `process_inquiry`, MIDI message reports from a [`state::MidiState`] Nova keeps of
///   the MIDI the plugin received.
///
/// The responder runs on the plugin's background worker, not the audio thread (its
/// property and NAK paths may allocate): replies go out at the start of a block within
/// about 50 ms. A property set is applied on the main thread, which owns the plugin data,
/// and answered from there; later requests wait for it. Reports are built on the audio
/// thread from the state, without allocating, and go out in order: the reply, the
/// report's MIDI, the end.
#[derive(Debug, Clone, Copy)]
pub struct MidiCi {
    /// Manufacturer SysEx ID, family, model and revision, as discovery reports them.
    pub device: ci::DeviceInfo,
    /// Profiles the plugin supports, all off until an initiator turns them on.
    pub profiles: &'static [ci::Profile],
    /// Answer process inquiry (MIDI message reports).
    pub process_inquiry: bool,
    /// Product instance ID for endpoint inquiries (ASCII, at most 16 bytes); empty to
    /// NAK them.
    pub product_instance_id: &'static str,
    /// Property exchange resources the plugin serves besides `ResourceList` and
    /// `DeviceInfo` (names as a `ResourceList` lists them; custom ones start with `X-`).
    /// Empty (the default): no property exchange. At most 64.
    pub properties: &'static [&'static str],
}

/// What [`MidiCiHandler::property`] answers from.
#[derive(Debug, Clone, Copy)]
pub struct PropertyContext<'a> {
    /// The plugin data (the JSON object the editor edits and the state saves).
    pub data: &'a crate::DataMap,
    /// Every parameter's plain value, by index (`param_index::*`).
    pub params: &'a [f32],
}

impl MidiCi {
    /// A device with no profiles, process inquiry on, no product instance ID.
    pub const fn new(device: ci::DeviceInfo) -> Self {
        Self {
            device,
            profiles: &[],
            process_inquiry: true,
            product_instance_id: "",
            properties: &[],
        }
    }

    /// The same, serving property exchange for `properties`.
    pub const fn with_properties(mut self, properties: &'static [&'static str]) -> Self {
        self.properties = properties;
        self
    }
}

/// MIDI 1.0 controller numbers (`EventKind::Control::controller`), named as in the MIDI 1.0
/// specification's controller table. [`names`] has a display name for every number.
pub mod cc {
    /// Bank select MSB (the LSB is CC 32): the bank the next program change picks from.
    pub const BANK_SELECT: u8 = 0;
    /// Modulation wheel; vibrato depth by convention.
    pub const MOD_WHEEL: u8 = 1;
    /// Breath controller: a wind controller's main expression.
    pub const BREATH: u8 = 2;
    /// Foot controller: a continuous pedal with no fixed meaning.
    pub const FOOT: u8 = 4;
    /// Glide time between notes while [`PORTAMENTO`] is on.
    pub const PORTAMENTO_TIME: u8 = 5;
    /// Data entry MSB: the value for the RPN or NRPN selected last.
    pub const DATA_ENTRY: u8 = 6;
    /// Channel volume: the mixer's level, where [`EXPRESSION`] is the player's.
    pub const VOLUME: u8 = 7;
    /// Balance between the left and right of a stereo source; 64 is centre.
    pub const BALANCE: u8 = 8;
    /// Pan position; 64 is centre.
    pub const PAN: u8 = 10;
    /// Expression: a level within [`VOLUME`], for swells while playing.
    pub const EXPRESSION: u8 = 11;
    /// Data entry LSB: the fine part of [`DATA_ENTRY`].
    pub const DATA_ENTRY_LSB: u8 = 38;
    /// Sustain (damper) pedal; down at 64 and above.
    pub const SUSTAIN: u8 = 64;
    /// Portamento switch; on at 64 and above.
    pub const PORTAMENTO: u8 = 65;
    /// Sostenuto pedal: holds only the notes already down when it is pressed.
    pub const SOSTENUTO: u8 = 66;
    /// Soft pedal: notes played while it is down are quieter.
    pub const SOFT: u8 = 67;
    /// Legato footswitch: while on, a new note continues the last without retriggering.
    pub const LEGATO: u8 = 68;
    /// Brightness / filter cutoff; MPE's timbre controller.
    pub const BRIGHTNESS: u8 = 74;
    /// Low 7 bits of the non-registered parameter number the next data entry sets.
    pub const NRPN_LSB: u8 = 98;
    /// High 7 bits of the non-registered parameter number.
    pub const NRPN_MSB: u8 = 99;
    /// Low 7 bits of the registered parameter number; 127 in both halves selects none.
    pub const RPN_LSB: u8 = 100;
    /// High 7 bits of the registered parameter number (0/0 is the pitch-bend range).
    pub const RPN_MSB: u8 = 101;
    /// Silences the channel at once. Arrives as
    /// [`EventKind::Choke`](crate::EventKind::Choke), not as a controller.
    pub const ALL_SOUND_OFF: u8 = 120;
    /// Returns the channel's controllers, pitch bend and pressure to their defaults.
    pub const RESET_ALL_CONTROLLERS: u8 = 121;
    /// Releases the channel's held notes. Arrives as
    /// [`EventKind::AllNotesOff`](crate::EventKind::AllNotesOff), not as a controller.
    pub const ALL_NOTES_OFF: u8 = 123;
}

use nova_params::NOTE_NAMES as NAMES;

/// A note's name and octave (middle C, 60, is C4, as in the editor's note text).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoteName {
    /// The pitch class: `"C"`, `"C#"`, ... `"B"` (or with flats, from [`note_name_with`]).
    pub name: &'static str,
    /// The octave number.
    pub octave: i8,
}

impl std::fmt::Display for NoteName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}{}", self.name, self.octave)
    }
}

/// `note_name(61)` is C#4. No allocation, so usable on the audio thread.
pub fn note_name(note: u8) -> NoteName {
    NoteName {
        name: NAMES[(note % 12) as usize],
        octave: (note / 12) as i8 - 1,
    }
}

/// `note`'s name with sharps or flats, its octave numbered so middle C (60) is in octave
/// `middle_c_octave` (4 is [`note_name`]'s numbering, 3 is Yamaha's):
/// `note_name_with(61, Accidentals::Flats, 3)` is Db3. No allocation.
pub fn note_name_with(note: u8, accidentals: Accidentals, middle_c_octave: i8) -> NoteName {
    NoteName {
        name: names::pitch_class(note, accidentals),
        octave: names::octave(note, middle_c_octave),
    }
}

/// A pitch bend (-1..=1) in semitones for a bend range.
pub fn bend_semitones(bend: f32, range: f32) -> f32 {
    bend.clamp(-1.0, 1.0) * range
}

/// A controller value (0..=1) as its 7-bit number.
pub fn to_7bit(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 127.0).round() as u8
}

/// Shapes a velocity (0..=1): `curve` 1 is linear, above 1 softer playing stays quieter,
/// below 1 it's louder (a power curve, the common "velocity curve" setting).
pub fn velocity_curve(velocity: f32, curve: f32) -> f32 {
    velocity.clamp(0.0, 1.0).powf(curve.max(0.01))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_conversions() {
        assert_eq!(note_name(60).to_string(), "C4");
        assert_eq!(note_name(61).to_string(), "C#4");
        assert_eq!(note_name(0).to_string(), "C-1");
        assert_eq!(note_name(127).to_string(), "G9");
        assert_eq!(note_name_with(61, Accidentals::Flats, 3).to_string(), "Db3");
        assert_eq!(note_name_with(70, Accidentals::Flats, 4).to_string(), "Bb4");
        assert_eq!(
            note_name_with(61, Accidentals::Sharps, 4),
            note_name(61),
            "the same as note_name with sharps and C4"
        );
        assert!((hz_to_note(440.0) - 69.0).abs() < 1e-5);
        assert!((note_to_hz(69.0) - 440.0).abs() < 1e-3);
        assert_eq!(bend_semitones(0.5, 2.0), 1.0);
        assert_eq!(to_7bit(1.0), 127);
        assert_eq!(velocity_curve(0.5, 1.0), 0.5);
        assert!(velocity_curve(0.5, 2.0) < 0.5);
    }
}
