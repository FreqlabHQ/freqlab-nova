//! One plugin's description: identity, class, features, and every port.

use std::fmt::Write as _;

use nova_lv2_sys::ports::{self, EVENT_PORT_BYTES, Layout, ParamPort};
use nova_manifest::PluginManifest;
use nova_manifest::nova_schema::{
    BusDirection, ParamKindDecl, PluginKind, ResolvedParam, TaperDecl,
};

use crate::symbols::Symbols;
use crate::turtle::{Document, all_prefixes, number, string};
use crate::{PluginSource, Result};

/// The longest `lv2:shortName` lv2core allows.
const SHORT_NAME_CHARS: usize = 16;
/// Most steps a float parameter's `pprops:rangeSteps` says; more is as good as continuous.
const MAX_RANGE_STEPS: f64 = 10_000.0;
/// The highest latency the latency port claims to report, in frames.
const MAX_LATENCY: f64 = 1_048_576.0;

/// The description file of `plugin`.
pub(crate) fn describe(
    manifest: &PluginManifest,
    plugin: &PluginSource<'_>,
    version: &str,
) -> Result<String> {
    let uri = &plugin.product.lv2_uri;
    let nova = plugin.manifest;
    let audio = AudioPorts::of(plugin)?;
    let slots: Vec<(ParamPort, Option<&ResolvedParam>)> = plugin
        .order
        .iter()
        .map(|key| {
            let param = plugin.params.iter().find(|param| &param.key == key);
            let slot = match param {
                None => ParamPort::Retired,
                Some(param) if param.bypass => ParamPort::Bypass,
                Some(param) if param.readonly => ParamPort::Output,
                Some(_) => ParamPort::Input,
            };
            (slot, param)
        })
        .collect();
    let layout = Layout::new(
        slots.iter().map(|(slot, _)| *slot),
        &audio.channels(true),
        &audio.channels(false),
    );
    let mut symbols = Symbols::new();
    let mut port_list = vec![
        event_port(true, plugin.product.midi_input),
        event_port(false, plugin.product.midi_output),
        fixed_port(ports::LATENCY),
        fixed_port(ports::ENABLED),
        fixed_port(ports::FREE_WHEELING),
    ];
    for ((key, (_, param)), (slot, index)) in plugin.order.iter().zip(&slots).zip(&layout.params) {
        let Some(index) = index else { continue };
        let symbol = symbols.take(key);
        port_list.push(match param {
            Some(param) => param_port(uri, param, *index, &symbol, *slot == ParamPort::Output),
            None => retired_port(*index, &symbol),
        });
    }
    port_list.extend(audio.ports(&layout, &mut symbols));

    let mut plugin_node = format!("<{uri}>\n    a lv2:Plugin");
    if let Some(class) = class(nova.plugin.kind, &plugin.product.clap_features) {
        let _ = write!(plugin_node, " , lv2:{class}");
    }
    // A DOAP project too, which `doap:name` and `doap:maintainer` describe.
    plugin_node.push_str(" , doap:Project ;\n");
    let _ = writeln!(
        plugin_node,
        "    doap:name {} ;",
        string(&plugin.product.plugin_name)
    );
    let mut maintainer = format!("foaf:name {}", string(&manifest.company_name));
    if !manifest.homepage_url.is_empty() {
        let _ = write!(maintainer, " ; foaf:homepage <{}>", manifest.homepage_url);
    }
    let _ = writeln!(plugin_node, "    doap:maintainer [ {maintainer} ] ;");
    let description = plugin
        .product
        .description
        .as_deref()
        .unwrap_or(&manifest.description);
    let _ = writeln!(plugin_node, "    rdfs:comment {} ;", string(description));
    let (minor, micro) = lv2_version(version);
    let _ = writeln!(
        plugin_node,
        "    lv2:minorVersion {minor} ;\n    lv2:microVersion {micro} ;"
    );
    plugin_node.push_str(
        "    lv2:requiredFeature urid:map ;\n    lv2:optionalFeature lv2:hardRTCapable , \
         lv2:isLive , opts:options , bufsz:boundedBlockLength , state:threadSafeRestore ;\n    \
         opts:supportedOption param:sampleRate , bufsz:maxBlockLength , \
         bufsz:nominalBlockLength ;\n    lv2:extensionData state:interface ;\n    lv2:port ",
    );
    plugin_node.push_str(&port_list.join(" , "));
    plugin_node.push_str(" .");

    let mut document = Document::new(&all_prefixes());
    document.line(&plugin_node);
    for group in &nova.groups {
        let mut node = format!(
            "<{uri}#group-{}>\n    a pg:Group ;\n    lv2:symbol {} ;\n    lv2:name {}",
            group.key,
            string(&group_symbol(&group.key)),
            string(&group.name)
        );
        if let Some(parent) = &group.parent {
            let _ = write!(node, " ;\n    pg:subGroupOf <{uri}#group-{parent}>");
        }
        node.push_str(" .");
        document.line(&node);
    }
    Ok(document.finish())
}

