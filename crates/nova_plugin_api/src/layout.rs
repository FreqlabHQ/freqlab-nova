//! Channel layouts: speaker positions, ambisonic formats, the layouts a plugin declares
//! (generated from plugin.toml) and the rule that matches them to a host's request.
//!
//! Positions 0..=19 are numbered in the order CLAP's `CLAP_SURROUND_*` and the first 18
//! bits of WAVEFORMATEXTENSIBLE use; 20 and 21 are the wide pair, which CLAP doesn't number. A surround port lists one position per channel, in
//! channel order; backends translate them to VST3 `SpeakerArrangement` bits and AU
//! `AudioChannelLayoutTag`s through `nova_speakers`.

use crate::{AudioPortConfigRequest, AudioPortType};

pub use nova_speakers::{AmbisonicConfig, AmbisonicNormalization, AmbisonicOrdering, speaker};

/// A set of speaker positions: bit `n` for position `n` ([`speaker`]). Positions above
/// [`speaker::LAST`] (up to 63) are kept, as positions no Nova layout has, so a request
/// naming one matches nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct SpeakerMask(u64);

impl SpeakerMask {
    /// No positions.
    pub const fn empty() -> Self {
        Self(0)
    }

    /// The positions whose bits are set in `bits`.
    pub const fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    /// The positions a port's channel map names; positions above 63 are dropped.
    pub fn from_positions(positions: &[u8]) -> Self {
        Self(
            positions
                .iter()
                .filter(|&&position| position < 64)
                .fold(0, |mask, &position| mask | (1 << position)),
        )
    }

    /// One bit per position.
    pub const fn bits(self) -> u64 {
        self.0
    }

    /// Whether the set names no position: what a request without a channel map carries.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether `position` is in the set.
    pub const fn contains(self, position: u8) -> bool {
        position < 64 && self.0 & (1 << position) != 0
    }
}

/// Whether a bus brings audio into the plugin or takes it out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BusDirection {
    /// Audio into the plugin (a sidechain): a Nova plugin reads it with `Block::aux_input`.
    Input,
    /// Audio out beside the main output: a Nova plugin writes it with
    /// `Block::aux_output_mut`.
    Output,
}

/// One `[[bus]]` from plugin.toml: an audio bus besides the main input and output.
/// A Nova plugin reaches it in its `Block` by its index among buses of the same direction
/// (`nova_generated::bus::SIDECHAIN`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BusDecl {
    /// The plugin.toml key, stable across versions.
    pub key: &'static str,
    /// The name hosts show.
    pub name: &'static str,
    /// plugin.toml `direction`: which of the aux accessors reaches the bus.
    pub direction: BusDirection,
    /// `layout.channels`.
    pub channels: u32,
    /// plugin.toml `layout`, or the mono, stereo or `discrete-N` layout `channels` gives.
    pub layout: &'static ChannelLayout,
    /// plugin.toml `active`: whether hosts with a per-bus switch (VST3) start with the bus
    /// on. CLAP ports always start active.
    pub default_active: bool,
}

/// One main-bus configuration: the input layout (none for instruments and note effects)
/// and the output layout. Symmetric unless `[audio] configs` says otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IoConfig {
    /// The main input's layout; `None` for instruments and note effects.
    pub input: Option<&'static ChannelLayout>,
    /// The main output's layout: `DspContext::layout` once the host picks this pair.
    pub output: &'static ChannelLayout,
}

impl IoConfig {
    /// Stereo in, stereo out.
    pub const STEREO: Self = Self {
        input: Some(&ChannelLayout::STEREO),
        output: &ChannelLayout::STEREO,
    };
}

/// A channel layout: the main bus's (chosen by the host from `[audio] layouts`) or a bus's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelLayout {
    /// The plugin.toml name: `"stereo"`, `"5.1"`, `"ambisonic-1"`, ...
    pub name: &'static str,
    /// How many channels it has.
    pub channels: u32,
    /// What the channels carry.
    pub kind: LayoutKind,
}

