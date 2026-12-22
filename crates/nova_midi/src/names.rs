//! Names for MIDI numbers, for menus, logs and MIDI monitors: note names with sharps or
//! flats and any octave numbering, General MIDI instrument, family and percussion names,
//! and controller names. Every name is a `&'static str`: nothing here allocates.

/// Pitch-class names with sharps.
pub const SHARP_NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

/// Pitch-class names with flats.
pub const FLAT_NAMES: [&str; 12] = [
    "C", "Db", "D", "Eb", "E", "F", "Gb", "G", "Ab", "A", "Bb", "B",
];

/// How black keys are spelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Accidentals {
    /// C#, D#, F#, G#, A#.
    #[default]
    Sharps,
    /// Db, Eb, Gb, Ab, Bb.
    Flats,
}

/// The pitch-class name of `note` (`pitch_class(61, Accidentals::Flats)` is `"Db"`).
pub fn pitch_class(note: u8, accidentals: Accidentals) -> &'static str {
    let names = match accidentals {
        Accidentals::Sharps => &SHARP_NAMES,
        Accidentals::Flats => &FLAT_NAMES,
    };
    names[usize::from(note % 12)]
}

/// The octave number of `note` when middle C (60) is in octave `middle_c_octave`: 4 is
/// the scientific numbering (C4, what Nova's editor shows), 3 is Yamaha's, 5 is the
/// "C5 = 60" some hosts use.
pub fn octave(note: u8, middle_c_octave: i8) -> i8 {
    (note / 12) as i8 - 5 + middle_c_octave
}

/// The General MIDI program names, in program order (`GM_INSTRUMENTS[0]` is program 1).
pub const GM_INSTRUMENTS: [&str; 128] = [
    // Piano
    "Acoustic Grand Piano",
    "Bright Acoustic Piano",
    "Electric Grand Piano",
    "Honky-tonk Piano",
    "Electric Piano 1",
    "Electric Piano 2",
    "Harpsichord",
    "Clavinet",
    // Chromatic percussion
    "Celesta",
    "Glockenspiel",
    "Music Box",
    "Vibraphone",
    "Marimba",
    "Xylophone",
    "Tubular Bells",
    "Dulcimer",
    // Organ
    "Drawbar Organ",
    "Percussive Organ",
    "Rock Organ",
    "Church Organ",
    "Reed Organ",
    "Accordion",
    "Harmonica",
    "Tango Accordion",
    // Guitar
    "Acoustic Guitar (nylon)",
    "Acoustic Guitar (steel)",
    "Electric Guitar (jazz)",
    "Electric Guitar (clean)",
    "Electric Guitar (muted)",
    "Overdriven Guitar",
    "Distortion Guitar",
    "Guitar Harmonics",
    // Bass
    "Acoustic Bass",
    "Electric Bass (finger)",
    "Electric Bass (pick)",
    "Fretless Bass",
    "Slap Bass 1",
    "Slap Bass 2",
    "Synth Bass 1",
    "Synth Bass 2",
    // Strings
    "Violin",
    "Viola",
    "Cello",
    "Contrabass",
    "Tremolo Strings",
    "Pizzicato Strings",
    "Orchestral Harp",
    "Timpani",
    // Ensemble
    "String Ensemble 1",
    "String Ensemble 2",
    "Synth Strings 1",
    "Synth Strings 2",
    "Choir Aahs",
    "Voice Oohs",
    "Synth Voice",
    "Orchestra Hit",
    // Brass
    "Trumpet",
    "Trombone",
    "Tuba",
    "Muted Trumpet",
    "French Horn",
    "Brass Section",
    "Synth Brass 1",
    "Synth Brass 2",
    // Reed
    "Soprano Sax",
    "Alto Sax",
    "Tenor Sax",
    "Baritone Sax",
    "Oboe",
    "English Horn",
    "Bassoon",
    "Clarinet",
    // Pipe
    "Piccolo",
    "Flute",
    "Recorder",
    "Pan Flute",
    "Blown Bottle",
    "Shakuhachi",
    "Whistle",
    "Ocarina",
    // Synth lead
    "Lead 1 (square)",
    "Lead 2 (sawtooth)",
    "Lead 3 (calliope)",
    "Lead 4 (chiff)",
    "Lead 5 (charang)",
    "Lead 6 (voice)",
    "Lead 7 (fifths)",
    "Lead 8 (bass + lead)",
    // Synth pad
    "Pad 1 (new age)",
    "Pad 2 (warm)",
    "Pad 3 (polysynth)",
    "Pad 4 (choir)",
    "Pad 5 (bowed)",
    "Pad 6 (metallic)",
    "Pad 7 (halo)",
    "Pad 8 (sweep)",
    // Synth effects
    "FX 1 (rain)",
    "FX 2 (soundtrack)",
    "FX 3 (crystal)",
    "FX 4 (atmosphere)",
    "FX 5 (brightness)",
    "FX 6 (goblins)",
    "FX 7 (echoes)",
    "FX 8 (sci-fi)",
    // Ethnic
    "Sitar",
    "Banjo",
    "Shamisen",
    "Koto",
    "Kalimba",
    "Bagpipe",
    "Fiddle",
    "Shanai",
    // Percussive
    "Tinkle Bell",
    "Agogo",
    "Steel Drums",
    "Woodblock",
    "Taiko Drum",
    "Melodic Tom",
    "Synth Drum",
    "Reverse Cymbal",
    // Sound effects
    "Guitar Fret Noise",
    "Breath Noise",
    "Seashore",
    "Bird Tweet",
    "Telephone Ring",
    "Helicopter",
    "Applause",
    "Gunshot",
];

