//! plugin.toml's `[audio]` section and `[[bus]]` tables: the main bus's layouts, the bus
//! sets, and the extra buses.

use std::collections::HashSet;

use serde::Deserialize;

use super::default_true;
use crate::{Result, invalid};

/// plugin.toml `[[bus]] direction`. At most [`MAX_AUX_BUSES`](super::MAX_AUX_BUSES) buses each way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BusDirection {
    /// `"input"`: an extra input such as a sidechain. In AAX an effect's first input bus is the
    /// mono side-chain.
    Input,
    /// `"output"`: an extra output such as a multi-out instrument's. Mono and stereo ones
    /// become AAX aux output stems.
    Output,
}

impl BusDirection {
    /// The plugin.toml spelling: `"input"` or `"output"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Output => "output",
        }
    }
}

/// An audio bus besides the main input and output: a sidechain input, or an extra output
/// of a multi-out instrument.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BusDecl {
    /// `key`: unique among the buses, written like a parameter key (lowercase letters, digits,
    /// `_`, `.`, `-`, starting with a letter). The DSP reaches buses of one direction in
    /// declaration order.
    pub key: String,
    /// `name`: the port's name in hosts, and the AAX aux output's name.
    pub name: String,
    /// `direction`: `"input"` or `"output"`. Required.
    pub direction: BusDirection,
    /// 1 (mono), 2 (stereo) or up to 64 discrete channels; stereo when neither this nor
    /// `layout` is set.
    #[serde(default)]
    pub channels: Option<u32>,
    /// A named layout (`"5.1"`, `"ambisonic-1"`, `"discrete-4"`, ...) instead of `channels`.
    #[serde(default)]
    pub layout: Option<String>,
    /// Whether hosts that keep a per-bus on/off switch (VST3) start with this bus on.
    /// CLAP ports always start active.
    #[serde(default = "default_true")]
    pub default_active: bool,
}

impl BusDecl {
    /// The bus's layout: `layout`, else mono or stereo from `channels`.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`](crate::Error::Invalid) when both `channels` and `layout` are set,
    /// `channels` isn't 1 to 64, or `layout` isn't a known layout name.
    pub fn layout_spec(&self) -> Result<&'static crate::layouts::LayoutSpec> {
        let name = match (&self.layout, self.channels) {
            (Some(_), Some(_)) => {
                return Err(invalid(
                    format_args!("bus {:?}", self.key),
                    "set channels or layout, not both",
                ));
            }
            (Some(name), None) => name.as_str(),
            (None, None) => "stereo",
            (None, Some(channels)) => {
                return crate::layouts::for_channel_count(channels).ok_or_else(|| {
                    invalid(
                        format_args!("bus {:?}", self.key),
                        format_args!(
                            "channels must be 1 to {}",
                            crate::layouts::MAX_DISCRETE_CHANNELS
                        ),
                    )
                });
            }
        };
        crate::layouts::layout(name).ok_or_else(|| {
            invalid(
                format_args!("bus {:?}", self.key),
                format_args!(
                    "unknown layout {name:?} (one of {})",
                    crate::layouts::names()
                ),
            )
        })
    }

    /// Channels of the bus's layout ([`Self::layout_spec`]); 2 when the declaration doesn't
    /// resolve.
    pub fn channel_count(&self) -> u32 {
        self.layout_spec().map_or(2, |layout| layout.channels)
    }
}

/// Main bus layouts (`[audio]`).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioSection {
    /// Layouts the host may choose for the main bus; the first is the default. Effects use
    /// the same layout on input and output.
    #[serde(default = "default_layouts")]
    pub layouts: Vec<String>,
    /// Input → output pairs instead, for effects whose input and output differ: wideners
    /// (`mono` → `stereo`), up/down-mixers, ambisonic decoders (`ambisonic-1` → `7.1.4`).
    /// The first is the default. Instruments leave `input` out.
    #[serde(default)]
    pub configs: Vec<IoConfigDecl>,
    /// Sets of extra buses a CLAP host may offer the user (CLAP audio-ports-config), e.g.
    /// "Main only" and "Multi-out". The first is the default. Empty: every `[[bus]]`.
    #[serde(default)]
    pub bus_configs: Vec<BusConfigDecl>,
    /// The main input's name for hosts: "Guitar In", "Mic". Empty: "Main In".
    #[serde(default)]
    pub main_input_name: String,
    /// The main output's name for hosts. Empty: "Main Out".
    #[serde(default)]
    pub main_output_name: String,
}

