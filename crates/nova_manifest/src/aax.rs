//! AAX stem formats, channel order, categories and meter types, for the native AAX
//! backend (`nova_aax`) and the vendored clap-wrapper AAX wrapper.
//!
//! This crate doesn't build against the AAX SDK. Stems are the SDK's own
//! `AAX_eStemFormat_*` values, `AAX_STEM_FORMAT(index, channels)`: Pro Tools sessions store
//! them, so they never change, and `clapwrapper/aax.h` spells them as `CLAP_AAX_STEM_*`.
//! Meter types are the wrapper's `CLAP_AAX_METER_*` codes.
//!
//! AAX orders surround channels differently from CLAP (5.1 is L C R Ls Rs LFE, not
//! L R C LFE Ls Rs), so each stem also carries a channel map: CLAP channel `n` of the
//! plugin's port is AAX channel `map[n]`. The AAX orders below follow the
//! `AAX_EStemFormat` comments in the SDK's AAX_Enums.h, written as the CLAP positions
//! Nova's layouts use for the same speakers.

use crate::layouts::{
    self, BC, BL, BR, FC, FL, FR, LFE, LayoutKindSpec, SL, SR, TBL, TBR, TFL, TFR, TSL, TSR, WL, WR,
};
use crate::{Result, invalid};

/// The SDK's `AAX_STEM_FORMAT(index, channels)`.
const fn stem_format(index: i16, channels: u16) -> u32 {
    ((index as u16 as u32) << 16) | channels as u32
}

/// `AAX_eStemFormat_None` (an instrument's input).
pub const AAX_STEM_NONE: u32 = stem_format(-100, 0);

const AAX_STEM_MONO: u32 = stem_format(0, 1);
const AAX_STEM_STEREO: u32 = stem_format(1, 2);

/// One Nova layout as an AAX stem: its stem format and its speakers in AAX channel order
/// (`None` for mono, stereo and ambisonics, whose orders already agree).
struct AaxStem {
    layout: &'static str,
    /// The `AAX_eStemFormat_*` value (`CLAP_AAX_STEM_*` in clapwrapper/aax.h).
    value: u32,
    /// AAX stem format name, for docs and error messages.
    aax_name: &'static str,
    aax_order: Option<&'static [u8]>,
}

