//! The Rust bindings: the `nova_generated` module a plugin crate includes with
//! `nova_plugin::include_generated!()`.

use std::collections::HashMap;
use std::fmt::Write as _;

use nova_manifest::nova_schema::{
    BusDirection, MidiControllerDecl, NovaManifest, ParamKindDecl, PluginKind, ResolvedParam,
    SignalKindDecl, TaperDecl, UiKeyboard, UiOption,
};

use crate::presets::write_rust_presets;
use crate::{Error, PresetFile, Result};

/// `filter_mode` → `FilterMode`, for generated type names.
fn pascal_case(key: &str) -> String {
    let mut out = String::new();
    for word in key.split(|c: char| !c.is_ascii_alphanumeric()) {
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            out.extend(chars);
        }
    }
    // `Self` is the one keyword spelled in PascalCase.
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) || out == "Self" {
        out.insert(0, 'P');
    }
    out
}

/// Enum variants for choice texts ("Low Pass" → `LowPass`, "1/8 dotted" → `N18Dotted`),
/// unique (a repeat gets its index).
fn choice_variants(choices: &[String]) -> Vec<String> {
    let mut variants: Vec<String> = Vec::with_capacity(choices.len());
    for (index, choice) in choices.iter().enumerate() {
        let mut variant: String = choice
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(|word| {
                let mut chars = word.chars();
                chars
                    .next()
                    .map(|first| first.to_ascii_uppercase().to_string() + chars.as_str())
                    .unwrap_or_default()
            })
            .collect();
        if variant.is_empty() || variant.starts_with(|c: char| c.is_ascii_digit()) {
            variant.insert(0, 'N');
        }
        // Repeats (and `Self`) get the index, then more digits until unique: "A2", "A",
        // "A" mustn't give a second `A2`.
        if variants.contains(&variant) || variant == "Self" {
            let base = format!("{variant}{index}");
            variant = base.clone();
            let mut extra = 0;
            while variants.contains(&variant) {
                extra += 1;
                variant = format!("{base}Alt{extra}");
            }
        }
        variants.push(variant);
    }
    variants
}

fn const_name(key: &str) -> String {
    key.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect()
}

/// A finite number as a Rust literal: `{:?}` always writes a fraction or an exponent.
/// Infinities and NaN have no literal, and nova_manifest refuses them.
fn rust_f64(value: f64) -> String {
    debug_assert!(value.is_finite(), "{value} has no literal");
    format!("{value:?}")
}

pub(crate) fn rust_str(value: &str) -> String {
    format!("{value:?}")
}

/// A channel layout as a `crate::__nova_plugin::ChannelLayout` expression.
fn layout_expr(spec: &nova_manifest::layouts::LayoutSpec) -> String {
    channel_layout_expr(spec, "crate::__nova_plugin::")
}

