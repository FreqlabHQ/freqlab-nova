//! plugin.toml's `[[midi_map]]`: MIDI controllers that move parameters.

use serde::Deserialize;

/// A MIDI controller that moves a parameter (`[[midi_map]]`). Inside the plugin for CLAP
/// and AU hosts' MIDI; VST3 hosts are told the mapping (`IMidiMapping`) and send the
/// parameter instead.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MidiMapDecl {
    /// The parameter's key.
    pub param: String,
    /// `"cc0"` .. `"cc127"`, `"pitch-bend"`, `"channel-pressure"`, or a MIDI 2.0
    /// `"registered-BANK-INDEX"` or `"assignable-BANK-INDEX"` (each 0..=127).
    pub controller: String,
    /// 0..=15; every channel when absent.
    #[serde(default)]
    pub channel: Option<u8>,
}

/// A controller a `[[midi_map]]` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MidiControllerDecl {
    /// `"cc0"` .. `"cc127"`: a control change, by controller number (0..=127).
    Cc(u8),
    /// `"pitch-bend"`: the channel's pitch wheel.
    PitchBend,
    /// `"channel-pressure"`: channel (mono) aftertouch.
    ChannelPressure,
    /// `"registered-0-5"`: a MIDI 2.0 registered controller (RPN) by bank and index.
    Registered {
        /// 0..=127.
        bank: u8,
        /// 0..=127.
        index: u8,
    },
    /// `"assignable-1-20"`: a MIDI 2.0 assignable controller (NRPN) by bank and index.
    Assignable {
        /// 0..=127.
        bank: u8,
        /// 0..=127.
        index: u8,
    },
}

impl MidiControllerDecl {
    /// Reads a `[[midi_map]] controller` value. `None` for anything but `cc0` .. `cc127`,
    /// `pitch-bend`, `channel-pressure`, `registered-B-I` or `assignable-B-I`.
    pub fn parse(text: &str) -> Option<Self> {
        let bank_index = |rest: &str| {
            let (bank, index) = rest.split_once('-')?;
            let seven_bit = |text: &str| text.parse::<u8>().ok().filter(|n| *n < 128);
            Some((seven_bit(bank)?, seven_bit(index)?))
        };
        if let Some(rest) = text.strip_prefix("registered-") {
            let (bank, index) = bank_index(rest)?;
            return Some(Self::Registered { bank, index });
        }
        if let Some(rest) = text.strip_prefix("assignable-") {
            let (bank, index) = bank_index(rest)?;
            return Some(Self::Assignable { bank, index });
        }
        match text {
            "pitch-bend" => Some(Self::PitchBend),
            "channel-pressure" => Some(Self::ChannelPressure),
            cc => cc
                .strip_prefix("cc")
                .and_then(|number| number.parse::<u8>().ok())
                .filter(|number| *number < 128)
                .map(Self::Cc),
        }
    }
}