// Speaker names: the 5.x surround pair (Ls) is CLAP's BL, the WAVE and VST3 position of a
// 5.1 surround pair, and the one Nova's 5.x layouts use. The 7.x side pair (Lss) is SL and
// the rear pair (Lsr) is BL. For the height pair of 5.1.2 and 7.1.2, AAX names
// top-side (Ltm/Lts) speakers while Nova's layouts (like VST3's) put that pair at TFL/TFR;
// either way it's the layout's only height pair, so they map to each other.
const AAX_STEMS: &[AaxStem] = &[
    AaxStem {
        layout: "mono",
        value: AAX_STEM_MONO,
        aax_name: "AAX_eStemFormat_Mono",
        aax_order: None,
    },
    AaxStem {
        layout: "stereo",
        value: AAX_STEM_STEREO,
        aax_name: "AAX_eStemFormat_Stereo",
        aax_order: None,
    },
    // L C R
    AaxStem {
        layout: "lcr",
        value: stem_format(2, 3),
        aax_name: "AAX_eStemFormat_LCR",
        aax_order: Some(&[FL, FC, FR]),
    },
    // L R Ls Rs
    AaxStem {
        layout: "quad",
        value: stem_format(4, 4),
        aax_name: "AAX_eStemFormat_Quad",
        aax_order: Some(&[FL, FR, BL, BR]),
    },
    // L C R Ls Rs
    AaxStem {
        layout: "5.0",
        value: stem_format(5, 5),
        aax_name: "AAX_eStemFormat_5_0",
        aax_order: Some(&[FL, FC, FR, BL, BR]),
    },
    // L C R Ls Rs LFE
    AaxStem {
        layout: "5.1",
        value: stem_format(6, 6),
        aax_name: "AAX_eStemFormat_5_1",
        aax_order: Some(&[FL, FC, FR, BL, BR, LFE]),
    },
    // L C R Lss Rss Lsr Rsr
    AaxStem {
        layout: "7.0",
        value: stem_format(11, 7),
        aax_name: "AAX_eStemFormat_7_0_DTS",
        aax_order: Some(&[FL, FC, FR, SL, SR, BL, BR]),
    },
    // L C R Lss Rss Lsr Rsr LFE
    AaxStem {
        layout: "7.1",
        value: stem_format(12, 8),
        aax_name: "AAX_eStemFormat_7_1_DTS",
        aax_order: Some(&[FL, FC, FR, SL, SR, BL, BR, LFE]),
    },
    // L C R Ls Rs LFE Ltm Rtm
    AaxStem {
        layout: "5.1.2",
        value: stem_format(22, 8),
        aax_name: "AAX_eStemFormat_5_1_2",
        aax_order: Some(&[FL, FC, FR, BL, BR, LFE, TFL, TFR]),
    },
    // L C R Lss Rss Lsr Rsr LFE Lts Rts
    AaxStem {
        layout: "7.1.2",
        value: stem_format(13, 10),
        aax_name: "AAX_eStemFormat_7_1_2",
        aax_order: Some(&[FL, FC, FR, SL, SR, BL, BR, LFE, TFL, TFR]),
    },
    // L C R Ls Rs LFE Ltf Rtf Ltr Rtr
    AaxStem {
        layout: "5.1.4",
        value: stem_format(24, 10),
        aax_name: "AAX_eStemFormat_5_1_4",
        aax_order: Some(&[FL, FC, FR, BL, BR, LFE, TFL, TFR, TBL, TBR]),
    },
    // L C R Lss Rss Lsr Rsr Ltf Rtf Ltr Rtr
    AaxStem {
        layout: "7.0.4",
        value: stem_format(25, 11),
        aax_name: "AAX_eStemFormat_7_0_4",
        aax_order: Some(&[FL, FC, FR, SL, SR, BL, BR, TFL, TFR, TBL, TBR]),
    },
    // L C R Lss Rss Lsr Rsr LFE Ltf Rtf Ltr Rtr
    AaxStem {
        layout: "7.1.4",
        value: stem_format(26, 12),
        aax_name: "AAX_eStemFormat_7_1_4",
        aax_order: Some(&[FL, FC, FR, SL, SR, BL, BR, LFE, TFL, TFR, TBL, TBR]),
    },
    // L C R Lss Rss Lsr Rsr LFE Ltf Rtf Ltm Rtm Ltr Rtr
    AaxStem {
        layout: "7.1.6",
        value: stem_format(36, 14),
        aax_name: "AAX_eStemFormat_7_1_6",
        aax_order: Some(&[
            FL, FC, FR, SL, SR, BL, BR, LFE, TFL, TFR, TSL, TSR, TBL, TBR,
        ]),
    },
    // L C R Lw Rw Lss Rss Lsr Rsr LFE Ltf Rtf Ltm Rtm Ltr Rtr
    AaxStem {
        layout: "9.1.6",
        value: stem_format(30, 16),
        aax_name: "AAX_eStemFormat_9_1_6",
        aax_order: Some(&[
            FL, FC, FR, WL, WR, SL, SR, BL, BR, LFE, TFL, TFR, TSL, TSR, TBL, TBR,
        ]),
    },
    // Ambisonics: ACN order with SN3D normalisation (AmbiX) in both.
    AaxStem {
        layout: "ambisonic-1",
        value: stem_format(14, 4),
        aax_name: "AAX_eStemFormat_Ambi_1_ACN",
        aax_order: None,
    },
    AaxStem {
        layout: "ambisonic-2",
        value: stem_format(18, 9),
        aax_name: "AAX_eStemFormat_Ambi_2_ACN",
        aax_order: None,
    },
    AaxStem {
        layout: "ambisonic-3",
        value: stem_format(19, 16),
        aax_name: "AAX_eStemFormat_Ambi_3_ACN",
        aax_order: None,
    },
    AaxStem {
        layout: "ambisonic-4",
        value: stem_format(31, 25),
        aax_name: "AAX_eStemFormat_Ambi_4_ACN",
        aax_order: None,
    },
    AaxStem {
        layout: "ambisonic-5",
        value: stem_format(32, 36),
        aax_name: "AAX_eStemFormat_Ambi_5_ACN",
        aax_order: None,
    },
    AaxStem {
        layout: "ambisonic-6",
        value: stem_format(33, 49),
        aax_name: "AAX_eStemFormat_Ambi_6_ACN",
        aax_order: None,
    },
    AaxStem {
        layout: "ambisonic-7",
        value: stem_format(34, 64),
        aax_name: "AAX_eStemFormat_Ambi_7_ACN",
        aax_order: None,
    },
    // L C R S
    AaxStem {
        layout: "lcrs",
        value: stem_format(3, 4),
        aax_name: "AAX_eStemFormat_LCRS",
        aax_order: Some(&[FL, FC, FR, BC]),
    },
    // L C R Ls Cs Rs
    AaxStem {
        layout: "6.0",
        value: stem_format(7, 6),
        aax_name: "AAX_eStemFormat_6_0",
        aax_order: Some(&[FL, FC, FR, BL, BC, BR]),
    },
    // L C R Ls Cs Rs LFE
    AaxStem {
        layout: "6.1",
        value: stem_format(8, 7),
        aax_name: "AAX_eStemFormat_6_1",
        aax_order: Some(&[FL, FC, FR, BL, BC, BR, LFE]),
    },
    // L C R Lss Rss Lsr Rsr Lts Rts (the only height pair, Nova's TFL/TFR as for 7.1.2)
    AaxStem {
        layout: "7.0.2",
        value: stem_format(20, 9),
        aax_name: "AAX_eStemFormat_7_0_2",
        aax_order: Some(&[FL, FC, FR, SL, SR, BL, BR, TFL, TFR]),
    },
];

