//! The audio ports of one layout variant: a port per channel, each bus a port group
//! (`pg:`) of the class its channels make, each channel designated by its speaker where
//! the port-groups vocabulary names one. Channels keep the order every other format
//! uses, so a host that wires by index gets the same channels.

use std::fmt::Write as _;

use nova_lv2_sys::ports::Layout;
use nova_manifest::layouts::{LayoutKindSpec, LayoutSpec};
use nova_manifest::lv2::Lv2Variant;
use nova_manifest::nova_schema::BusDirection;

use crate::symbols::Symbols;
use crate::turtle::string;
use crate::{PluginSource, Result};

/// One bus of the plugin: the main input or output, or a `[[bus]]`.
struct Bus {
    /// What its group's IRI ends with: `audio-in`, `audio-out`, `bus-<key>`.
    fragment: String,
    /// Its group's symbol.
    symbol: String,
    /// The stem of its ports' symbols: `in`, `out`, or the bus's key.
    stem: String,
    /// What hosts show for the group, and before each channel's name.
    name: String,
    layout: &'static LayoutSpec,
    input: bool,
    main: bool,
    optional: bool,
}

/// The buses of one variant, main first then the `[[bus]]`es, inputs then outputs: the
/// order the plugin's own port list has in that layout with its default bus set.
pub(crate) struct AudioPorts {
    buses: Vec<Bus>,
    /// What every group IRI starts with: the plugin URI and, for a variant, its suffix.
    base: String,
}

impl AudioPorts {
    /// The buses of `variant`; `groups` hands out group symbols, after the parameter
    /// groups took theirs.
    pub(crate) fn of(
        plugin: &PluginSource<'_>,
        variant: &Lv2Variant,
        groups: &mut Symbols,
    ) -> Result<Self> {
        let nova = plugin.manifest;
        let suffix = variant.suffix();
        let base = if suffix.is_empty() {
            format!("{}#", plugin.product.lv2_uri)
        } else {
            format!("{}#{suffix}-", plugin.product.lv2_uri)
        };
        let default_set = nova.audio.bus_configs.first();
        let mut buses = Vec::new();
        for input in [true, false] {
            let main = if input { variant.input } else { variant.output };
            if let Some(layout) = main {
                let (stem, name, fallback) = if input {
                    ("in", &nova.audio.main_input_name, "Main In")
                } else {
                    ("out", &nova.audio.main_output_name, "Main Out")
                };
                buses.push(Bus {
                    fragment: format!("audio-{stem}"),
                    symbol: groups.take(stem),
                    stem: stem.to_string(),
                    name: if name.is_empty() { fallback } else { name }.to_string(),
                    layout,
                    input,
                    main: true,
                    optional: false,
                });
            }
            let direction = if input {
                BusDirection::Input
            } else {
                BusDirection::Output
            };
            let limit = default_set
                .and_then(|set| if input { set.inputs } else { set.outputs })
                .map_or(usize::MAX, |count| count as usize);
            for bus in nova
                .buses
                .iter()
                .filter(|bus| bus.direction == direction)
                .take(limit)
            {
                buses.push(Bus {
                    fragment: format!("bus-{}", bus.key),
                    symbol: groups.take(&bus.key),
                    stem: bus.key.clone(),
                    name: bus.name.clone(),
                    layout: bus.layout_spec()?,
                    input,
                    main: false,
                    optional: !bus.default_active,
                });
            }
        }
        Ok(Self { buses, base })
    }

    /// Each input (or output) bus's channel count, in port order.
    pub(crate) fn channels(&self, input: bool) -> Vec<u32> {
        self.buses
            .iter()
            .filter(|bus| bus.input == input)
            .map(|bus| bus.layout.channels)
            .collect()
    }

    fn group_iri(&self, bus: &Bus) -> String {
        format!("<{}{}>", self.base, bus.fragment)
    }

    fn main(&self, input: bool) -> Option<&Bus> {
        self.buses.iter().find(|bus| bus.main && bus.input == input)
    }