/// The LV2 version numbers of `version` (`major.minor.micro`): the minor version is
/// `major * 1000 + minor`, so versions keep their order in LV2's two numbers.
fn lv2_version(version: &str) -> (u64, u64) {
    let mut parts = version
        .split(['.', '-', '+'])
        .map(|part| part.parse::<u64>().unwrap_or(0));
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(0);
    let micro = parts.next().unwrap_or(0);
    (major.saturating_mul(1000).saturating_add(minor), micro)
}

/// The LV2 class a plugin of `kind` with CLAP `features` is listed under, besides
/// `lv2:Plugin`.
fn class(kind: PluginKind, features: &[String]) -> Option<&'static str> {
    match kind {
        PluginKind::Instrument => return Some("InstrumentPlugin"),
        PluginKind::NoteEffect => return Some("MIDIPlugin"),
        PluginKind::Effect => {}
    }
    features.iter().find_map(|feature| {
        Some(match feature.as_str() {
            "analyzer" => "AnalyserPlugin",
            "chorus" => "ChorusPlugin",
            "compressor" => "CompressorPlugin",
            "delay" => "DelayPlugin",
            "distortion" => "DistortionPlugin",
            "equalizer" => "EQPlugin",
            "expander" => "ExpanderPlugin",
            "filter" => "FilterPlugin",
            "flanger" => "FlangerPlugin",
            "gate" => "GatePlugin",
            "limiter" => "LimiterPlugin",
            "phaser" => "PhaserPlugin",
            "pitch-correction" | "pitch-shifter" => "PitchPlugin",
            "reverb" => "ReverbPlugin",
            "tremolo" => "ModulatorPlugin",
            "utility" => "UtilityPlugin",
            _ => return None,
        })
    })
}

/// The event input (`control`) or output (`notify`).
fn event_port(input: bool, midi: bool) -> String {
    let (direction, index, symbol, name) = if input {
        ("InputPort", ports::CONTROL, "control", "Control")
    } else {
        ("OutputPort", ports::NOTIFY, "notify", "Notify")
    };
    let mut supports = Vec::new();
    if midi {
        supports.push("midi:MidiEvent");
    }
    if input {
        supports.push("time:Position");
    }
    let mut port = format!(
        "[\n        a lv2:{direction} , atom:AtomPort ;\n        lv2:index {index} ;\n        \
         lv2:symbol \"{symbol}\" ;\n        lv2:name \"{name}\" ;\n        atom:bufferType \
         atom:Sequence ;\n"
    );
    if !supports.is_empty() {
        let _ = writeln!(port, "        atom:supports {} ;", supports.join(" , "));
    }
    let _ = write!(
        port,
        "        lv2:designation lv2:control ;\n        lv2:portProperty \
         lv2:connectionOptional ;\n        rsz:minimumSize {EVENT_PORT_BYTES}\n    ]"
    );
    port
}