fn stem(layout: &str) -> Option<&'static AaxStem> {
    AAX_STEMS.iter().find(|stem| stem.layout == layout)
}

/// The `AAX_ePlugInCategory` bit of a plugin.toml `aax_categories` value.
///
/// # Errors
///
/// [`Error::Invalid`](crate::Error::Invalid) when `category` isn't one of the `aax_categories`
/// values (`eq`, `dynamics`, ... `midi-effect`).
pub fn aax_category_bits(category: &str) -> Result<u32> {
    Ok(match category {
        "eq" => 0x0000_0001,
        "dynamics" => 0x0000_0002,
        "pitch-shift" => 0x0000_0004,
        "reverb" => 0x0000_0008,
        "delay" => 0x0000_0010,
        "modulation" => 0x0000_0020,
        "harmonic" => 0x0000_0040,
        "noise-reduction" => 0x0000_0080,
        "dither" => 0x0000_0100,
        "sound-field" => 0x0000_0200,
        "hardware-generator" => 0x0000_0400,
        "software-generator" => 0x0000_0800,
        "wrapped-plugin" => 0x0000_1000,
        "effect" => 0x0000_2000,
        "midi-effect" => 0x0001_0000,
        _ => {
            return Err(invalid(
                "plugin.aax_categories",
                format_args!("{category:?} isn't one AAX has"),
            ));
        }
    })
}

/// The value clap-wrapper gets for a stem: `"none"` (an instrument's input) or a layout
/// name from plugin.toml.
///
/// # Errors
///
/// [`Error::Invalid`](crate::Error::Invalid) when `format` is neither `"none"` nor a layout AAX
/// has a stem format for ([`aax_layout_names`]).
pub fn aax_stem_format_value(format: &str) -> Result<u32> {
    if format == "none" {
        return Ok(AAX_STEM_NONE);
    }
    let stem = stem(format).ok_or_else(|| {
        invalid(
            "ids.aax_plugin_ids",
            format_args!(
                "{format:?} isn't one AAX has (one of none, {})",
                aax_layout_names()
            ),
        )
    })?;
    Ok(stem.value)
}

/// The layout an AAX stem format is (`AAX_eStemFormat_6_0` is `"6.0"`), so a stem picks
/// among a plugin's layouts by speakers, not only by channel count. `None` for a stem
/// format no Nova layout is.
pub fn aax_stem_layout(value: u32) -> Option<&'static str> {
    AAX_STEMS
        .iter()
        .find(|stem| stem.value == value)
        .map(|stem| stem.layout)
}