    /// What the plugin says of its main groups (`pg:mainInput`, `pg:mainOutput`).
    pub(crate) fn main_groups(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some(bus) = self.main(true) {
            lines.push(format!("pg:mainInput {}", self.group_iri(bus)));
        }
        if let Some(bus) = self.main(false) {
            lines.push(format!("pg:mainOutput {}", self.group_iri(bus)));
        }
        lines
    }

    /// Each bus's group: its class, its direction, its name, and what it relates to (the
    /// main input a side-chain belongs to, the input the main output comes from).
    pub(crate) fn groups(&self) -> Vec<String> {
        let main_input = self.main(true).map(|bus| self.group_iri(bus));
        self.buses
            .iter()
            .map(|bus| {
                let direction = if bus.input {
                    "pg:InputGroup"
                } else {
                    "pg:OutputGroup"
                };
                let mut node = format!(
                    "{}\n    a {} , {direction} ;\n    lv2:symbol {} ;\n    lv2:name {}",
                    self.group_iri(bus),
                    group_class(bus.layout),
                    string(&bus.symbol),
                    string(&bus.name)
                );
                match (&main_input, bus.input, bus.main) {
                    (Some(main), true, false) => {
                        let _ = write!(node, " ;\n    pg:sideChainOf {main}");
                    }
                    (Some(main), false, true) => {
                        let _ = write!(node, " ;\n    pg:source {main}");
                    }
                    _ => {}
                }
                node.push_str(" .");
                node
            })
            .collect()
    }

    /// Each channel's port, numbered as `layout` says.
    pub(crate) fn ports(&self, layout: &Layout, symbols: &mut Symbols) -> Vec<String> {
        let mut out = Vec::new();
        for input in [true, false] {
            let firsts = if input {
                &layout.inputs
            } else {
                &layout.outputs
            };
            let buses = self.buses.iter().filter(|bus| bus.input == input);
            for (bus, (first, _)) in buses.zip(firsts) {
                let stem_name = match (bus.main, bus.input) {
                    (true, true) => "In",
                    (true, false) => "Out",
                    (false, _) => &bus.name,
                };
                for index in 0..bus.layout.channels {
                    let channel = channel(bus.layout, index);
                    let symbol = symbols.take(&format!("{}{}", bus.stem, channel.symbol));
                    let mut lines = vec![
                        format!(
                            "a lv2:{} , lv2:AudioPort",
                            if input { "InputPort" } else { "OutputPort" }
                        ),
                        format!("lv2:index {}", first + index),
                        format!("lv2:symbol {}", string(&symbol)),
                        format!(
                            "lv2:name {}",
                            string(&format!("{stem_name}{}", channel.name))
                        ),
                    ];
                    let mut properties = Vec::new();
                    if input && !bus.main {
                        properties.push("lv2:isSideChain");
                    }
                    if bus.optional {
                        properties.push("lv2:connectionOptional");
                    }
                    if !properties.is_empty() {
                        lines.push(format!("lv2:portProperty {}", properties.join(" , ")));
                    }
                    lines.push(format!("pg:group {}", self.group_iri(bus)));
                    if let Some(designation) = channel.designation {
                        lines.push(format!("lv2:designation {designation}"));
                    }
                    out.push(format!("[\n        {}\n    ]", lines.join(" ;\n        ")));
                }
            }
        }
        out
    }
}

/// One channel of a layout: what its port's symbol and name end with, and the
/// port-groups channel it is, if the vocabulary has one.
#[derive(Debug, PartialEq, Eq)]
struct Channel {
    symbol: String,
    name: String,
    designation: Option<String>,
}