/// The latency, enabled or free-wheeling port.
fn fixed_port(index: u32) -> String {
    let (direction, symbol, name, designation, default, max, properties) = match index {
        ports::LATENCY => (
            "OutputPort",
            "latency",
            "Latency",
            "lv2:latency",
            0.0,
            MAX_LATENCY,
            "lv2:reportsLatency , lv2:integer , lv2:connectionOptional , pprops:notOnGUI",
        ),
        ports::ENABLED => (
            "InputPort",
            "enabled",
            "Enabled",
            "lv2:enabled",
            1.0,
            1.0,
            "lv2:toggled , lv2:connectionOptional , pprops:notOnGUI",
        ),
        _ => (
            "InputPort",
            "freeWheeling",
            "Free-wheeling",
            "lv2:freeWheeling",
            0.0,
            1.0,
            "lv2:toggled , lv2:connectionOptional , pprops:notOnGUI",
        ),
    };
    let mut port = format!(
        "[\n        a lv2:{direction} , lv2:ControlPort ;\n        lv2:index {index} ;\n        \
         lv2:symbol \"{symbol}\" ;\n        lv2:name \"{name}\" ;\n        lv2:designation \
         {designation} ;\n        lv2:default {} ;\n        lv2:minimum 0.0 ;\n        \
         lv2:maximum {} ;\n        lv2:portProperty {properties}",
        number(default),
        number(max)
    );
    if index == ports::LATENCY {
        port.push_str(" ;\n        units:unit units:frame");
    }
    port.push_str("\n    ]");
    port
}

/// The port that keeps the place of a parameter the plugin no longer has.
fn retired_port(index: u32, symbol: &str) -> String {
    format!(
        "[\n        a lv2:InputPort , lv2:ControlPort ;\n        lv2:index {index} ;\n        \
         lv2:symbol {} ;\n        lv2:name \"Unused\" ;\n        lv2:default 0.0 ;\n        \
         lv2:minimum 0.0 ;\n        lv2:maximum 1.0 ;\n        lv2:portProperty \
         lv2:connectionOptional , pprops:notOnGUI , pprops:notAutomatic\n    ]",
        string(symbol)
    )
}

/// A parameter's control port, in its plain units.
fn param_port(uri: &str, param: &ResolvedParam, index: u32, symbol: &str, output: bool) -> String {
    let direction = if output { "OutputPort" } else { "InputPort" };
    let mut lines = vec![
        format!("a lv2:{direction} , lv2:ControlPort"),
        format!("lv2:index {index}"),
        format!("lv2:symbol {}", string(symbol)),
        format!("lv2:name {}", string(&param.name)),
    ];
    if let Some(short) = short_name(param) {
        lines.push(format!("lv2:shortName {}", string(&short)));
    }
    lines.push(format!("lv2:default {}", number(param.default)));
    lines.push(format!("lv2:minimum {}", number(param.min)));
    lines.push(format!("lv2:maximum {}", number(param.max)));
    let mut properties = Vec::new();
    match param.kind {
        ParamKindDecl::Bool => properties.push("lv2:toggled"),
        ParamKindDecl::Int => properties.push("lv2:integer"),
        ParamKindDecl::Choice => properties.extend(["lv2:integer", "lv2:enumeration"]),
        ParamKindDecl::Float => {}
    }
    if param.kind == ParamKindDecl::Float && !param.snap.is_empty() {
        properties.push("lv2:enumeration");
    }
    if param.taper == TaperDecl::Log && param.min > 0.0 {
        properties.push("pprops:logarithmic");
    }
    if param.hidden || param.hide_in_generic_ui {
        properties.push("pprops:notOnGUI");
    }
    if !param.automatable && !output {
        properties.push("pprops:notAutomatic");
    }
    if !properties.is_empty() {
        lines.push(format!("lv2:portProperty {}", properties.join(" , ")));
    }
    if param.kind == ParamKindDecl::Float && param.step > 0.0 && param.snap.is_empty() {
        let steps = ((param.max - param.min) / param.step).round() + 1.0;
        if steps.is_finite() && steps > 1.0 && steps <= MAX_RANGE_STEPS {
            lines.push(format!("pprops:rangeSteps {}", steps as u64));
        }
    }
    let points = scale_points(param);
    if !points.is_empty() {
        lines.push(format!("lv2:scalePoint {}", points.join(" , ")));
    }
    if let Some(unit) = unit(param) {
        lines.push(format!("units:unit {unit}"));
    }
    if !param.group.is_empty() {
        lines.push(format!("pg:group <{uri}#group-{}>", param.group));
    }
    format!("[\n        {}\n    ]", lines.join(" ;\n        "))
}