/// What a [`ChannelLayout`]'s channels carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LayoutKind {
    /// One channel.
    Mono,
    /// Left, right.
    Stereo,
    /// CLAP surround positions (`CLAP_SURROUND_*`), one per channel: channel `n` is
    /// `positions[n]`. In speaker order (L R C LFE Ls Rs ...), the same in every format.
    Surround(&'static [u8]),
    /// Ambisonic order; ACN channel ordering, SN3D normalisation.
    Ambisonic(u8),
    /// `discrete-N`: channels with no speaker positions.
    Discrete,
}

/// What one channel of a layout carries, for labels in editors and meters:
/// [`ChannelType::abbreviation`] and [`ChannelType::name`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChannelType {
    /// The single channel of a mono layout.
    Mono,
    /// A speaker at a position ([`speaker`]): CLAP's `CLAP_SURROUND_*` (0..=19) or the wide
    /// pair (20, 21).
    Speaker(u8),
    /// Ambisonic component by ACN index.
    Ambisonic(u32),
    /// Channel `n` (from 0) of a discrete layout.
    Discrete(u32),
}

/// Abbreviation and name for each speaker position. Nova reads BL/BR as the surround pair
/// (Ls/Rs, as in 5.1, WAVE and VST3) and SL/SR as the side pair of 7.x.
const SPEAKERS: [(&str, &str); speaker::LAST as usize + 1] = [
    ("L", "Left"),
    ("R", "Right"),
    ("C", "Centre"),
    ("LFE", "LFE"),
    ("Ls", "Left Surround"),
    ("Rs", "Right Surround"),
    ("Lc", "Left Centre"),
    ("Rc", "Right Centre"),
    ("Cs", "Centre Surround"),
    ("Lss", "Left Surround Side"),
    ("Rss", "Right Surround Side"),
    ("Tc", "Top Centre"),
    ("Tfl", "Top Front Left"),
    ("Tfc", "Top Front Centre"),
    ("Tfr", "Top Front Right"),
    ("Trl", "Top Rear Left"),
    ("Trc", "Top Rear Centre"),
    ("Trr", "Top Rear Right"),
    ("Tsl", "Top Side Left"),
    ("Tsr", "Top Side Right"),
    ("Lw", "Left Wide"),
    ("Rw", "Right Wide"),
];

impl ChannelType {
    /// A short label: `L`, `R`, `C`, `LFE`, `Ls`, `Tfl`, `ACN3`, or `1`, `2`, ... for
    /// discrete channels. Allocates only for ambisonic and discrete channels; call it off
    /// the audio thread.
    pub fn abbreviation(&self) -> std::borrow::Cow<'static, str> {
        match *self {
            Self::Mono => "M".into(),
            Self::Speaker(position) => SPEAKERS
                .get(position as usize)
                .map_or("?", |(short, _)| short)
                .into(),
            Self::Ambisonic(acn) => format!("ACN{acn}").into(),
            Self::Discrete(index) => format!("{}", index + 1).into(),
        }
    }

    /// A full name: `Left`, `Top Front Left`, `Ambisonic 3`, `Discrete 1`.
    pub fn name(&self) -> std::borrow::Cow<'static, str> {
        match *self {
            Self::Mono => "Mono".into(),
            Self::Speaker(position) => SPEAKERS
                .get(position as usize)
                .map_or("Unknown", |(_, name)| name)
                .into(),
            Self::Ambisonic(acn) => format!("Ambisonic {acn}").into(),
            Self::Discrete(index) => format!("Discrete {}", index + 1).into(),
        }
    }
}

impl ChannelLayout {
    /// One channel.
    pub const MONO: Self = Self {
        name: "mono",
        channels: 1,
        kind: LayoutKind::Mono,
    };
    /// Left and right.
    pub const STEREO: Self = Self {
        name: "stereo",
        channels: 2,
        kind: LayoutKind::Stereo,
    };

