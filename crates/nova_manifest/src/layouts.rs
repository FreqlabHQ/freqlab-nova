//! Channel layouts a plugin.toml can name, with their CLAP surround positions.
//!
//! Positions are `CLAP_SURROUND_*` values (and Nova's wide pair, 20 and 21) in ascending
//! order, which is also VST3's speaker-bit order and the WAVE/AU order for the same layouts, so channel `n` of the
//! buffer is position `positions[n]` in every format.

/// One named layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutSpec {
    /// The name plugin.toml uses: `"stereo"`, `"5.1"`, `"ambisonic-1"`, `"discrete-4"`.
    pub name: &'static str,
    /// Channel count, 1 to 64. Hosts that only give a count (AU) pick a main-bus layout by it.
    pub channels: u32,
    /// What the channels are, which decides how each format describes the layout to hosts.
    pub kind: LayoutKindSpec,
}

/// What a layout's channels are: speakers at known positions, ambisonic components, or plain
/// numbered channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutKindSpec {
    /// One channel; formats have a mono layout of their own, so no positions are listed.
    Mono,
    /// Left then right; formats have a stereo layout of their own, so no positions are listed.
    Stereo,
    /// CLAP surround positions, one per channel.
    Surround(&'static [u8]),
    /// Ambisonic order (ACN ordering, SN3D normalisation).
    Ambisonic(u8),
    /// `discrete-N`: N channels with no speaker positions.
    Discrete,
}

// CLAP_SURROUND_* positions.
pub(crate) const FL: u8 = 0;
pub(crate) const FR: u8 = 1;
pub(crate) const FC: u8 = 2;
pub(crate) const LFE: u8 = 3;
pub(crate) const BL: u8 = 4;
pub(crate) const BR: u8 = 5;
pub(crate) const BC: u8 = 8;
pub(crate) const SL: u8 = 9;
pub(crate) const SR: u8 = 10;
pub(crate) const TFL: u8 = 12;
pub(crate) const TFR: u8 = 14;
pub(crate) const TBL: u8 = 15;
pub(crate) const TBR: u8 = 17;
pub(crate) const TSL: u8 = 18;
pub(crate) const TSR: u8 = 19;
// Nova's own: CLAP numbers no wide pair.
pub(crate) const WL: u8 = 20;
pub(crate) const WR: u8 = 21;

const fn surround(name: &'static str, positions: &'static [u8]) -> LayoutSpec {
    LayoutSpec {
        name,
        channels: positions.len() as u32,
        kind: LayoutKindSpec::Surround(positions),
    }
}

const fn ambisonic(name: &'static str, order: u8) -> LayoutSpec {
    let side = order as u32 + 1;
    LayoutSpec {
        name,
        channels: side * side,
        kind: LayoutKindSpec::Ambisonic(order),
    }
}

/// Every layout plugin.toml accepts.
pub const LAYOUTS: &[LayoutSpec] = &[
    LayoutSpec {
        name: "mono",
        channels: 1,
        kind: LayoutKindSpec::Mono,
    },
    LayoutSpec {
        name: "stereo",
        channels: 2,
        kind: LayoutKindSpec::Stereo,
    },
    surround("lcr", &[FL, FR, FC]),
    // L R C S: the surround is the back centre (VST3 `k40Cine`, its Cs bit).
    surround("lcrs", &[FL, FR, FC, BC]),
    surround("quad", &[FL, FR, BL, BR]),
    surround("5.0", &[FL, FR, FC, BL, BR]),
    surround("5.1", &[FL, FR, FC, LFE, BL, BR]),
    // 5.x plus a back centre (VST3 `k60Cine`/`k61Cine`).
    surround("6.0", &[FL, FR, FC, BL, BR, BC]),
    surround("6.1", &[FL, FR, FC, LFE, BL, BR, BC]),
    surround("7.0", &[FL, FR, FC, BL, BR, SL, SR]),
    surround("7.1", &[FL, FR, FC, LFE, BL, BR, SL, SR]),
    surround("5.1.2", &[FL, FR, FC, LFE, BL, BR, TFL, TFR]),
    // 7.0.2 and 7.1.2 put their height pair at TFL/TFR, like 5.1.2 (VST3 `k70_2_TF`).
    surround("7.0.2", &[FL, FR, FC, BL, BR, SL, SR, TFL, TFR]),
    surround("7.1.2", &[FL, FR, FC, LFE, BL, BR, SL, SR, TFL, TFR]),
    surround("5.1.4", &[FL, FR, FC, LFE, BL, BR, TFL, TFR, TBL, TBR]),
    surround("7.0.4", &[FL, FR, FC, BL, BR, SL, SR, TFL, TFR, TBL, TBR]),
    surround(
        "7.1.4",
        &[FL, FR, FC, LFE, BL, BR, SL, SR, TFL, TFR, TBL, TBR],
    ),
    // Dolby's 7.1.6: the 7.1.4 heights plus a top-side pair.
    surround(
        "7.1.6",
        &[
            FL, FR, FC, LFE, BL, BR, SL, SR, TFL, TFR, TBL, TBR, TSL, TSR,
        ],
    ),
    // Dolby's 9.1.6: 7.1.6 plus a wide pair (VST3 `k91_6_W`, AU `Atmos_9_1_6`).
    surround(
        "9.1.6",
        &[
            FL, FR, FC, LFE, BL, BR, SL, SR, TFL, TFR, TBL, TBR, TSL, TSR, WL, WR,
        ],
    ),
    ambisonic("ambisonic-1", 1),
    ambisonic("ambisonic-2", 2),
    ambisonic("ambisonic-3", 3),
    ambisonic("ambisonic-4", 4),
    ambisonic("ambisonic-5", 5),
    ambisonic("ambisonic-6", 6),
    // 64 channels: the most a CLAP or VST3 channel mask (and VST3's kAmbi7thOrderACN) holds.
    ambisonic("ambisonic-7", 7),
];

