//! The AU unit and display curve of a parameter, alike from Nova's AU backends and through
//! clap-wrapper's AU build (`com.freqlab.nova.au-param-unit/1`), so hosts and sessions see
//! the same parameter whichever backend built the plugin. The numbers are
//! `AudioUnitParameterUnit` and `AudioUnitParameterOptions` values from
//! `AudioUnitProperties.h`.

use nova_plugin_api::{DisplayCurve, ParamInfo};

/// `kAudioUnitParameterUnit_*`.
#[allow(missing_docs, reason = "each is the SDK constant of the same name")]
pub mod unit {
    pub const GENERIC: u32 = 0;
    pub const INDEXED: u32 = 1;
    pub const BOOLEAN: u32 = 2;
    pub const PERCENT: u32 = 3;
    pub const SECONDS: u32 = 4;
    pub const SAMPLE_FRAMES: u32 = 5;
    pub const HERTZ: u32 = 8;
    pub const CENTS: u32 = 9;
    pub const RELATIVE_SEMITONES: u32 = 10;
    pub const DECIBELS: u32 = 13;
    pub const LINEAR_GAIN: u32 = 14;
    pub const DEGREES: u32 = 15;
    pub const OCTAVES: u32 = 21;
    pub const BPM: u32 = 22;
    pub const BEATS: u32 = 23;
    pub const MILLISECONDS: u32 = 24;
    pub const RATIO: u32 = 25;
    pub const CUSTOM_UNIT: u32 = 26;
}

/// `kAudioUnitParameterFlag_Display*`.
#[allow(missing_docs, reason = "each is the SDK constant of the same name")]
pub mod display {
    pub const SQUARE_ROOT: u32 = 1 << 16;
    pub const SQUARED: u32 = 2 << 16;
    pub const CUBED: u32 = 3 << 16;
    pub const CUBE_ROOT: u32 = 4 << 16;
    pub const LOGARITHMIC: u32 = 1 << 22;
}

/// AU's flag for the curve a host's own control follows. AU names what the host does to the
/// value to get the travel: a value that grows with the travel squared is shown through its
/// square root.
pub fn display_flags(curve: DisplayCurve) -> u32 {
    match curve {
        DisplayCurve::Linear => 0,
        DisplayCurve::Logarithmic => display::LOGARITHMIC,
        DisplayCurve::Squared => display::SQUARE_ROOT,
        DisplayCurve::Cubed => display::CUBE_ROOT,
        DisplayCurve::SquareRoot => display::SQUARED,
        DisplayCurve::CubeRoot => display::CUBED,
    }
}

/// The unit and display flags a parameter is reported with, `is_meter` for a read-only
/// meter (plugin.toml `meter`). A meter in dB is shown in dB; a meter without a unit and with
/// no negative values is a linear gain, which hosts draw on a logarithmic scale as they draw
/// their own level meters. Any other meter, and every other parameter, takes its unit
/// text's unit ([`unit_of`]) and the plugin's curve ([`display_flags`]).
pub fn unit_and_display(info: &ParamInfo, is_meter: bool, curve: DisplayCurve) -> (u32, u32) {
    let unit = unit_of(info);
    let is_linear_gain =
        is_meter && unit == unit::GENERIC && !info.flags.is_stepped && info.min_value >= 0.0;
    if is_linear_gain {
        (unit::LINEAR_GAIN, display::LOGARITHMIC)
    } else {
        (unit, display_flags(curve))
    }
}

/// Stepped parameters are indexed (named values) or boolean; the rest take the AU unit their
/// unit text names, so hosts label and scale them.
///
/// A stepped number whose range doesn't start at 0 (voices 1 to 16) is generic: an
/// indexed parameter's value strings run from its minimum, and hosts disagree on whether
/// the first names the minimum or 0, which would label every step one off. Hosts show its
/// value through `ParameterStringFromValue` instead.
pub fn unit_of(info: &ParamInfo) -> u32 {
    if info.flags.is_stepped {
        return if info.min_value == 0.0 && info.max_value == 1.0 && !info.flags.is_enum {
            unit::BOOLEAN
        } else if info.min_value == 0.0 || info.flags.is_enum {
            unit::INDEXED
        } else {
            unit_from_text(&info.unit)
        };
    }
    unit_from_text(&info.unit)
}

/// The text hosts label a [`unit::CUSTOM_UNIT`] parameter with; `None` for any other unit.
pub fn unit_name(info: &ParamInfo) -> Option<&str> {
    (unit_of(info) == unit::CUSTOM_UNIT).then(|| info.unit.trim())
}

/// The AU unit a plugin's unit text names ("dB", "Hz", "ms", ...); a custom unit, which
/// hosts label with the text itself ([`unit_name`]), for any other; generic for none.
fn unit_from_text(text: &str) -> u32 {
    match text.trim() {
        "dB" | "db" | "dBFS" => unit::DECIBELS,
        "Hz" | "hz" => unit::HERTZ,
        "ms" => unit::MILLISECONDS,
        "s" | "sec" | "seconds" => unit::SECONDS,
        "%" => unit::PERCENT,
        "ct" | "cents" => unit::CENTS,
        "st" | "semitones" => unit::RELATIVE_SEMITONES,
        "°" | "deg" | "degrees" => unit::DEGREES,
        "BPM" | "bpm" => unit::BPM,
        "oct" | "octaves" => unit::OCTAVES,
        "samples" | "smp" => unit::SAMPLE_FRAMES,
        "beats" => unit::BEATS,
        ":1" | "ratio" => unit::RATIO,
        "" => unit::GENERIC,
        _ => unit::CUSTOM_UNIT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_plugin_api::ParamFlags;

    fn info(stepped: bool, min: f64, max: f64, unit: &str) -> ParamInfo {
        ParamInfo {
            id: 1,
            name: "Gain".into(),
            module: String::new(),
            unit: unit.into(),
            min_value: min,
            max_value: max,
            default_value: min,
            flags: ParamFlags {
                is_stepped: stepped,
                ..ParamFlags::default()
            },
        }
    }

    #[test]
    fn units_follow_the_text_and_steps() {
        assert_eq!(unit_of(&info(false, -60.0, 12.0, "dB")), unit::DECIBELS);
        assert_eq!(unit_of(&info(false, 20.0, 20e3, " Hz ")), unit::HERTZ);
        assert_eq!(unit_of(&info(false, 0.0, 1.0, "")), unit::GENERIC);
        assert_eq!(unit_of(&info(true, 0.0, 1.0, "")), unit::BOOLEAN);
        assert_eq!(unit_of(&info(true, 0.0, 3.0, "")), unit::INDEXED);
        assert_eq!(unit_of(&info(true, 1.0, 16.0, "")), unit::GENERIC);
        let furlongs = info(false, 0.0, 8.0, " furlongs");
        assert_eq!(unit_of(&furlongs), unit::CUSTOM_UNIT);
        assert_eq!(unit_name(&furlongs), Some("furlongs"));
        assert_eq!(unit_name(&info(false, 0.0, 1.0, "dB")), None);
    }

    #[test]
    fn curves_become_the_flags_hosts_invert() {
        assert_eq!(display_flags(DisplayCurve::Linear), 0);
        assert_eq!(display_flags(DisplayCurve::Logarithmic), 1 << 22);
        assert_eq!(display_flags(DisplayCurve::Squared), 1 << 16);
        assert_eq!(display_flags(DisplayCurve::CubeRoot), 3 << 16);
    }
}
