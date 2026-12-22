//! A hosted plugin's parameters.

use clap_sys::ext::params::{
    CLAP_PARAM_IS_AUTOMATABLE, CLAP_PARAM_IS_BYPASS, CLAP_PARAM_IS_ENUM, CLAP_PARAM_IS_HIDDEN,
    CLAP_PARAM_IS_MODULATABLE, CLAP_PARAM_IS_PERIODIC, CLAP_PARAM_IS_READONLY,
    CLAP_PARAM_IS_STEPPED, clap_param_info,
};

use crate::strings::fixed_text;

/// A parameter as the plugin declares it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ParamInfo {
    /// The parameter's stable ID.
    pub id: u32,
    /// Display name.
    pub name: String,
    /// The group path, `/`-separated (`"Filter/Envelope"`).
    pub module: String,
    /// Lowest value, in the format's units (0 for VST3's normalised values).
    pub min: f64,
    /// Highest value, in the format's units (1 for VST3's normalised values).
    pub max: f64,
    /// Default value, in the format's units.
    pub default: f64,
    /// `CLAP_PARAM_*` flags.
    pub flags: u32,
}

impl ParamInfo {
    pub(crate) fn from_clap(info: &clap_param_info) -> Self {
        Self {
            id: info.id,
            name: fixed_text(&info.name),
            module: fixed_text(&info.module),
            min: info.min_value,
            max: info.max_value,
            default: info.default_value,
            flags: info.flags,
        }
    }

    fn has(&self, flag: u32) -> bool {
        self.flags & flag != 0
    }

    /// Takes whole-number values only (`min..=max` in steps of 1).
    pub fn is_stepped(&self) -> bool {
        self.has(CLAP_PARAM_IS_STEPPED)
    }

    /// A stepped parameter whose steps are named choices.
    pub fn is_enum(&self) -> bool {
        self.has(CLAP_PARAM_IS_ENUM)
    }

    /// Wraps around: `max` and `min` are the same position (a phase, an angle).
    pub fn is_periodic(&self) -> bool {
        self.has(CLAP_PARAM_IS_PERIODIC)
    }

    /// Not meant to be shown to the user.
    pub fn is_hidden(&self) -> bool {
        self.has(CLAP_PARAM_IS_HIDDEN)
    }

    /// An output (a meter): the host reads it, never sets it.
    pub fn is_read_only(&self) -> bool {
        self.has(CLAP_PARAM_IS_READONLY)
    }

    /// The plugin's own bypass.
    pub fn is_bypass(&self) -> bool {
        self.has(CLAP_PARAM_IS_BYPASS)
    }

    /// The host may automate it.
    pub fn is_automatable(&self) -> bool {
        self.has(CLAP_PARAM_IS_AUTOMATABLE)
    }

    /// The host may modulate it (offsets that don't change its stored value).
    pub fn is_modulatable(&self) -> bool {
        self.has(CLAP_PARAM_IS_MODULATABLE)
    }

    /// `value` mapped to 0..1 of the range.
    pub fn normalize(&self, value: f64) -> f64 {
        let span = self.max - self.min;
        if span > 0.0 {
            ((value - self.min) / span).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// The value at `normalized` (0..1) of the range, rounded for stepped parameters.
    pub fn denormalize(&self, normalized: f64) -> f64 {
        let value = self.min + normalized.clamp(0.0, 1.0) * (self.max - self.min);
        if self.is_stepped() {
            value.round()
        } else {
            value
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn param(min: f64, max: f64, flags: u32) -> ParamInfo {
        ParamInfo {
            id: 1,
            name: "p".into(),
            module: String::new(),
            min,
            max,
            default: min,
            flags,
        }
    }

    #[test]
    fn values_normalise_over_the_range_and_steps_round() {
        let gain = param(-60.0, 12.0, CLAP_PARAM_IS_AUTOMATABLE);
        assert_eq!(gain.normalize(-24.0), 0.5);
        assert_eq!(gain.denormalize(0.5), -24.0);
        assert_eq!(gain.normalize(100.0), 1.0);
        assert!(gain.is_automatable() && !gain.is_stepped());
        let mode = param(0.0, 3.0, CLAP_PARAM_IS_STEPPED | CLAP_PARAM_IS_ENUM);
        assert_eq!(mode.denormalize(0.45), 1.0);
        assert!(mode.is_enum());
        assert_eq!(param(1.0, 1.0, 0).normalize(1.0), 0.0, "an empty range");
    }
}