/// Most channels a discrete layout (or any layout) has: a CLAP or VST3 channel mask holds 64.
pub const MAX_DISCRETE_CHANNELS: u32 = 64;

macro_rules! discrete_names {
    ($($n:literal)*) => { [$(concat!("discrete-", $n)),*] };
}

const DISCRETE_NAMES: [&str; MAX_DISCRETE_CHANNELS as usize] = discrete_names!(
    1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32
    33 34 35 36 37 38 39 40 41 42 43 44 45 46 47 48 49 50 51 52 53 54 55 56 57 58 59 60 61
    62 63 64
);

/// `discrete-1` .. `discrete-64`: channels with no speaker positions.
pub const DISCRETE: [LayoutSpec; MAX_DISCRETE_CHANNELS as usize] = {
    let mut layouts = [LayoutSpec {
        name: "",
        channels: 0,
        kind: LayoutKindSpec::Discrete,
    }; MAX_DISCRETE_CHANNELS as usize];
    let mut index = 0;
    while index < layouts.len() {
        layouts[index].name = DISCRETE_NAMES[index];
        layouts[index].channels = index as u32 + 1;
        index += 1;
    }
    layouts
};

/// A named layout, or `discrete-N`.
pub fn layout(name: &str) -> Option<&'static LayoutSpec> {
    LAYOUTS
        .iter()
        .find(|layout| layout.name == name)
        .or_else(|| DISCRETE.iter().find(|layout| layout.name == name))
}

/// The layout for a `[[bus]] channels = N`: mono, stereo, or `discrete-N` above two.
pub fn for_channel_count(channels: u32) -> Option<&'static LayoutSpec> {
    match channels {
        1 => layout("mono"),
        2 => layout("stereo"),
        n => DISCRETE.get((n as usize).checked_sub(1)?),
    }
}

/// The names, for error messages.
pub fn names() -> String {
    let mut names: Vec<&str> = LAYOUTS.iter().map(|layout| layout.name).collect();
    names.push("discrete-1 .. discrete-64");
    names.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_ascend_and_match_channel_counts() {
        for layout in LAYOUTS {
            if let LayoutKindSpec::Surround(positions) = layout.kind {
                assert_eq!(positions.len() as u32, layout.channels, "{}", layout.name);
                assert!(
                    positions.windows(2).all(|pair| pair[0] < pair[1]),
                    "{} must be in speaker order",
                    layout.name
                );
            }
        }
        assert_eq!(layout("ambisonic-3").unwrap().channels, 16);
        assert_eq!(layout("7.1.4").unwrap().channels, 12);
        assert_eq!(layout("7.1.6").unwrap().channels, 14);
        assert_eq!(layout("9.1.6").unwrap().channels, 16);
        assert_eq!(layout("ambisonic-7").unwrap().channels, 64);
        assert_eq!(layout("lcrs").unwrap().channels, 4);
        assert_eq!(layout("6.1").unwrap().channels, 7);
        assert_eq!(layout("7.0.2").unwrap().channels, 9);
    }

    #[test]
    fn the_typescript_channel_table_matches() {
        // packages/nova-core/src/channels.ts names channels in the editor from its own copy.
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../packages/nova-core/src/channels.ts"
        );
        let Ok(source) = std::fs::read_to_string(path) else {
            return; // a crate-only checkout
        };
        for layout in LAYOUTS {
            if let LayoutKindSpec::Surround(positions) = layout.kind {
                let list = positions
                    .iter()
                    .map(u8::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                let bare = format!("  {}: [{list}],", layout.name);
                let quoted = format!("  \"{}\": [{list}],", layout.name);
                assert!(
                    source.contains(&bare) || source.contains(&quoted),
                    "channels.ts SURROUND_LAYOUTS needs {quoted}"
                );
            }
        }
    }

    #[test]
    fn discrete_layouts_cover_one_to_sixty_four_channels() {
        for (index, spec) in DISCRETE.iter().enumerate() {
            assert_eq!(spec.channels, index as u32 + 1);
            assert_eq!(spec.name, format!("discrete-{}", index + 1));
            assert_eq!(layout(spec.name), Some(spec));
        }
        assert!(layout("discrete-0").is_none());
        assert!(layout("discrete-65").is_none());
        assert_eq!(for_channel_count(1).unwrap().name, "mono");
        assert_eq!(for_channel_count(2).unwrap().name, "stereo");
        assert_eq!(for_channel_count(5).unwrap().name, "discrete-5");
        assert!(for_channel_count(0).is_none());
        assert!(for_channel_count(65).is_none());
    }
}