/// plugin.toml's short name, else the name, cut to what lv2core allows; `None` when the
/// name already fits and there is no shorter one.
fn short_name(param: &ResolvedParam) -> Option<String> {
    let source = if param.short_name.is_empty() {
        &param.name
    } else {
        &param.short_name
    };
    if param.short_name.is_empty() && param.name.chars().count() <= SHORT_NAME_CHARS {
        return None;
    }
    Some(source.chars().take(SHORT_NAME_CHARS).collect())
}

/// The values a host can show by name: each choice, each labelled value, each snap value.
fn scale_points(param: &ResolvedParam) -> Vec<String> {
    let point = |label: &str, value: f64| {
        format!(
            "[ rdfs:label {} ; rdf:value {} ]",
            string(label),
            number(value)
        )
    };
    if param.kind == ParamKindDecl::Choice {
        return param
            .choices
            .iter()
            .enumerate()
            .map(|(index, name)| point(name, index as f64))
            .collect();
    }
    if !param.labels.is_empty() {
        return param
            .labels
            .iter()
            .map(|(value, text)| point(text, *value))
            .collect();
    }
    let precision = usize::from(param.precision);
    param
        .snap
        .iter()
        .map(|value| {
            let text = format!("{value:.precision$}");
            let text = if param.unit.is_empty() {
                text
            } else {
                format!("{text} {}", param.unit)
            };
            point(&text, *value)
        })
        .collect()
}

/// The parameter's unit: one of the units extension's own, else one written out with how
/// to show a value (`units:render`).
fn unit(param: &ResolvedParam) -> Option<String> {
    let text = param.unit.trim();
    let known = match text {
        "" => return None,
        "dB" | "db" => "units:db",
        "Hz" | "hz" => "units:hz",
        "kHz" | "khz" => "units:khz",
        "ms" => "units:ms",
        "s" | "sec" => "units:s",
        "%" if param.max > 1.0 => "units:pc",
        "st" | "semi" | "semitones" => "units:semitone12TET",
        "ct" | "cent" | "cents" => "units:cent",
        "bpm" | "BPM" => "units:bpm",
        "oct" | "octaves" => "units:oct",
        "°" | "deg" => "units:degree",
        _ => "",
    };
    if !known.is_empty() {
        return Some(known.to_string());
    }
    let precision = param.precision;
    let render = format!("%.{precision}f {}", text.replace('%', "%%"));
    Some(format!(
        "[ a units:Unit ; rdfs:label {label} ; units:symbol {label} ; units:render {} ]",
        string(&render),
        label = string(text)
    ))
}