/// The SDK name of the AAX stem format a layout becomes, e.g. `AAX_eStemFormat_7_1_DTS`.
pub fn aax_stem_format_name(layout: &str) -> Option<&'static str> {
    stem(layout).map(|stem| stem.aax_name)
}

/// The layouts AAX can carry, for error messages.
pub fn aax_layout_names() -> String {
    AAX_STEMS
        .iter()
        .map(|stem| stem.layout)
        .collect::<Vec<_>>()
        .join(", ")
}

/// For a layout whose AAX channel order differs from Nova's CLAP order: `map[n]` is the
/// AAX channel that CLAP channel `n` reads or writes. `None` when the orders agree
/// (mono, stereo, ambisonics) or for `"none"`.
pub fn aax_channel_map(layout: &str) -> Option<Vec<u8>> {
    let aax_order = stem(layout)?.aax_order?;
    let LayoutKindSpec::Surround(clap_order) = layouts::layout(layout)?.kind else {
        return None;
    };
    clap_order
        .iter()
        .map(|position| {
            aax_order
                .iter()
                .position(|aax| aax == position)
                .map(|index| index as u8)
        })
        .collect()
}

/// The AAX aux output stem an extra output bus becomes: mono or stereo by its width, the
/// only aux outputs Pro Tools has. `None` for a wider bus.
pub fn aax_aux_stem_format(channels: u32) -> Option<u32> {
    match channels {
        1 => Some(AAX_STEM_MONO),
        2 => Some(AAX_STEM_STEREO),
        _ => None,
    }
}

/// plugin.toml `meter` values and the `CLAP_AAX_METER_*` code each becomes.
pub const METER_KINDS: &[(&str, u32)] = &[
    ("input", 0),
    ("output", 1),
    ("gain-reduction", 2),
    ("expander-gain-reduction", 3),
    ("analysis", 4),
    ("other", 5),
];

/// The `CLAP_AAX_METER_*` code for a plugin.toml `meter` value.
///
/// # Errors
///
/// [`Error::Invalid`](crate::Error::Invalid) when `kind` isn't one of [`METER_KINDS`].
pub fn aax_meter_type(kind: &str) -> Result<u32> {
    METER_KINDS
        .iter()
        .find(|(name, _)| *name == kind)
        .map(|(_, code)| *code)
        .ok_or_else(|| {
            invalid(
                "meter",
                format_args!(
                    "{kind:?} isn't a meter type (one of {})",
                    meter_kind_names()
                ),
            )
        })
}

