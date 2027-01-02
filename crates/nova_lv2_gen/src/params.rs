//! The parameters' control ports, in their plain units: ranges, scale points, units,
//! groups and MIDI bindings.

use nova_lv2_sys::ports::ParamPort;
use nova_manifest::nova_schema::{MidiControllerDecl, ParamKindDecl, ResolvedParam, TaperDecl};

use crate::PluginSource;
use crate::symbols::Symbols;
use crate::turtle::{number, string};

/// The longest `lv2:shortName` lv2core allows.
const SHORT_NAME_CHARS: usize = 16;
/// Most steps a float parameter's `pprops:rangeSteps` says; more is as good as continuous.
const MAX_RANGE_STEPS: f64 = 10_000.0;

/// A parameter in the release order: its key, what it is now (`None` once removed), its
/// kind of port, and the port's symbol (`None` for the bypass, which has no port).
pub(crate) struct Slot<'a> {
    pub(crate) key: &'a str,
    pub(crate) param: Option<&'a ResolvedParam>,
    pub(crate) port: ParamPort,
    pub(crate) symbol: Option<String>,
}

/// Every parameter of `plugin` in release order, each port given its symbol from
/// `symbols` before any audio port takes one.
pub(crate) fn slots<'a>(plugin: &PluginSource<'a>, symbols: &mut Symbols) -> Vec<Slot<'a>> {
    plugin
        .order
        .iter()
        .map(|key| {
            let param = plugin.params.iter().find(|param| &param.key == key);
            let port = match param {
                None => ParamPort::Retired,
                Some(param) if param.bypass => ParamPort::Bypass,
                Some(param) if param.readonly => ParamPort::Output,
                Some(_) => ParamPort::Input,
            };
            let symbol = (port != ParamPort::Bypass).then(|| symbols.take(key));
            Slot {
                key,
                param,
                port,
                symbol,
            }
        })
        .collect()
}

/// The port that keeps the place of a parameter the plugin no longer has.
pub(crate) fn retired_port(index: u32, symbol: &str) -> String {
    format!(
        "[\n        a lv2:InputPort , lv2:ControlPort ;\n        lv2:index {index} ;\n        \
         lv2:symbol {} ;\n        lv2:name \"Unused\" ;\n        lv2:default 0.0 ;\n        \
         lv2:minimum 0.0 ;\n        lv2:maximum 1.0 ;\n        lv2:portProperty \
         lv2:connectionOptional , pprops:notOnGUI , pprops:notAutomatic\n    ]",
        string(symbol)
    )
}

/// A parameter's control port, in its plain units.
pub(crate) fn param_port(
    plugin: &PluginSource<'_>,
    param: &ResolvedParam,
    index: u32,
    symbol: &str,
    output: bool,
) -> String {
    let uri = &plugin.product.lv2_uri;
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
    if !output && let Some(binding) = midi_binding(plugin, &param.key) {
        lines.push(format!("midi:binding {binding}"));
    }
    format!("[\n        {}\n    ]", lines.join(" ;\n        "))
}

/// The first `[[midi_map]]` controller of `key` as a MIDI event description, which hosts
/// that bind controllers to ports read; `None` for none, or for a MIDI 2.0 controller,
/// which LV2 can't name.
fn midi_binding(plugin: &PluginSource<'_>, key: &str) -> Option<String> {
    let map = plugin
        .manifest
        .midi_maps
        .iter()
        .find(|map| map.param == key)?;
    let mut event = match MidiControllerDecl::parse(&map.controller)? {
        MidiControllerDecl::Cc(number) => {
            format!("a midi:Controller ; midi:controllerNumber {number}")
        }
        MidiControllerDecl::PitchBend => "a midi:PitchBender".to_string(),
        MidiControllerDecl::ChannelPressure => "a midi:ChannelPressure".to_string(),
        MidiControllerDecl::Registered { .. } | MidiControllerDecl::Assignable { .. } => {
            return None;
        }
    };
    if let Some(channel) = map.channel {
        event.push_str(&format!(" ; midi:channel {channel}"));
    }
    Some(format!("[ {event} ]"))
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
