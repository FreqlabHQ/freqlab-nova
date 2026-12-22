//! MPE zone configuration: the lower and upper zones, legacy mode, and which zone a channel
//! belongs to.

/// One MPE zone: its member channels and pitch-bend ranges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MpeZone {
    /// Member channels (0 turns the zone off, up to 15).
    pub members: u8,
    /// Per-note (member channel) pitch-bend range in semitones. The MPE default is 48.
    pub bend_range: f32,
    /// Master-channel pitch-bend range in semitones. The MPE default is 2.
    pub master_bend_range: f32,
}

impl MpeZone {
    /// No member channels: the zone is off.
    pub const OFF: Self = Self {
        members: 0,
        bend_range: 48.0,
        master_bend_range: 2.0,
    };

    /// A zone with `members` channels and MPE's default bend ranges (48 and 2).
    pub const fn with_members(members: u8) -> Self {
        Self {
            members,
            ..Self::OFF
        }
    }
}

/// MPE legacy mode: a range of channels where each channel plays its own notes with its
/// own pitch bend, pressure and CC 74, and no master channel. For multi-timbral controllers
/// and guitar synths that put each string on its own channel without speaking MPE. MPE
/// Configuration Messages are ignored; RPN 0 on one of the channels sets the bend range.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LegacyMpe {
    /// First channel (0..=15) of the range.
    pub first_channel: u8,
    /// Last channel (0..=15) of the range, inclusive.
    pub last_channel: u8,
    /// Pitch-bend range in semitones (2 is the MIDI default).
    pub bend_range: f32,
}

impl LegacyMpe {
    /// Every channel, with a bend range of 2 semitones.
    pub const ALL_CHANNELS: Self = Self {
        first_channel: 0,
        last_channel: 15,
        bend_range: 2.0,
    };

    fn contains(&self, channel: u8) -> bool {
        (self.first_channel..=self.last_channel).contains(&channel)
    }
}

/// MPE zones. The default is what MPE controllers assume before any configuration: a
/// lower zone with all 15 member channels and no upper zone.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mpe {
    /// Master channel 1 (index 0), members from channel 2 up.
    pub lower: MpeZone,
    /// Master channel 16 (index 15), members from channel 15 down.
    pub upper: MpeZone,
    /// Legacy mode instead of zones ([`Mpe::legacy`]): when set, `lower` and `upper` are
    /// ignored.
    pub legacy: Option<LegacyMpe>,
}

impl Default for Mpe {
    fn default() -> Self {
        Self {
            lower: MpeZone::with_members(15),
            upper: MpeZone::OFF,
            legacy: None,
        }
    }
}

impl Mpe {
    /// Legacy mode on `legacy`'s channels, with no zones.
    pub const fn legacy(legacy: LegacyMpe) -> Self {
        Self {
            lower: MpeZone::OFF,
            upper: MpeZone::OFF,
            legacy: Some(legacy),
        }
    }

    /// Which zone `channel` (0..=15) belongs to, and whether it's that zone's master.
    pub(super) fn zone_of(&self, channel: u8) -> Option<(Zone, bool)> {
        if let Some(legacy) = self.legacy {
            return legacy.contains(channel).then_some((Zone::Legacy, false));
        }
        let lower = self.lower.members.min(15);
        let upper = self.upper.members.min(15);
        match channel {
            0 if lower > 0 => Some((Zone::Lower, true)),
            15 if upper > 0 => Some((Zone::Upper, true)),
            c if lower > 0 && c >= 1 && c <= lower => Some((Zone::Lower, false)),
            c if upper > 0 && c < 15 && c >= 15 - upper => Some((Zone::Upper, false)),
            _ => None,
        }
    }

    /// The master channel of the zone `channel` is a member of (`None` for masters and
    /// channels outside both zones): pedals on a master hold the whole zone.
    pub(crate) fn master_of(&self, channel: u8) -> Option<u8> {
        match self.zone_of(channel)? {
            (_, true) => None,
            (zone, false) => zone.master(),
        }
    }

    /// The zone's settings (legacy mode: its bend range, no master range).
    pub(super) fn zone(&self, zone: Zone) -> MpeZone {
        match zone {
            Zone::Lower => self.lower,
            Zone::Upper => self.upper,
            Zone::Legacy => {
                let legacy = self.legacy.unwrap_or(LegacyMpe::ALL_CHANNELS);
                MpeZone {
                    members: legacy.last_channel.saturating_sub(legacy.first_channel) + 1,
                    bend_range: legacy.bend_range,
                    master_bend_range: 0.0,
                }
            }
        }
    }

    pub(super) fn zone_mut(&mut self, zone: Zone) -> Option<&mut MpeZone> {
        match zone {
            Zone::Lower => Some(&mut self.lower),
            Zone::Upper => Some(&mut self.upper),
            Zone::Legacy => None,
        }
    }

    /// The member channels of `zone` (an empty range for a zone that's off).
    #[expect(
        clippy::reversed_empty_ranges,
        reason = "a zone that is off has no members: an empty range on purpose"
    )]
    pub(super) fn members(&self, zone: Zone) -> std::ops::RangeInclusive<u8> {
        let count = self.zone(zone).members.min(15);
        match zone {
            Zone::Lower if count > 0 => 1..=count,
            Zone::Upper if count > 0 => 15 - count..=14,
            Zone::Legacy => match self.legacy {
                Some(legacy) => legacy.first_channel.min(15)..=legacy.last_channel.min(15),
                None => 1..=0,
            },
            _ => 1..=0,
        }
    }

    /// An MPE Configuration Message (RPN 6): a zone gets `members` channels, the other
    /// zone shrinks if they'd overlap, and the zone's bend ranges return to the defaults.
    pub(super) fn configure(&mut self, zone: Zone, members: u8) {
        let members = members.min(15);
        let Some(settings) = self.zone_mut(zone) else {
            return;
        };
        *settings = MpeZone::with_members(members);
        // 16 channels: two masters and the members can't overlap.
        let other = match zone {
            Zone::Lower => &mut self.upper,
            Zone::Upper => &mut self.lower,
            Zone::Legacy => return,
        };
        // A zone turned off (0) leaves the other alone.
        if members == 15 {
            other.members = 0;
        } else if members > 0 && other.members > 0 {
            other.members = other.members.min(14 - members);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Zone {
    Lower,
    Upper,
    /// Legacy mode's channel range: members only.
    Legacy,
}

impl Zone {
    pub(super) fn master(self) -> Option<u8> {
        match self {
            Zone::Lower => Some(0),
            Zone::Upper => Some(15),
            Zone::Legacy => None,
        }
    }
}