/// Every plugin.toml `meter` value, for messages.
pub fn meter_kind_names() -> String {
    let names: Vec<&str> = METER_KINDS.iter().map(|(name, _)| *name).collect();
    names.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_meter_kind_has_an_aax_code() {
        let names: Vec<&str> = METER_KINDS.iter().map(|(name, _)| *name).collect();
        let kinds: Vec<&str> = nova_params::MeterKind::ALL
            .iter()
            .map(|kind| kind.as_str())
            .collect();
        assert_eq!(names, kinds);
    }

    #[test]
    fn each_stem_format_is_one_layout() {
        for stem in AAX_STEMS {
            assert_eq!(
                aax_stem_layout(stem.value),
                Some(stem.layout),
                "{}",
                stem.aax_name
            );
        }
        assert_eq!(aax_stem_layout(AAX_STEM_NONE), None);
    }

    #[test]
    fn every_nova_layout_has_an_aax_stem_with_a_full_channel_map() {
        // Discrete layouts have no speakers and no AAX stem.
        assert!(stem("discrete-3").is_none());
        for layout in layouts::LAYOUTS {
            let stem =
                stem(layout.name).unwrap_or_else(|| panic!("{} has no AAX stem", layout.name));
            match (layout.kind, stem.aax_order) {
                (LayoutKindSpec::Surround(positions), Some(order)) => {
                    assert_eq!(order.len(), positions.len(), "{}", layout.name);
                    let map = aax_channel_map(layout.name)
                        .unwrap_or_else(|| panic!("{}: a speaker is missing", layout.name));
                    // A permutation: every AAX channel is used exactly once.
                    let mut seen = map;
                    seen.sort_unstable();
                    assert_eq!(
                        seen,
                        (0..positions.len() as u8).collect::<Vec<_>>(),
                        "{}",
                        layout.name
                    );
                }
                (LayoutKindSpec::Surround(_), None) => {
                    panic!("{} needs an AAX order", layout.name)
                }
                (_, order) => {
                    assert!(order.is_none(), "{}", layout.name);
                    assert!(aax_channel_map(layout.name).is_none());
                }
            }
        }
    }

    #[test]
    fn surround_maps_follow_the_aax_order() {
        // CLAP 5.1 is L R C LFE Ls Rs; AAX 5.1 is L C R Ls Rs LFE.
        assert_eq!(aax_channel_map("5.1").unwrap(), [0, 2, 1, 5, 3, 4]);
        assert_eq!(aax_channel_map("lcr").unwrap(), [0, 2, 1]);
        assert_eq!(aax_channel_map("quad").unwrap(), [0, 1, 2, 3]);
        // CLAP 7.1 is L R C LFE Lsr Rsr Lss Rss; AAX 7.1 DTS is L C R Lss Rss Lsr Rsr LFE.
        assert_eq!(aax_channel_map("7.1").unwrap(), [0, 2, 1, 7, 5, 6, 3, 4]);
        assert_eq!(
            aax_channel_map("7.1.4").unwrap(),
            [0, 2, 1, 7, 5, 6, 3, 4, 8, 9, 10, 11]
        );
        // The top-side pair comes before the top-rear pair in AAX 7.1.6.
        assert_eq!(
            aax_channel_map("7.1.6").unwrap(),
            [0, 2, 1, 7, 5, 6, 3, 4, 8, 9, 12, 13, 10, 11]
        );
        // The wide pair follows the front three in AAX 9.1.6.
        assert_eq!(
            aax_channel_map("9.1.6").unwrap(),
            [0, 2, 1, 9, 7, 8, 5, 6, 10, 11, 14, 15, 12, 13, 3, 4]
        );
        assert!(aax_channel_map("stereo").is_none());
        assert!(aax_channel_map("ambisonic-3").is_none());
    }

    #[test]
    fn stem_values() {
        // AAX_Enums.h: AAX_STEM_FORMAT(-100, 0), (0, 1), (1, 2), (6, 6), (34, 64), (30, 16),
        // (3, 4), (20, 9).
        assert_eq!(aax_stem_format_value("none").unwrap(), 0xFF9C_0000);
        assert_eq!(aax_stem_format_value("mono").unwrap(), 1);
        assert_eq!(aax_stem_format_value("stereo").unwrap(), 0x0001_0002);
        assert_eq!(aax_stem_format_value("5.1").unwrap(), 0x0006_0006);
        assert_eq!(aax_stem_format_value("ambisonic-7").unwrap(), 0x0022_0040);
        assert_eq!(aax_stem_format_value("9.1.6").unwrap(), 0x001e_0010);
        assert!(aax_stem_format_value("discrete-3").is_err());
        assert_eq!(aax_stem_format_value("lcrs").unwrap(), 0x0003_0004);
        assert_eq!(aax_stem_format_value("7.0.2").unwrap(), 0x0014_0009);
        // The channel count is the low half of every value.
        for stem in AAX_STEMS {
            if let Some(layout) = layouts::layout(stem.layout) {
                assert_eq!(stem.value & 0xFFFF, layout.channels, "{}", stem.layout);
            }
        }
        assert_eq!(aax_aux_stem_format(2), Some(0x0001_0002));
        assert_eq!(aax_aux_stem_format(6), None);
        assert_eq!(aax_stem_format_name("6.1"), Some("AAX_eStemFormat_6_1"));
        assert_eq!(aax_channel_map("6.1").unwrap(), [0, 2, 1, 6, 3, 5, 4]);
        assert_eq!(aax_channel_map("lcrs").unwrap(), [0, 2, 1, 3]);
        let mut values: Vec<u32> = AAX_STEMS.iter().map(|stem| stem.value).collect();
        values.sort_unstable();
        values.dedup();
        assert_eq!(values.len(), AAX_STEMS.len(), "codes are unique");
        assert_eq!(aax_meter_type("gain-reduction").unwrap(), 2);
        assert!(aax_meter_type("gr").is_err());
    }
}