/// Each speaker position's label and port-groups channel. Nova reads positions 4 and 5
/// as the surround pair, which the vocabulary calls rear, and 9 and 10 as the side pair.
const SPEAKERS: [(&str, Option<&str>); 22] = [
    ("L", Some("pg:left")),
    ("R", Some("pg:right")),
    ("C", Some("pg:center")),
    ("LFE", Some("pg:lowFrequencyEffects")),
    ("Ls", Some("pg:rearLeft")),
    ("Rs", Some("pg:rearRight")),
    ("Lc", Some("pg:centerLeft")),
    ("Rc", Some("pg:centerRight")),
    ("Cs", Some("pg:rearCenter")),
    ("Lss", Some("pg:sideLeft")),
    ("Rss", Some("pg:sideRight")),
    ("Tc", None),
    ("Tfl", None),
    ("Tfc", None),
    ("Tfr", None),
    ("Trl", None),
    ("Trc", None),
    ("Trr", None),
    ("Tsl", None),
    ("Tsr", None),
    ("Lw", None),
    ("Rw", None),
];

/// The ambisonic channels the vocabulary names (ACN 0 to 15, third order).
const NAMED_ACN: u32 = 16;

fn channel(layout: &LayoutSpec, index: u32) -> Channel {
    let labelled = |label: &str, designation: Option<&str>| Channel {
        symbol: format!("_{}", label.to_ascii_lowercase()),
        name: format!(" {label}"),
        designation: designation.map(str::to_string),
    };
    match layout.kind {
        LayoutKindSpec::Mono => Channel {
            symbol: String::new(),
            name: String::new(),
            designation: Some("pg:center".to_string()),
        },
        LayoutKindSpec::Stereo => {
            let (label, designation) = SPEAKERS[index.min(1) as usize];
            labelled(label, designation)
        }
        LayoutKindSpec::Surround(positions) => {
            match positions
                .get(index as usize)
                .and_then(|position| SPEAKERS.get(usize::from(*position)))
            {
                Some((label, designation)) => labelled(label, *designation),
                None => labelled(&(index + 1).to_string(), None),
            }
        }
        LayoutKindSpec::Ambisonic(_) => Channel {
            symbol: format!("_acn{index}"),
            name: format!(" ACN{index}"),
            designation: (index < NAMED_ACN).then(|| format!("pg:ACN{index}")),
        },
        LayoutKindSpec::Discrete => labelled(&(index + 1).to_string(), None),
    }
}

/// The surround groups of the vocabulary, by the channels each has.
const SURROUND_GROUPS: &[(&str, &[&str])] = &[
    (
        "pg:ThreePointZeroGroup",
        &["pg:left", "pg:right", "pg:rearCenter"],
    ),
    (
        "pg:FourPointZeroGroup",
        &["pg:left", "pg:center", "pg:right", "pg:rearCenter"],
    ),
    (
        "pg:FivePointZeroGroup",
        &[
            "pg:left",
            "pg:center",
            "pg:right",
            "pg:rearLeft",
            "pg:rearRight",
        ],
    ),
    (
        "pg:FivePointOneGroup",
        &[
            "pg:left",
            "pg:center",
            "pg:right",
            "pg:rearLeft",
            "pg:rearRight",
            "pg:lowFrequencyEffects",
        ],
    ),
    (
        "pg:SixPointOneGroup",
        &[
            "pg:left",
            "pg:center",
            "pg:right",
            "pg:sideLeft",
            "pg:sideRight",
            "pg:rearCenter",
            "pg:lowFrequencyEffects",
        ],
    ),
    (
        "pg:SevenPointOneGroup",
        &[
            "pg:left",
            "pg:center",
            "pg:right",
            "pg:sideLeft",
            "pg:sideRight",
            "pg:rearLeft",
            "pg:rearRight",
            "pg:lowFrequencyEffects",
        ],
    ),
    (
        "pg:SevenPointOneWideGroup",
        &[
            "pg:left",
            "pg:centerLeft",
            "pg:center",
            "pg:centerRight",
            "pg:right",
            "pg:rearLeft",
            "pg:rearRight",
            "pg:lowFrequencyEffects",
        ],
    ),
];