/// The sixteen General MIDI instrument families, eight programs each.
pub const GM_FAMILIES: [&str; 16] = [
    "Piano",
    "Chromatic Percussion",
    "Organ",
    "Guitar",
    "Bass",
    "Strings",
    "Ensemble",
    "Brass",
    "Reed",
    "Pipe",
    "Synth Lead",
    "Synth Pad",
    "Synth Effects",
    "Ethnic",
    "Percussive",
    "Sound Effects",
];

/// The General MIDI name of `program` (0..=127, as sent in a program change); `None`
/// above 127.
pub fn gm_instrument(program: u8) -> Option<&'static str> {
    GM_INSTRUMENTS.get(usize::from(program)).copied()
}

/// The General MIDI family of `program` (0..=127); `None` above 127.
pub fn gm_family(program: u8) -> Option<&'static str> {
    GM_FAMILIES.get(usize::from(program) / 8).copied()
}

/// The first key of the General MIDI percussion map (channel 10).
pub const GM_DRUM_FIRST: u8 = 35;

/// The General MIDI percussion map, keys 35 (Acoustic Bass Drum) to 81 (Open Triangle).
pub const GM_DRUMS: [&str; 47] = [
    "Acoustic Bass Drum",
    "Bass Drum 1",
    "Side Stick",
    "Acoustic Snare",
    "Hand Clap",
    "Electric Snare",
    "Low Floor Tom",
    "Closed Hi-Hat",
    "High Floor Tom",
    "Pedal Hi-Hat",
    "Low Tom",
    "Open Hi-Hat",
    "Low-Mid Tom",
    "Hi-Mid Tom",
    "Crash Cymbal 1",
    "High Tom",
    "Ride Cymbal 1",
    "Chinese Cymbal",
    "Ride Bell",
    "Tambourine",
    "Splash Cymbal",
    "Cowbell",
    "Crash Cymbal 2",
    "Vibraslap",
    "Ride Cymbal 2",
    "Hi Bongo",
    "Low Bongo",
    "Mute Hi Conga",
    "Open Hi Conga",
    "Low Conga",
    "High Timbale",
    "Low Timbale",
    "High Agogo",
    "Low Agogo",
    "Cabasa",
    "Maracas",
    "Short Whistle",
    "Long Whistle",
    "Short Guiro",
    "Long Guiro",
    "Claves",
    "Hi Wood Block",
    "Low Wood Block",
    "Mute Cuica",
    "Open Cuica",
    "Mute Triangle",
    "Open Triangle",
];

/// The General MIDI percussion name of `key` on the drum channel; `None` outside 35..=81.
pub fn gm_drum(key: u8) -> Option<&'static str> {
    key.checked_sub(GM_DRUM_FIRST)
        .and_then(|index| GM_DRUMS.get(usize::from(index)).copied())
}