/// One `[audio] bus_configs` entry: the first `inputs` input buses and the first `outputs`
/// output buses (in declaration order) are present. Omitted counts mean every bus of
/// that direction.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BusConfigDecl {
    /// `name`: what the host shows for the set (`"Main + Dry"`). Not empty, unique among the
    /// sets.
    pub name: String,
    /// `inputs`: how many input buses the set has, counted from the first declared. `None`: all
    /// of them. At most the number declared.
    #[serde(default)]
    pub inputs: Option<u32>,
    /// `outputs`: how many output buses the set has, counted from the first declared. `None`:
    /// all of them. No two sets may have the same input and output counts.
    #[serde(default)]
    pub outputs: Option<u32>,
}

/// One main-bus configuration: what comes in and what goes out.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IoConfigDecl {
    /// `input`: the main input's layout name. Required for effects; `None` for instruments and
    /// note effects, which have no main input.
    #[serde(default)]
    pub input: Option<String>,
    /// `output`: the main output's layout name (`"stereo"`, `"7.1.4"`).
    pub output: String,
}

/// A resolved configuration: input layout (none for instruments) and output layout.
pub type IoConfigSpec = (
    Option<&'static crate::layouts::LayoutSpec>,
    &'static crate::layouts::LayoutSpec,
);

impl Default for AudioSection {
    fn default() -> Self {
        Self {
            layouts: default_layouts(),
            configs: Vec::new(),
            bus_configs: Vec::new(),
            main_input_name: String::new(),
            main_output_name: String::new(),
        }
    }
}

fn default_layouts() -> Vec<String> {
    vec!["stereo".into(), "mono".into()]
}

impl AudioSection {
    /// The main-bus configurations: `configs`, or `layouts` used the same way on input and
    /// output (no input for instruments). Configurations may share channel counts (5.1 and
    /// 6.0): a host that names speakers gets the configuration with them, one that gives
    /// only counts (AU can) the first listed.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`](crate::Error::Invalid) when a layout name is unknown, both `layouts`
    /// and `configs` are set, a config has an input though `has_main_input` is false or lacks
    /// one though it is true, `layouts` fails [`Self::layout_specs`], or two configurations
    /// have the same input and output layouts.
    pub fn io_config_specs(&self, has_main_input: bool) -> Result<Vec<IoConfigSpec>> {
        let lookup = |name: &str| {
            crate::layouts::layout(name).ok_or_else(|| {
                invalid(
                    "[audio] configs",
                    format_args!(
                        "unknown layout {name:?} (one of {})",
                        crate::layouts::names()
                    ),
                )
            })
        };
        let specs: Vec<IoConfigSpec> = if self.configs.is_empty() {
            self.layout_specs()?
                .into_iter()
                .map(|spec| (has_main_input.then_some(spec), spec))
                .collect()
        } else {
            if self.layouts != default_layouts() {
                return Err(invalid("[audio]", "set layouts or configs, not both"));
            }
            let mut specs = Vec::new();
            for config in &self.configs {
                let input = match (&config.input, has_main_input) {
                    (Some(name), true) => Some(lookup(name)?),
                    (None, true) => {
                        return Err(invalid(
                            "[audio] configs",
                            format_args!(
                                "output {:?} needs an input (effects have a main input)",
                                config.output
                            ),
                        ));
                    }
                    (Some(_), false) => {
                        return Err(invalid(
                            "[audio] configs",
                            "instruments and note effects have no main input; leave input out",
                        ));
                    }
                    (None, false) => None,
                };
                specs.push((input, lookup(&config.output)?));
            }
            specs
        };
        let mut seen = HashSet::new();
        for (input, output) in &specs {
            let names = (input.map_or("none", |layout| layout.name), output.name);
            if !seen.insert(names) {
                return Err(invalid(
                    "[audio] configs",
                    format_args!("{} in, {} out is listed twice", names.0, names.1),
                ));
            }
        }
        Ok(specs)
    }

    /// `layouts` resolved to their specs, in order (the first is the default). `configs` isn't
    /// looked at.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`](crate::Error::Invalid) when `layouts` is empty, names an unknown
    /// layout, or names one twice.
    pub fn layout_specs(&self) -> Result<Vec<&'static crate::layouts::LayoutSpec>> {
        let mut seen = HashSet::new();
        let mut specs = Vec::new();
        if self.layouts.is_empty() {
            return Err(invalid("[audio] layouts", "list at least one layout"));
        }
        for name in &self.layouts {
            let spec = crate::layouts::layout(name).ok_or_else(|| {
                invalid(
                    "[audio] layouts",
                    format_args!(
                        "unknown layout {name:?} (one of {})",
                        crate::layouts::names()
                    ),
                )
            })?;
            // Layouts may share a count (5.1 and 6.0); a host that gives only a count gets
            // the first.
            if !seen.insert(spec.name) {
                return Err(invalid(
                    "[audio] layouts",
                    format_args!("{name:?} is listed twice"),
                ));
            }
            specs.push(spec);
        }
        Ok(specs)
    }
}