/// A layout's group class: the vocabulary's own for mono, stereo, first- to third-order
/// ambisonics and the surround layouts whose channels it names exactly; otherwise the
/// discrete (or ambisonic) group, its channels designated where they can be.
fn group_class(layout: &LayoutSpec) -> &'static str {
    match layout.kind {
        LayoutKindSpec::Mono => "pg:MonoGroup",
        LayoutKindSpec::Stereo => "pg:StereoGroup",
        LayoutKindSpec::Ambisonic(1) => "pg:AmbisonicBH1P1Group",
        LayoutKindSpec::Ambisonic(2) => "pg:AmbisonicBH2P2Group",
        LayoutKindSpec::Ambisonic(3) => "pg:AmbisonicBH3P3Group",
        LayoutKindSpec::Ambisonic(_) => "pg:AmbisonicGroup",
        LayoutKindSpec::Discrete => "pg:DiscreteGroup",
        LayoutKindSpec::Surround(_) => {
            let designations: Option<Vec<String>> = (0..layout.channels)
                .map(|index| channel(layout, index).designation)
                .collect();
            let Some(mut designations) = designations else {
                return "pg:DiscreteGroup";
            };
            designations.sort_unstable();
            SURROUND_GROUPS
                .iter()
                .find(|(_, channels)| {
                    let mut expected = channels.to_vec();
                    expected.sort_unstable();
                    expected
                        .iter()
                        .copied()
                        .eq(designations.iter().map(String::as_str))
                })
                .map_or("pg:DiscreteGroup", |(class, _)| class)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(name: &str) -> &'static LayoutSpec {
        nova_manifest::layouts::layout(name).unwrap()
    }

    #[test]
    fn layouts_take_the_group_class_whose_channels_they_have() {
        assert_eq!(group_class(layout("mono")), "pg:MonoGroup");
        assert_eq!(group_class(layout("stereo")), "pg:StereoGroup");
        assert_eq!(group_class(layout("lcrs")), "pg:FourPointZeroGroup");
        assert_eq!(group_class(layout("5.0")), "pg:FivePointZeroGroup");
        assert_eq!(group_class(layout("5.1")), "pg:FivePointOneGroup");
        assert_eq!(group_class(layout("7.1")), "pg:SevenPointOneGroup");
        // L R C: the vocabulary's 3.0 has a rear centre, not a front one.
        assert_eq!(group_class(layout("lcr")), "pg:DiscreteGroup");
        // 6.1's surround pair is rear in Nova's order, side in the vocabulary's 6.1.
        assert_eq!(group_class(layout("6.1")), "pg:DiscreteGroup");
        assert_eq!(group_class(layout("7.1.4")), "pg:DiscreteGroup");
        assert_eq!(group_class(layout("ambisonic-1")), "pg:AmbisonicBH1P1Group");
        assert_eq!(group_class(layout("ambisonic-7")), "pg:AmbisonicGroup");
        assert_eq!(group_class(layout("discrete-4")), "pg:DiscreteGroup");
    }

    #[test]
    fn channels_are_named_by_speaker_in_the_order_other_formats_use() {
        let five_one: Vec<(String, Option<String>)> = (0..6)
            .map(|index| {
                let channel = channel(layout("5.1"), index);
                (channel.symbol, channel.designation)
            })
            .collect();
        let expected = [
            ("_l", "left"),
            ("_r", "right"),
            ("_c", "center"),
            ("_lfe", "lowFrequencyEffects"),
            ("_ls", "rearLeft"),
            ("_rs", "rearRight"),
        ]
        .map(|(symbol, designation)| (symbol.to_string(), Some(format!("pg:{designation}"))));
        assert_eq!(five_one, expected);
        let height = channel(layout("7.1.4"), 8);
        assert_eq!((height.symbol.as_str(), height.designation), ("_tfl", None));
        assert_eq!(channel(layout("mono"), 0).symbol, "");
        let acn = channel(layout("ambisonic-7"), 20);
        assert_eq!((acn.name.as_str(), acn.designation), (" ACN20", None));
        assert_eq!(channel(layout("discrete-4"), 3).symbol, "_4");
    }
}