/// A group's symbol: its key as an identifier.
fn group_symbol(key: &str) -> String {
    key.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// One audio port (a bus) of the plugin.
struct AudioPort {
    /// The symbol's stem: `in`, `out`, or the bus's key.
    stem: String,
    /// What hosts show before the channel's name.
    name: String,
    channels: u32,
    input: bool,
    side_chain: bool,
    optional: bool,
}

/// The plugin's audio ports, main first then its `[[bus]]`es, inputs then outputs: the
/// order the plugin's own port list has with its default bus set.
struct AudioPorts(Vec<AudioPort>);

impl AudioPorts {
    fn of(plugin: &PluginSource<'_>) -> Result<Self> {
        let nova = plugin.manifest;
        let (main_in, main_out) = plugin
            .product
            .main_channels
            .first()
            .copied()
            .unwrap_or((0, 0));
        let main_out = if nova.plugin.kind == PluginKind::NoteEffect {
            0
        } else {
            main_out
        };
        let default_set = nova.audio.bus_configs.first();
        let mut ports = Vec::new();
        for input in [true, false] {
            let main = if input { main_in } else { main_out };
            if main > 0 {
                ports.push(AudioPort {
                    stem: if input { "in" } else { "out" }.to_string(),
                    name: if input { "In" } else { "Out" }.to_string(),
                    channels: main,
                    input,
                    side_chain: false,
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
                ports.push(AudioPort {
                    stem: bus.key.clone(),
                    name: bus.name.clone(),
                    channels: bus.layout_spec()?.channels,
                    input,
                    side_chain: input,
                    optional: !bus.default_active,
                });
            }
        }
        Ok(Self(ports))
    }

    fn channels(&self, input: bool) -> Vec<u32> {
        self.0
            .iter()
            .filter(|port| port.input == input)
            .map(|port| port.channels)
            .collect()
    }

    /// Each channel's port, numbered as `layout` says.
    fn ports(&self, layout: &Layout, symbols: &mut Symbols) -> Vec<String> {
        let mut out = Vec::new();
        for input in [true, false] {
            let firsts = if input {
                &layout.inputs
            } else {
                &layout.outputs
            };
            let buses = self.0.iter().filter(|port| port.input == input);
            for (bus, (first, _)) in buses.zip(firsts) {
                for channel in 0..bus.channels {
                    let (suffix, label) = channel_suffix(channel, bus.channels);
                    let symbol = symbols.take(&format!("{}{suffix}", bus.stem));
                    let mut properties = Vec::new();
                    if bus.side_chain {
                        properties.push("lv2:isSideChain");
                    }
                    if bus.optional {
                        properties.push("lv2:connectionOptional");
                    }
                    let mut port = format!(
                        "[\n        a lv2:{} , lv2:AudioPort ;\n        lv2:index {} ;\n        \
                         lv2:symbol {} ;\n        lv2:name {}",
                        if input { "InputPort" } else { "OutputPort" },
                        first + channel,
                        string(&symbol),
                        string(&format!("{}{label}", bus.name))
                    );
                    if !properties.is_empty() {
                        let _ = write!(
                            port,
                            " ;\n        lv2:portProperty {}",
                            properties.join(" , ")
                        );
                    }
                    port.push_str("\n    ]");
                    out.push(port);
                }
            }
        }
        out
    }
}

/// The symbol suffix and the name suffix of channel `channel` of `count`.
fn channel_suffix(channel: u32, count: u32) -> (String, String) {
    match (count, channel) {
        (1, _) => (String::new(), String::new()),
        (2, 0) => ("_l".into(), " L".into()),
        (2, _) => ("_r".into(), " R".into()),
        _ => (format!("_{}", channel + 1), format!(" {}", channel + 1)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_keep_their_order_in_two_numbers() {
        assert_eq!(lv2_version("0.1.0"), (1, 0));
        assert_eq!(lv2_version("1.2.3"), (1002, 3));
        assert_eq!(lv2_version("2.0.0-beta.1"), (2000, 0));
    }

    #[test]
    fn effects_take_their_class_from_their_first_feature_with_one() {
        let features = |list: &[&str]| list.iter().map(|f| f.to_string()).collect::<Vec<_>>();
        assert_eq!(
            class(
                PluginKind::Effect,
                &features(&["audio-effect", "stereo", "delay"])
            ),
            Some("DelayPlugin")
        );
        assert_eq!(
            class(PluginKind::Effect, &features(&["audio-effect"])),
            None
        );
        assert_eq!(class(PluginKind::Instrument, &[]), Some("InstrumentPlugin"));
    }

    #[test]
    fn channels_are_named_left_and_right_or_numbered() {
        assert_eq!(channel_suffix(0, 1).0, "");
        assert_eq!(channel_suffix(1, 2).0, "_r");
        assert_eq!(channel_suffix(4, 6).1, " 5");
    }
}