    /// The channel at a CLAP surround position (`CLAP_SURROUND_LFE` is 3), if present.
    pub fn channel_of(&self, position: u8) -> Option<usize> {
        match self.kind {
            LayoutKind::Surround(positions) => positions.iter().position(|&p| p == position),
            LayoutKind::Stereo if position < 2 => Some(position as usize),
            LayoutKind::Mono if position == 2 => Some(0),
            _ => None,
        }
    }

    /// Speaker-position bits of this layout (0 for ambisonic).
    ///
    /// # Panics
    ///
    /// In debug builds, when a surround position is 64 or more (Nova's end at 21).
    pub fn channel_mask(&self) -> u64 {
        match self.kind {
            LayoutKind::Mono => 1 << 2,
            LayoutKind::Stereo => 0b11,
            LayoutKind::Surround(positions) => positions.iter().fold(0, |mask, &p| mask | (1 << p)),
            LayoutKind::Ambisonic(_) | LayoutKind::Discrete => 0,
        }
    }

    /// What channel `channel` carries, or `None` past the last channel.
    pub fn channel_type(&self, channel: usize) -> Option<ChannelType> {
        if channel >= self.channels as usize {
            return None;
        }
        Some(match self.kind {
            LayoutKind::Mono => ChannelType::Mono,
            LayoutKind::Stereo => ChannelType::Speaker(channel as u8),
            LayoutKind::Surround(positions) => ChannelType::Speaker(*positions.get(channel)?),
            LayoutKind::Ambisonic(_) => ChannelType::Ambisonic(channel as u32),
            LayoutKind::Discrete => ChannelType::Discrete(channel as u32),
        })
    }

    /// Every channel's type, in buffer order.
    pub fn channel_types(&self) -> impl Iterator<Item = ChannelType> + '_ {
        (0..self.channels as usize).filter_map(|channel| self.channel_type(channel))
    }
}

impl ChannelLayout {
    /// The port type a host is told for this layout.
    pub fn port_type(&self) -> AudioPortType {
        match self.kind {
            LayoutKind::Mono => AudioPortType::Mono,
            LayoutKind::Stereo => AudioPortType::Stereo,
            LayoutKind::Surround(_) => AudioPortType::Surround,
            LayoutKind::Ambisonic(_) => AudioPortType::Ambisonic,
            // No speaker positions: CLAP's unspecified port type, the channel count alone.
            LayoutKind::Discrete => AudioPortType::Unspecified,
        }
    }

    /// Whether this layout meets a host's request for a port: the same channel count, and
    /// for a surround request with a channel map, the same speakers. A layout without
    /// speakers (mono, stereo, discrete) meets any non-ambisonic request of its count,
    /// since a VST3 host's arrangement for a count arrives as a surround map. Ambisonics
    /// are ACN ordering with SN3D normalisation only; a FuMa or N3D request is refused.
    pub fn accepts(&self, request: &AudioPortConfigRequest) -> bool {
        self.channels == request.channel_count
            && (request.speakers.is_empty()
                || matches!(
                    self.kind,
                    LayoutKind::Mono | LayoutKind::Stereo | LayoutKind::Discrete
                )
                || self.channel_mask() == request.speakers.bits())
            && match request.port_type {
                AudioPortType::Ambisonic => {
                    matches!(self.kind, LayoutKind::Ambisonic(_))
                        && request
                            .ambisonic
                            .is_none_or(|config| config == AmbisonicConfig::ACN_SN3D)
                }
                AudioPortType::Surround => {
                    matches!(self.kind, LayoutKind::Surround(_) | LayoutKind::Discrete)
                }
                _ => true,
            }
    }

    /// Whether this layout meets `request` with the speakers it names:
    /// [`accepts`](Self::accepts), and a request that names speakers names this layout's.
    /// A discrete layout accepts a channel map it has no speakers for; when another layout
    /// has them, that one is the better answer, wherever the two are listed.
    pub fn names_speakers_of(&self, request: &AudioPortConfigRequest) -> bool {
        self.accepts(request)
            && (request.speakers.is_empty() || self.channel_mask() == request.speakers.bits())
    }