/// The MIDI 1.0 name of controller `cc` (0..=127); `None` for undefined numbers.
/// 0–31 are the coarse (MSB) halves of 32–63; channel mode messages are 120–127.
pub fn controller_name(cc: u8) -> Option<&'static str> {
    Some(match cc {
        0 => "Bank Select",
        1 => "Modulation Wheel",
        2 => "Breath Controller",
        4 => "Foot Controller",
        5 => "Portamento Time",
        6 => "Data Entry",
        7 => "Channel Volume",
        8 => "Balance",
        10 => "Pan",
        11 => "Expression",
        12 => "Effect Control 1",
        13 => "Effect Control 2",
        16 => "General Purpose 1",
        17 => "General Purpose 2",
        18 => "General Purpose 3",
        19 => "General Purpose 4",
        32 => "Bank Select (LSB)",
        33 => "Modulation Wheel (LSB)",
        34 => "Breath Controller (LSB)",
        36 => "Foot Controller (LSB)",
        37 => "Portamento Time (LSB)",
        38 => "Data Entry (LSB)",
        39 => "Channel Volume (LSB)",
        40 => "Balance (LSB)",
        42 => "Pan (LSB)",
        43 => "Expression (LSB)",
        44 => "Effect Control 1 (LSB)",
        45 => "Effect Control 2 (LSB)",
        48 => "General Purpose 1 (LSB)",
        49 => "General Purpose 2 (LSB)",
        50 => "General Purpose 3 (LSB)",
        51 => "General Purpose 4 (LSB)",
        64 => "Sustain Pedal",
        65 => "Portamento",
        66 => "Sostenuto",
        67 => "Soft Pedal",
        68 => "Legato Footswitch",
        69 => "Hold 2",
        70 => "Sound Variation",
        71 => "Timbre / Harmonic Intensity",
        72 => "Release Time",
        73 => "Attack Time",
        74 => "Brightness",
        75 => "Decay Time",
        76 => "Vibrato Rate",
        77 => "Vibrato Depth",
        78 => "Vibrato Delay",
        79 => "Sound Controller 10",
        80 => "General Purpose 5",
        81 => "General Purpose 6",
        82 => "General Purpose 7",
        83 => "General Purpose 8",
        84 => "Portamento Control",
        88 => "High Resolution Velocity Prefix",
        91 => "Reverb Send Level",
        92 => "Tremolo Depth",
        93 => "Chorus Send Level",
        94 => "Celeste Depth",
        95 => "Phaser Depth",
        96 => "Data Increment",
        97 => "Data Decrement",
        98 => "NRPN (LSB)",
        99 => "NRPN (MSB)",
        100 => "RPN (LSB)",
        101 => "RPN (MSB)",
        120 => "All Sound Off",
        121 => "Reset All Controllers",
        122 => "Local Control",
        123 => "All Notes Off",
        124 => "Omni Mode Off",
        125 => "Omni Mode On",
        126 => "Mono Mode On",
        127 => "Poly Mode On",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_names_with_flats_and_octave_numbering() {
        assert_eq!(pitch_class(61, Accidentals::Sharps), "C#");
        assert_eq!(pitch_class(61, Accidentals::Flats), "Db");
        assert_eq!(pitch_class(70, Accidentals::Flats), "Bb");
        assert_eq!(pitch_class(64, Accidentals::Flats), "E");
        assert_eq!(octave(60, 4), 4);
        assert_eq!(octave(60, 3), 3, "Yamaha's numbering");
        assert_eq!(octave(0, 4), -1);
        assert_eq!(octave(0, 3), -2);
        assert_eq!(octave(127, 5), 10);
    }

    #[test]
    fn general_midi_and_controller_names() {
        assert_eq!(gm_instrument(0), Some("Acoustic Grand Piano"));
        assert_eq!(gm_instrument(40), Some("Violin"));
        assert_eq!(gm_instrument(127), Some("Gunshot"));
        assert_eq!(gm_instrument(128), None);
        assert_eq!(gm_family(0), Some("Piano"));
        assert_eq!(gm_family(33), Some("Bass"));
        assert_eq!(gm_family(127), Some("Sound Effects"));
        assert_eq!(gm_family(200), None);
        assert_eq!(gm_drum(34), None);
        assert_eq!(gm_drum(35), Some("Acoustic Bass Drum"));
        assert_eq!(gm_drum(38), Some("Acoustic Snare"));
        assert_eq!(gm_drum(42), Some("Closed Hi-Hat"));
        assert_eq!(gm_drum(81), Some("Open Triangle"));
        assert_eq!(gm_drum(82), None);
        assert_eq!(controller_name(1), Some("Modulation Wheel"));
        assert_eq!(controller_name(64), Some("Sustain Pedal"));
        assert_eq!(controller_name(121), Some("Reset All Controllers"));
        assert_eq!(controller_name(3), None);
        assert_eq!(controller_name(200), None);
        // Every coarse controller with a name has a named LSB 32 above it.
        for cc in 0..32 {
            if controller_name(cc).is_some() {
                assert!(controller_name(cc + 32).is_some(), "LSB of {cc}");
            }
        }
    }
}
