//! [`MeterKind`]: what a host meter shows for a read-only parameter.

/// What a read-only parameter measures, for hosts that draw it as a meter (plugin.toml
/// `meter`): Pro Tools' track meters, CLAP's gain-adjustment metering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MeterKind {
    /// The input level.
    Input,
    /// The output level.
    Output,
    /// A compressor's or limiter's gain reduction.
    GainReduction,
    /// An expander's or gate's gain reduction.
    ExpanderGainReduction,
    /// A level the plugin analyses (a side-chain, a band).
    Analysis,
    /// Anything else.
    Other,
}

impl MeterKind {
    /// Every kind. A slice, so that a new kind changes no type.
    pub const ALL: &'static [Self] = &[
        Self::Input,
        Self::Output,
        Self::GainReduction,
        Self::ExpanderGainReduction,
        Self::Analysis,
        Self::Other,
    ];

    /// The plugin.toml spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Output => "output",
            Self::GainReduction => "gain-reduction",
            Self::ExpanderGainReduction => "expander-gain-reduction",
            Self::Analysis => "analysis",
            Self::Other => "other",
        }
    }

    /// The kind with this plugin.toml spelling.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|kind| kind.as_str() == name)
    }

    /// Whether the meter shows gain the plugin takes away: its default value is no
    /// reduction, at one end of the range.
    pub const fn is_gain_reduction(self) -> bool {
        matches!(self, Self::GainReduction | Self::ExpanderGainReduction)
    }
}

#[cfg(test)]
mod tests {
    use super::MeterKind;

    #[test]
    fn kinds_read_back_from_their_plugin_toml_names() {
        for &kind in MeterKind::ALL {
            assert_eq!(MeterKind::from_name(kind.as_str()), Some(kind));
        }
        assert_eq!(MeterKind::from_name("level"), None);
    }
}