/// A channel layout as a `ChannelLayout` expression, its types named after `path`
/// (`crate::__nova_plugin::`, or empty where they are in scope).
pub fn channel_layout_expr(spec: &nova_manifest::layouts::LayoutSpec, path: &str) -> String {
    use nova_manifest::layouts::LayoutKindSpec;
    let kind = match spec.kind {
        LayoutKindSpec::Mono => "Mono".to_string(),
        LayoutKindSpec::Stereo => "Stereo".to_string(),
        LayoutKindSpec::Surround(positions) => format!(
            "Surround(&[{}])",
            positions
                .iter()
                .map(u8::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        LayoutKindSpec::Ambisonic(order) => format!("Ambisonic({order})"),
        LayoutKindSpec::Discrete => "Discrete".to_string(),
    };
    format!(
        "{path}ChannelLayout {{ name: {}, channels: {}, kind: {path}LayoutKind::{kind} }}",
        rust_str(spec.name),
        spec.channels
    )
}

/// Generated names must be unique, or the bindings don't compile: parameter and
/// `count` array constants share `param` and `param_index`, choice enums share `choice`,
/// and bus constants share `bus`.
fn check_generated_names(manifest: &NovaManifest, params: &[ResolvedParam]) -> Result<()> {
    let mut seen: HashMap<String, String> = HashMap::new();
    let arrays = manifest
        .param_arrays
        .iter()
        .map(|array| (format!("param array {:?} (count)", array.key), &array.key));
    let singles = params
        .iter()
        .map(|param| (format!("param {:?}", param.key), &param.key));
    for (what, key) in singles.chain(arrays) {
        let name = const_name(key);
        if let Some(other) = seen.insert(name.clone(), what.clone()) {
            return Err(Error::Bindings(format!(
                "{other} and {what} both become the constant {name}; rename one"
            )));
        }
    }
    let mut enums: HashMap<String, &str> = HashMap::new();
    for param in params
        .iter()
        .filter(|param| param.kind == ParamKindDecl::Choice)
    {
        let name = pascal_case(&param.key);
        if let Some(other) = enums.insert(name.clone(), &param.key) {
            return Err(Error::Bindings(format!(
                "choice params {other:?} and {:?} both become the enum choice::{name}; rename one",
                param.key
            )));
        }
    }
    let mut buses: HashMap<String, &str> = HashMap::new();
    for bus in &manifest.buses {
        let name = const_name(&bus.key);
        if let Some(other) = buses.insert(name.clone(), &bus.key) {
            return Err(Error::Bindings(format!(
                "buses {other:?} and {:?} both become the constant bus::{name}; rename one",
                bus.key
            )));
        }
    }
    Ok(())
}

/// One plugin's bindings as the module `module`: `nova_generated` for a crate with one
/// plugin, the plugin's own name inside `nova_generated` for a bundle's. `order` is every
/// parameter ID in the order hosts list them (`params.lock`), retired ones included.
///
/// # Errors
///
/// [`Error::Bindings`] when two names in plugin.toml become one Rust identifier, or a
/// table refers to something the bindings can't express.
pub fn generate_rust(
    manifest: &NovaManifest,
    params: &[ResolvedParam],
    presets: &[PresetFile],
    module: &str,
    order: &[u32],
) -> Result<String> {
    check_generated_names(manifest, params)?;
    let mut out = format!(
        "// Generated by nova_codegen from plugin.toml. Do not edit.\n\
         #[allow(dead_code, missing_docs, clippy::all, reason = \"generated: a plugin uses the items it needs\")]\n\
         pub mod {module} {{\n\
         use crate::__nova_plugin::params::{{ParamKind, ParamSpec, Smoothing, Taper}};\n\
         #[allow(unused_imports, reason = \"a plugin without buses or signals doesn't use them all\")]\n         use crate::__nova_plugin::{{BusDecl, BusDirection, PluginInfo, PluginKind, SignalDecl, SignalKind, UiInfo, UiKeyboard, UiOption}};\n\n",
    );
    write_params(&mut out, params);
    write_param_order(&mut out, order);
    write_param_ids(&mut out, manifest, params);
    write_choices(&mut out, params);
    write_signals_and_groups(&mut out, manifest);
    write_audio(&mut out, manifest)?;
    write_remote_pages(&mut out, manifest, params)?;
    write_note_names_and_keyswitches(&mut out, manifest);
    write_midi_map(&mut out, manifest, params)?;
    write_bus_indices(&mut out, manifest);
    write_plugin_info(&mut out, manifest)?;
    write_rust_presets(&mut out, manifest, presets);
    out.push_str("}\n");
    Ok(out)
}

/// `PARAM_ORDER`.
fn write_param_order(out: &mut String, order: &[u32]) {
    out.push_str(
        "/// Every parameter ID in the order hosts list them (`params.lock`), retired ones included.\npub static PARAM_ORDER: &[u32] = &[",
    );
    let ids: Vec<String> = order.iter().map(|id| format!("0x{id:08x}")).collect();
    out.push_str(&ids.join(", "));
    out.push_str("];\n\n");
}

/// `PARAMS`, and the compile-time check that every ID fits VST3.
fn write_params(out: &mut String, params: &[ResolvedParam]) {
    out.push_str("/// Parameters in declaration order; `bypass` is last.\n");
    out.push_str("pub static PARAMS: &[ParamSpec] = &[\n");
    for param in params {
        let kind = match param.kind {
            ParamKindDecl::Float => "Float",
            ParamKindDecl::Int => "Int",
            ParamKindDecl::Bool => "Bool",
            ParamKindDecl::Choice => "Choice",
        };
        let taper = match param.taper {
            TaperDecl::Linear => "Linear",
            TaperDecl::Log => "Log",
            TaperDecl::Power => "Power",
            TaperDecl::Symmetric => "Symmetric",
            TaperDecl::Curve => "Curve",
        };
        let choices = param
            .choices
            .iter()
            .map(|c| rust_str(c))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(
            out,
            "    ParamSpec {{ key: {key}, id: 0x{id:08x}, name: {name}, kind: ParamKind::{kind}, min: {min}, max: {max}, default: {default}, unit: {unit}, taper: Taper::{taper}, skew: {skew}, step: {step}, snap: &[{snap}], curve: &[{curve}], custom_text: {custom_text}, precision: {precision}, choices: &[{choices}], group: {group}, automatable: {automatable}, hidden: {hidden}, bypass: {bypass}, polyphonic: {polyphonic}, smoothing_ms: {smoothing}_f32, smoothing: Smoothing::{style:?}, inverted: {inverted}, readonly: {readonly}, reversed: {reversed}, meta: {meta}, hide_in_generic_ui: {hide_in_generic_ui}, choice_keys: &[{choice_keys}], labels: &[{labels}], short_name: {short_name}, role: {role}, vst3_old_ids: &[{vst3_old_ids}], meter: {meter} }},",
            key = rust_str(&param.key),
            id = param.id,
            name = rust_str(&param.name),
            min = rust_f64(param.min),
            max = rust_f64(param.max),
            default = rust_f64(param.default),
            unit = rust_str(&param.unit),
            skew = rust_f64(param.skew),
            step = rust_f64(param.step),
            snap = param
                .snap
                .iter()
                .map(|value| rust_f64(*value))
                .collect::<Vec<_>>()
                .join(", "),
            curve = param
                .curve
                .iter()
                .map(|(p, v)| format!("({}, {})", rust_f64(*p), rust_f64(*v)))
                .collect::<Vec<_>>()
                .join(", "),
            style = param.smoothing,
            inverted = param.inverted,
            custom_text = param.custom_text,
            precision = param.precision,
            group = rust_str(&param.group),
            automatable = param.automatable,
            hidden = param.hidden,
            bypass = param.bypass,
            polyphonic = param.polyphonic,
            readonly = param.readonly,
            reversed = param.reversed,
            meta = param.meta,
            hide_in_generic_ui = param.hide_in_generic_ui,
            choice_keys = param
                .choice_keys
                .iter()
                .map(|id| rust_str(id))
                .collect::<Vec<_>>()
                .join(", "),
            short_name = rust_str(&param.short_name),
            role = match param.role {
                Some(role) => format!("Some(crate::__nova_plugin::params::ParamRole::{role:?})"),
                None => "None".to_owned(),
            },
            meter = match param.meter {
                Some(kind) => format!("Some(crate::__nova_plugin::params::MeterKind::{kind:?})"),
                None => "None".to_owned(),
            },
            vst3_old_ids = param
                .vst3_old_ids
                .iter()
                .map(|id| format!("0x{id:08x}"))
                .collect::<Vec<_>>()
                .join(", "),
            labels = param
                .labels
                .iter()
                .map(|(value, text)| format!("({}, {})", rust_f64(*value), rust_str(text)))
                .collect::<Vec<_>>()
                .join(", "),
            smoothing = rust_f64(param.smoothing_ms as f64),
        );
    }
    out.push_str("];\n\n");
    // VST3 reserves parameter IDs above 0x7fffffff (clap-wrapper hides those parameters),
    // so a plugin can't build with one, even from an old params.lock.
    out.push_str(
        "const _: () = {\n    let mut index = 0;\n    while index < PARAMS.len() {\n        assert!(PARAMS[index].id <= crate::__nova_plugin::params::PARAM_ID_MASK, \"a parameter ID above 0x7fffffff: VST3 hosts would not see it\");\n        index += 1;\n    }\n};\n\n",
    );
}

/// `param` (host IDs) and `param_index` (positions in `PARAMS`), with an array for each
/// `count` declaration.
fn write_param_ids(out: &mut String, manifest: &NovaManifest, params: &[ResolvedParam]) {
    out.push_str("/// Permanent host IDs, by key.\npub mod param {\n");
    for param in params {
        let _ = writeln!(
            out,
            "    pub const {}: u32 = 0x{:08x};",
            const_name(&param.key),
            param.id
        );
    }
    let index_of = |key: &str| params.iter().position(|param| param.key == key);
    for array in &manifest.param_arrays {
        let ids = array
            .keys
            .iter()
            .filter_map(|key| params.iter().find(|param| &param.key == key))
            .map(|param| format!("0x{:08x}", param.id))
            .collect::<Vec<_>>();
        let _ = writeln!(
            out,
            "    /// `count = {n}` in plugin.toml: `{key}_1` .. `{key}_{n}`.\n    pub const {name}: [u32; {n}] = [{ids}];",
            n = ids.len(),
            key = array.key,
            name = const_name(&array.key),
            ids = ids.join(", ")
        );
    }
    out.push_str("}\n\n/// Positions in [`PARAMS`], for fast access on the audio thread.\npub mod param_index {\n");
    for (index, param) in params.iter().enumerate() {
        let _ = writeln!(
            out,
            "    pub const {}: usize = {index};",
            const_name(&param.key)
        );
    }
    for array in &manifest.param_arrays {
        let indices = array
            .keys
            .iter()
            .filter_map(|key| index_of(key))
            .map(|index| index.to_string())
            .collect::<Vec<_>>();
        let _ = writeln!(
            out,
            "    pub const {name}: [usize; {n}] = [{indices}];",
            n = indices.len(),
            name = const_name(&array.key),
            indices = indices.join(", ")
        );
    }
    out.push_str("}\n\n");
}

/// `choice`: an enum per choice parameter.
fn write_choices(out: &mut String, params: &[ResolvedParam]) {
    // Choice parameters as enums: `block.choice::<choice::Wave>(param_index::WAVE)`.
    let choices: Vec<&ResolvedParam> = params
        .iter()
        .filter(|param| param.kind == ParamKindDecl::Choice)
        .collect();
    if !choices.is_empty() {
        out.push_str("/// Choice parameters as enums, for `Block::choice`.\npub mod choice {\n");
        for param in choices {
            let name = pascal_case(&param.key);
            let variants = choice_variants(&param.choices);
            let _ = writeln!(
                out,
                "    #[doc = {doc}]\n    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]\n    pub enum {name} {{",
                doc = rust_str(&format!("`{}`: {}.", param.key, param.choices.join(", ")))
            );
            for variant in &variants {
                let _ = writeln!(out, "        {variant},");
            }
            out.push_str("    }\n");
            let _ = writeln!(
                out,
                "    impl crate::__nova_plugin::ChoiceParam for {name} {{\n        fn from_index(index: usize) -> Self {{\n            match index {{"
            );
            for (index, variant) in variants.iter().enumerate() {
                let arm = if index + 1 == variants.len() {
                    "_".to_string()
                } else {
                    index.to_string()
                };
                let _ = writeln!(out, "                {arm} => Self::{variant},");
            }
            out.push_str("            }\n        }\n    }\n");
        }
        out.push_str("}\n\n");
    }
}

/// `SIGNALS` and `GROUPS`.
fn write_signals_and_groups(out: &mut String, manifest: &NovaManifest) {
    out.push_str("pub static SIGNALS: &[SignalDecl] = &[\n");
    for signal in &manifest.signals {
        let kind = match signal.kind {
            SignalKindDecl::Peak => "Peak",
            SignalKindDecl::Rms => "Rms",
            SignalKindDecl::Waveform => "Waveform",
            SignalKindDecl::Fft => "Fft",
            SignalKindDecl::Notes => "Notes",
        };
        let _ = writeln!(
            out,
            "    SignalDecl {{ key: {}, kind: SignalKind::{kind}, source: {}, size: {} }},",
            rust_str(&signal.key),
            rust_str(signal.source()),
            signal.size()
        );
    }
    out.push_str("];\n\n");

    out.push_str("/// Parameter groups and their host paths (nested groups joined with `/`).\npub static GROUPS: &[(&str, &str)] = &[\n");
    for group in &manifest.groups {
        let _ = writeln!(
            out,
            "    ({}, {}),",
            rust_str(&group.key),
            rust_str(&manifest.group_path(&group.key))
        );
    }
    out.push_str("];\n\n");
}

/// `IO_CONFIGS`, `BUSES` and `BUS_CONFIGS`.
fn write_audio(out: &mut String, manifest: &NovaManifest) -> Result<()> {
    out.push_str("/// Main bus configurations the host may choose (input, output); the first is the default.\npub static IO_CONFIGS: &[crate::__nova_plugin::IoConfig] = &[\n");
    let has_main_input = manifest.plugin.kind == PluginKind::Effect;
    for (input, output) in manifest.audio.io_config_specs(has_main_input)? {
        let input = input.map_or_else(
            || "None".to_string(),
            |spec| format!("Some(&{})", layout_expr(spec)),
        );
        let _ = writeln!(
            out,
            "    crate::__nova_plugin::IoConfig {{ input: {input}, output: &{} }},",
            layout_expr(output)
        );
    }
    out.push_str("];\n\n");

    out.push_str("pub static BUSES: &[BusDecl] = &[\n");
    for bus in &manifest.buses {
        let direction = match bus.direction {
            BusDirection::Input => "Input",
            BusDirection::Output => "Output",
        };
        let spec = bus.layout_spec()?;
        let _ = writeln!(
            out,
            "    BusDecl {{ key: {}, name: {}, direction: BusDirection::{direction}, channels: {}, layout: &{}, default_active: {} }},",
            rust_str(&bus.key),
            rust_str(&bus.name),
            spec.channels,
            layout_expr(spec),
            bus.default_active
        );
    }
    out.push_str(
        "];

/// `[audio] bus_configs`: the extra-bus sets a CLAP host may pick; empty means every bus.
pub static BUS_CONFIGS: &[crate::__nova_plugin::BusConfig] = &[
",
    );
    if !manifest.audio.bus_configs.is_empty() {
        for (name, inputs, outputs) in manifest.bus_config_specs()? {
            let _ = writeln!(
                out,
                "    crate::__nova_plugin::BusConfig {{ name: {}, inputs: {inputs}, outputs: {outputs} }},",
                rust_str(&name)
            );
        }
    }
    out.push_str("];\n\n");
    Ok(())
}

/// `REMOTE_PAGES`.
fn write_remote_pages(
    out: &mut String,
    manifest: &NovaManifest,
    params: &[ResolvedParam],
) -> Result<()> {
    out.push_str("/// Remote-controls pages (CLAP), for hardware controllers.\npub static REMOTE_PAGES: &[crate::__nova_plugin::__private::RemoteControlsPage] = &[\n");
    for page in manifest.resolved_pages(params)? {
        let ids = page
            .controls
            .iter()
            .map(|control| match control {
                Some(control) => format!("0x{:08x}", control.id),
                None => {
                    "crate::__nova_plugin::__private::RemoteControlsPage::EMPTY_SLOT".to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(
            out,
            "    crate::__nova_plugin::__private::RemoteControlsPage {{ section: {}, id: 0x{:08x}, name: {}, params: [{ids}] }},",
            rust_str(&page.section),
            page.id,
            rust_str(&page.name),
        );
    }
    out.push_str("];\n\n");
    Ok(())
}

/// `NOTE_NAMES` and `KEYSWITCHES`.
fn write_note_names_and_keyswitches(out: &mut String, manifest: &NovaManifest) {
    out.push_str("/// Key names (CLAP note-name).\npub static NOTE_NAMES: &[crate::__nova_plugin::__private::NoteName] = &[\n");
    for note in &manifest.note_names {
        let _ = writeln!(
            out,
            "    crate::__nova_plugin::__private::NoteName {{ name: {}, port: -1, key: {}, channel: {} }},",
            rust_str(&note.name),
            note.key,
            note.channel.map_or(-1, i16::from)
        );
    }
    out.push_str("];\n\n/// Articulation key switches (`[[keyswitch]]`).\npub static KEYSWITCHES: &[crate::__nova_plugin::__private::Keyswitch] = &[\n");
    for switch in &manifest.keyswitches {
        let short: String = switch
            .short_name
            .clone()
            .unwrap_or_else(|| switch.name.chars().take(8).collect());
        let _ = writeln!(
            out,
            "    crate::__nova_plugin::__private::Keyswitch {{ name: {}, short_name: {}, key_min: {}, key_max: {} }},",
            rust_str(&switch.name),
            rust_str(&short),
            switch.key,
            switch.key_max.unwrap_or(switch.key)
        );
    }
    out.push_str("];\n\n");
}

/// `MIDI_MAP`, by parameter index.
fn write_midi_map(
    out: &mut String,
    manifest: &NovaManifest,
    params: &[ResolvedParam],
) -> Result<()> {
    out.push_str("/// MIDI controllers mapped to parameters (`[[midi_map]]`).\npub static MIDI_MAP: &[crate::__nova_plugin::MidiMapEntry] = &[\n");
    for map in &manifest.midi_maps {
        let index = params
            .iter()
            .position(|param| param.key == map.param)
            .ok_or_else(|| {
                Error::Bindings(format!("midi_map: unknown parameter {:?}", map.param))
            })?;
        let controller = match MidiControllerDecl::parse(&map.controller) {
            Some(MidiControllerDecl::Cc(number)) => format!("Cc({number})"),
            Some(MidiControllerDecl::PitchBend) => "PitchBend".to_string(),
            Some(MidiControllerDecl::ChannelPressure) => "ChannelPressure".to_string(),
            Some(MidiControllerDecl::Registered { bank, index }) => {
                format!("Registered {{ bank: {bank}, index: {index} }}")
            }
            Some(MidiControllerDecl::Assignable { bank, index }) => {
                format!("Assignable {{ bank: {bank}, index: {index} }}")
            }
            None => {
                return Err(Error::Bindings(format!(
                    "midi_map {:?}: unknown controller",
                    map.param
                )));
            }
        };
        let _ = writeln!(
            out,
            "    crate::__nova_plugin::MidiMapEntry {{ param: {index}, channel: {}, controller: crate::__nova_plugin::MidiController::{controller} }},",
            map.channel
                .map_or("None".to_string(), |channel| format!("Some({channel})"))
        );
    }
    out.push_str("];\n\n");
    Ok(())
}

/// `bus`: each extra bus's index among those of its direction.
fn write_bus_indices(out: &mut String, manifest: &NovaManifest) {
    out.push_str("/// Extra buses by index among buses of the same direction, for `Block::aux_input` and\n/// `Block::aux_output_mut`.\npub mod bus {\n");
    for direction in [BusDirection::Input, BusDirection::Output] {
        for (index, bus) in manifest
            .buses
            .iter()
            .filter(|bus| bus.direction == direction)
            .enumerate()
        {
            let _ = writeln!(
                out,
                "    pub const {}: usize = {index};",
                const_name(&bus.key)
            );
        }
    }
    out.push_str("}\n\n");
}

/// `PLUGIN`, which names every table above and the presets that follow it.
fn write_plugin_info(out: &mut String, manifest: &NovaManifest) -> Result<()> {
    let ui = &manifest.ui;
    let [width, height] = ui.size;
    let [min_w, min_h] = ui.min_size();
    let [max_w, max_h] = ui.max_size();
    let origins = ui
        .connect_origins()
        .iter()
        .map(|o| rust_str(o))
        .collect::<Vec<_>>()
        .join(", ");
    let image_origins = ui
        .network
        .images
        .iter()
        .map(|o| rust_str(o))
        .collect::<Vec<_>>()
        .join(", ");
    let background = match ui.background_rgb()? {
        Some((r, g, b)) => format!("Some(({r}, {g}, {b}))"),
        None => "None".to_string(),
    };
    let ui_option = match ui.option {
        UiOption::Dom => "UiOption::Dom",
        UiOption::R3fHybrid => "UiOption::R3fHybrid",
        UiOption::R3fFull => "UiOption::R3fFull",
        UiOption::Native => "UiOption::Native",
        UiOption::None => "UiOption::None",
    };
    let ui_keyboard = match ui.keyboard {
        UiKeyboard::Host => "UiKeyboard::Host",
        UiKeyboard::Editor => "UiKeyboard::Editor",
        UiKeyboard::Js => "UiKeyboard::Js",
    };
    let kind = match manifest.plugin.kind {
        PluginKind::Effect => "Effect",
        PluginKind::Instrument => "Instrument",
        PluginKind::NoteEffect => "NoteEffect",
    };
    let _ = write!(
        out,
        "pub static PLUGIN: PluginInfo = PluginInfo {{\n    id: {id},\n    name: {name},\n    vendor: {vendor},\n    version: env!(\"CARGO_PKG_VERSION\"),\n    kind: PluginKind::{kind},\n    state_version: {state},\n    params: PARAMS,\n    param_order: PARAM_ORDER,\n    signals: SIGNALS,\n    buses: BUSES,\n    presets: PRESETS,\n    remote_pages: REMOTE_PAGES,\n    note_names: NOTE_NAMES,\n    preset_descriptors: PRESET_DESCRIPTORS,\n    midi_input: {midi_input},\n    midi_output: {midi_output},\n    voices: {voices},\n    mpe: {mpe},\n    midi_channels: {midi_channels},\n    midi_learn: {midi_learn},\n    midi_map: MIDI_MAP,\n    keyswitches: KEYSWITCHES,\n    io_configs: IO_CONFIGS,\n    bus_configs: BUS_CONFIGS,\n    main_port_names: ({main_in}, {main_out}),\n    groups: GROUPS,\n    ui: UiInfo {{ option: {option}, size: ({width}, {height}), min_size: ({min_w}, {min_h}), max_size: ({max_w}, {max_h}), resizable: {resizable}, keep_aspect_ratio: {keep_aspect}, keyboard: {keyboard}, allowed_origins: &[{origins}], image_origins: &[{image_origins}], background: {background}, keep_alive: {keep_alive} }},\n    non_portable: {non_portable},\n}};\n",
        id = rust_str(&manifest.plugin.id),
        name = rust_str(&manifest.plugin.name),
        vendor = rust_str(&manifest.plugin.vendor),
        state = manifest.state.version,
        option = ui_option,
        resizable = ui.resizable,
        keep_aspect = ui.keeps_aspect_ratio(),
        keep_alive = ui.keep_alive,
        keyboard = ui_keyboard,
        non_portable = manifest.has_non_portable_features(),
        midi_input = manifest.midi_input(),
        midi_output = manifest.midi_output(),
        voices = manifest.midi.voices,
        mpe = manifest.midi.mpe,
        midi_channels = manifest.midi.channels.unwrap_or(1),
        midi_learn = manifest.midi.learn,
        main_in = rust_str(&manifest.audio.main_input_name),
        main_out = rust_str(&manifest.audio.main_output_name),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_written_as_float_literals() {
        assert_eq!(rust_f64(1.0), "1.0");
        assert_eq!(rust_f64(-0.25), "-0.25");
        assert_eq!(rust_f64(20_000.0), "20000.0");
        assert_eq!(rust_f64(1e21), "1e21");
        assert_eq!(rust_f64(1e-7), "1e-7");
    }

    #[test]
    fn choice_enums_get_valid_unique_names() {
        assert_eq!(pascal_case("filter_mode"), "FilterMode");
        assert_eq!(pascal_case("2x"), "P2x");
        let choices: Vec<String> = ["Low Pass", "1/8 dotted", "Low Pass", "", "Self"]
            .iter()
            .map(|choice| choice.to_string())
            .collect();
        assert_eq!(
            choice_variants(&choices),
            ["LowPass", "N18Dotted", "LowPass2", "N", "Self4"]
        );
        assert_eq!(pascal_case("self"), "PSelf");
        // A numbered repeat can collide with a real choice: still unique.
        let choices: Vec<String> = ["A2", "A", "A", "self"]
            .iter()
            .map(|choice| choice.to_string())
            .collect();
        assert_eq!(choice_variants(&choices), ["A2", "A", "A2Alt1", "Self3"]);
    }
}