    /// Of `layouts`, the first naming `request`'s speakers
    /// ([`names_speakers_of`](Self::names_speakers_of)), else the first accepting it.
    pub fn best_for<'a>(
        layouts: impl IntoIterator<Item = &'a ChannelLayout> + Clone,
        request: &AudioPortConfigRequest,
    ) -> Option<&'a ChannelLayout> {
        layouts
            .clone()
            .into_iter()
            .find(|layout| layout.names_speakers_of(request))
            .or_else(|| layouts.into_iter().find(|layout| layout.accepts(request)))
    }
}

#[cfg(test)]
mod tests {
    use super::{ChannelLayout, LayoutKind, SpeakerMask, speaker};
    use crate::{AudioPortConfigRequest, AudioPortType};

    #[test]
    fn a_layout_naming_the_speakers_wins_over_a_discrete_one_listed_first() {
        use speaker::*;
        const FIVE_ONE: [u8; 6] = [
            FRONT_LEFT,
            FRONT_RIGHT,
            FRONT_CENTER,
            LOW_FREQUENCY,
            BACK_LEFT,
            BACK_RIGHT,
        ];
        let discrete = ChannelLayout {
            name: "discrete-6",
            channels: 6,
            kind: LayoutKind::Discrete,
        };
        let five_one = ChannelLayout {
            name: "5.1",
            channels: 6,
            kind: LayoutKind::Surround(&FIVE_ONE),
        };
        let request = |positions: &[u8]| AudioPortConfigRequest {
            is_input: false,
            port_index: 0,
            channel_count: 6,
            port_type: AudioPortType::Surround,
            speakers: SpeakerMask::from_positions(positions),
            ambisonic: None,
        };
        let layouts = [&discrete, &five_one];
        let pick = |request| ChannelLayout::best_for(layouts, &request).map(|layout| layout.name);
        assert_eq!(pick(request(&FIVE_ONE)), Some("5.1"));
        // Speakers no layout names: the discrete one takes them.
        let sides = [
            FRONT_LEFT,
            FRONT_RIGHT,
            FRONT_CENTER,
            LOW_FREQUENCY,
            SIDE_LEFT,
            SIDE_RIGHT,
        ];
        assert_eq!(pick(request(&sides)), Some("discrete-6"));
        assert!(
            discrete.accepts(&request(&sides)) && !discrete.names_speakers_of(&request(&sides))
        );
        // A count alone: the first listed.
        assert_eq!(pick(request(&[])), Some("discrete-6"));
    }

    #[test]
    fn every_position_has_a_name() {
        use super::ChannelType;
        for position in 0..=speaker::LAST {
            assert_ne!(ChannelType::Speaker(position).name(), "Unknown");
        }
        assert_eq!(
            ChannelType::Speaker(speaker::WIDE_LEFT).abbreviation(),
            "Lw"
        );
        assert_eq!(ChannelType::Speaker(speaker::LAST + 1).abbreviation(), "?");
    }

    #[test]
    fn a_mask_holds_the_positions_a_map_names() {
        let surround = SpeakerMask::from_positions(&[
            speaker::FRONT_LEFT,
            speaker::FRONT_RIGHT,
            speaker::FRONT_CENTER,
            speaker::LOW_FREQUENCY,
            speaker::BACK_LEFT,
            speaker::BACK_RIGHT,
            200,
        ]);
        assert_eq!(surround.bits(), 0b11_1111);
        assert!(surround.contains(speaker::LOW_FREQUENCY));
        assert!(!surround.contains(speaker::SIDE_LEFT) && !surround.contains(200));
        // An unknown position stays, so the mask matches no layout of known speakers.
        assert!(SpeakerMask::from_positions(&[0, 1, 40]).contains(40));
    }
}
