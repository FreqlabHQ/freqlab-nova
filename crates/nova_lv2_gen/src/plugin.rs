//! One plugin's description: identity, class, features and every port, once for each of
//! its layout variants, then the parameter groups they share.

use std::fmt::Write as _;

use nova_lv2_sys::ports::{self, EVENT_PORT_BYTES, Layout, ParamPort};
use nova_manifest::PluginManifest;
use nova_manifest::lv2::Lv2Variant;
use nova_manifest::nova_schema::PluginKind;

use crate::audio::AudioPorts;
use crate::params::{param_port, retired_port, slots};
use crate::symbols::Symbols;
use crate::turtle::{Document, all_prefixes, number, string};
use crate::{PluginSource, Result};

/// The highest latency the latency port claims to report, in frames.
const MAX_LATENCY: f64 = 1_048_576.0;

/// The description file of `plugin`: a plugin node for each variant, the groups of their
/// buses, and the parameter groups.
pub(crate) fn describe(
    manifest: &PluginManifest,
    plugin: &PluginSource<'_>,
    version: &str,
) -> Result<String> {
    let uri = &plugin.product.lv2_uri;
    let nova = plugin.manifest;
    let mut document = Document::new(&all_prefixes());
    let mut group_symbols = Symbols::empty();
    for group in &nova.groups {
        group_symbols.take(&group_symbol(&group.key));
    }
    let main = Lv2Variant {
        input: None,
        output: None,
        main: true,
    };
    let variants = if plugin.product.lv2_variants.is_empty() {
        std::slice::from_ref(&main)
    } else {
        &plugin.product.lv2_variants[..]
    };
    for variant in variants {
        let mut groups = group_symbols.clone();
        let audio = AudioPorts::of(plugin, variant, &mut groups)?;
        document.line(&plugin_node(manifest, plugin, variant, &audio, version));
        for group in audio.groups() {
            document.line(&group);
        }
    }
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
    if plugin.product.named_keys {
        // Declared so the extension's terms are known to validators.
        document.line("midnam:interface\n    a lv2:ExtensionData .");
        document.line("midnam:update\n    a lv2:Feature .");
    }
    Ok(document.finish())
}

/// The plugin node of one variant: identity, features, and every port.
fn plugin_node(
    manifest: &PluginManifest,
    plugin: &PluginSource<'_>,
    variant: &Lv2Variant,
    audio: &AudioPorts,
    version: &str,
) -> String {
    let nova = plugin.manifest;
    let mut symbols = Symbols::new();
    let slots = slots(plugin, &mut symbols);
    let layout = Layout::new(
        slots.iter().map(|slot| slot.port),
        &audio.channels(true),
        &audio.channels(false),
    );
    let mut port_list = vec![
        event_port(true, plugin.product.midi_input),
        event_port(false, plugin.product.midi_output),
        fixed_port(ports::LATENCY),
        fixed_port(ports::ENABLED),
        fixed_port(ports::FREE_WHEELING),
    ];
    for (slot, (_, index)) in slots.iter().zip(&layout.params) {
        let (Some(index), Some(symbol)) = (index, &slot.symbol) else {
            continue;
        };
        port_list.push(match slot.param {
            Some(param) => param_port(
                plugin,
                param,
                *index,
                symbol,
                slot.port == ParamPort::Output,
            ),
            None => retired_port(*index, symbol),
        });
    }
    port_list.extend(audio.ports(&layout, &mut symbols));

    let mut node = format!(
        "<{}>\n    a lv2:Plugin",
        variant.uri(&plugin.product.lv2_uri)
    );
    if let Some(class) = class(nova.plugin.kind, &plugin.product.clap_features) {
        let _ = write!(node, " , lv2:{class}");
    }
    // A DOAP project too, which `doap:name` and `doap:maintainer` describe.
    node.push_str(" , doap:Project ;\n");
    let label = variant.label();
    let name = if label.is_empty() {
        plugin.product.plugin_name.clone()
    } else {
        format!("{} ({label})", plugin.product.plugin_name)
    };
    let _ = writeln!(node, "    doap:name {} ;", string(&name));
    let mut maintainer = format!("foaf:name {}", string(&manifest.company_name));
    if !manifest.homepage_url.is_empty() {
        let _ = write!(maintainer, " ; foaf:homepage <{}>", manifest.homepage_url);
    }
    let _ = writeln!(node, "    doap:maintainer [ {maintainer} ] ;");
    let description = plugin
        .product
        .description
        .as_deref()
        .unwrap_or(&manifest.description);
    let _ = writeln!(node, "    rdfs:comment {} ;", string(description));
    let (minor, micro) = lv2_version(version);
    let _ = writeln!(
        node,
        "    lv2:minorVersion {minor} ;\n    lv2:microVersion {micro} ;"
    );
    let midnam = plugin.product.named_keys;
    let _ = write!(
        node,
        "    lv2:requiredFeature urid:map ;\n    lv2:optionalFeature lv2:hardRTCapable , \
         lv2:isLive , opts:options , bufsz:boundedBlockLength , state:threadSafeRestore{} ;\n    \
         opts:supportedOption param:sampleRate , bufsz:maxBlockLength , \
         bufsz:nominalBlockLength ;\n    lv2:extensionData state:interface{} ;\n",
        if midnam { " , midnam:update" } else { "" },
        if midnam { " , midnam:interface" } else { "" },
    );
    for line in audio.main_groups() {
        let _ = writeln!(node, "    {line} ;");
    }
    node.push_str("    lv2:port ");
    node.push_str(&port_list.join(" , "));
    node.push_str(" .");
    node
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
}
