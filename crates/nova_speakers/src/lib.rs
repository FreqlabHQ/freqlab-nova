//! Speaker positions and ambisonic formats, and how the formats spell them: VST3 speaker
//! arrangements ([`vst3`]) and Audio Unit channel layouts (`au`, macOS and iOS).
//!
//! Nova's plugin backends and its plugin host translate through these same tables, so a
//! layout a plugin offers and a layout the host asks a plugin for are spelled alike.
//!
//! A surround layout is a channel map: one [`speaker`] position per channel, in channel
//! order.

#[cfg(any(target_os = "macos", target_os = "ios"))]
pub mod au;
pub mod vst3;

/// Speaker position numbers, named as in WAVEFORMATEXTENSIBLE.
///
/// Positions 0..=19 are numbered in the order CLAP's `CLAP_SURROUND_*` and the first 18
/// bits of WAVEFORMATEXTENSIBLE use. The wide pair (20 and 21) is Nova's own: CLAP has no
/// number for it, and a CLAP host is told a port with it by its channel count alone.
pub mod speaker {
    /// Front left (L).
    pub const FRONT_LEFT: u8 = 0;
    /// Front right (R).
    pub const FRONT_RIGHT: u8 = 1;
    /// Front centre (C).
    pub const FRONT_CENTER: u8 = 2;
    /// The LFE channel (the ".1").
    pub const LOW_FREQUENCY: u8 = 3;
    /// Left surround of 5.1 (Ls).
    pub const BACK_LEFT: u8 = 4;
    /// Right surround of 5.1 (Rs); with [`BACK_LEFT`] the rear pair of 7.1.
    pub const BACK_RIGHT: u8 = 5;
    /// Between front left and centre (Lc), as in the wide-screen 7.1 cinema layout.
    pub const FRONT_LEFT_OF_CENTER: u8 = 6;
    /// Between front right and centre (Rc).
    pub const FRONT_RIGHT_OF_CENTER: u8 = 7;
    /// Rear centre (Cs), as in 6.1.
    pub const BACK_CENTER: u8 = 8;
    /// Left side, at the listener's ear; with `SIDE_RIGHT` the side pair of 7.1.
    pub const SIDE_LEFT: u8 = 9;
    /// Right side.
    pub const SIDE_RIGHT: u8 = 10;
    /// Directly overhead.
    pub const TOP_CENTER: u8 = 11;
    /// Front left height, as in 5.1.4 and 7.1.4.
    pub const TOP_FRONT_LEFT: u8 = 12;
    /// Front centre height.
    pub const TOP_FRONT_CENTER: u8 = 13;
    /// Front right height.
    pub const TOP_FRONT_RIGHT: u8 = 14;
    /// Rear left height, as in 5.1.4 and 7.1.4.
    pub const TOP_BACK_LEFT: u8 = 15;
    /// Rear centre height.
    pub const TOP_BACK_CENTER: u8 = 16;
    /// Rear right height.
    pub const TOP_BACK_RIGHT: u8 = 17;
    /// Left side height, as in 7.1.2. CLAP's number: WAVEFORMATEXTENSIBLE stops at 17.
    pub const TOP_SIDE_LEFT: u8 = 18;
    /// Right side height.
    pub const TOP_SIDE_RIGHT: u8 = 19;
    /// The highest position CLAP numbers.
    pub const CLAP_LAST: u8 = TOP_SIDE_RIGHT;
    /// Left wide, between front left and left side, as in 9.1.6.
    pub const WIDE_LEFT: u8 = 20;
    /// Right wide.
    pub const WIDE_RIGHT: u8 = 21;
    /// The highest position number.
    pub const LAST: u8 = WIDE_RIGHT;
}

/// How ambisonic components are ordered across channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AmbisonicOrdering {
    /// Furse-Malham.
    FuMa,
    /// Ambisonic Channel Number.
    Acn,
}

/// How ambisonic components are normalised.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AmbisonicNormalization {
    /// Each component peaks at 1 (Furse-Malham's convention, apart from W).
    MaxN,
    /// Schmidt semi-normalised (AmbiX).
    Sn3d,
    /// Fully normalised: equal power per component.
    N3d,
    /// Semi-normalised for horizontal-only sets.
    Sn2d,
    /// Fully normalised for horizontal-only sets.
    N2d,
}

/// An ambisonic port's component ordering and normalisation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AmbisonicConfig {
    /// Which component each channel carries.
    pub ordering: AmbisonicOrdering,
    /// The gain convention the components follow.
    pub normalization: AmbisonicNormalization,
}

impl AmbisonicConfig {
    /// ACN ordering with SN3D normalisation (AmbiX), what VST3 and AU ambisonic layouts use.
    pub const ACN_SN3D: Self = Self {
        ordering: AmbisonicOrdering::Acn,
        normalization: AmbisonicNormalization::Sn3d,
    };
}

/// The ambisonic order whose full sphere has `channels` channels ((order + 1)²), if any.
pub fn ambisonic_order(channels: u32) -> Option<u32> {
    let channels = u64::from(channels);
    let side = (1..=channels).find(|side| side * side >= channels)?;
    (side * side == channels).then(|| side as u32 - 1)
}

#[cfg(test)]
mod tests {
    use super::ambisonic_order;

    #[test]
    fn ambisonic_orders_have_square_channel_counts() {
        assert_eq!(ambisonic_order(1), Some(0));
        assert_eq!(ambisonic_order(4), Some(1));
        assert_eq!(ambisonic_order(64), Some(7));
        assert_eq!(ambisonic_order(0), None);
        assert_eq!(ambisonic_order(5), None);
    }
}
