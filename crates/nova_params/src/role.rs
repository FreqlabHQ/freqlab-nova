//! [`ParamRole`]: what a parameter is to a host that can act on it.

/// A host-facing parameter role (VST3 `IParameterFunctionName`; plugin.toml `role`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ParamRole {
    /// The dry/wet mix.
    DryWet,
    /// A gain-reduction meter (a read-only parameter).
    GainReduction,
    /// A switch that trades quality for lower latency.
    LowLatency,
    /// A trigger that randomises the plugin's settings.
    Randomize,
}

impl ParamRole {
    /// Every role. A slice, so that a new role changes no type.
    pub const ALL: &'static [Self] = &[
        Self::DryWet,
        Self::GainReduction,
        Self::LowLatency,
        Self::Randomize,
    ];

    /// The plugin.toml spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DryWet => "dry-wet",
            Self::GainReduction => "gain-reduction",
            Self::LowLatency => "low-latency",
            Self::Randomize => "randomize",
        }
    }

    /// The role with this plugin.toml spelling.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|role| role.as_str() == name)
    }
}

#[cfg(test)]
mod tests {
    use super::ParamRole;

    #[test]
    fn roles_read_back_from_their_plugin_toml_names() {
        for &role in ParamRole::ALL {
            assert_eq!(ParamRole::from_name(role.as_str()), Some(role));
        }
        assert_eq!(ParamRole::from_name(""), None);
    }
}
