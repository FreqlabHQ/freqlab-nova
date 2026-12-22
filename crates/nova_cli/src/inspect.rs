//! `nova inspect`: the plugin as Nova reads plugin.toml (resolved parameter IDs, ranges
//! and defaults, signals, buses, layouts, presets): what the host will see, without
//! building.

use std::path::Path;

use nova_manifest::nova_schema::PluginKind;
use nova_manifest::{CrateManifest, NovaManifest};
use serde_json::{Value, json};

use crate::errors::{CliError, CliResult, ErrorCode};

/// The project at `plugin_dir` as JSON: its plugin (or, for a bundle, each of its plugins)
/// with resolved parameters, signals, buses, layouts and presets, and a `summary` line.
///
/// # Errors
///
/// [`ErrorCode::ProjectNotFound`] when `src-plugin/plugin.toml` is missing, and
/// [`ErrorCode::ManifestInvalid`] when it doesn't parse or its parameters or audio
/// configuration don't resolve.
pub fn inspect(plugin_dir: &Path) -> CliResult<Value> {
    let crate_dir = plugin_dir.join("src-plugin");
    let path = crate_dir.join("plugin.toml");
    if !path.is_file() {
        return Err(CliError::new(
            ErrorCode::ProjectNotFound,
            format!("{}: no such file", path.display()),
        ));
    }
    let manifest = CrateManifest::read(&path)
        .map_err(|error| CliError::new(ErrorCode::ManifestInvalid, error.to_string()))?;
    match &manifest {
        CrateManifest::Single(single) => inspect_plugin(single, &crate_dir.join("presets")),
        // A bundle (plugin.toml `[bundle]`): each plugin as it would be alone, with its
        // module name.
        CrateManifest::Bundle { bundle, members } => {
            let mut plugins = Vec::with_capacity(members.len());
            let mut summaries = Vec::with_capacity(members.len());
            for member in members {
                let mut plugin = inspect_plugin(&member.manifest, &member.dir.join("presets"))?;
                summaries.push(format!(
                    "{}: {}",
                    member.name,
                    plugin["summary"].as_str().unwrap_or_default()
                ));
                plugin["module"] = json!(member.name);
                plugins.push(plugin);
            }
            Ok(json!({
                "bundle": {
                    "name": bundle.name,
                    "id": bundle.id,
                    "plugins": bundle.plugins,
                },
                "plugins": plugins,
                "summary": format!(
                    "bundle {} ({} plugins): {}",
                    bundle.name,
                    members.len(),
                    summaries.join("; ")
                ),
            }))
        }
    }
}

/// One plugin's manifest, with its presets in `presets_dir`.
fn inspect_plugin(manifest: &NovaManifest, presets_dir: &Path) -> CliResult<Value> {
    let params = manifest
        .resolved_params()
        .map_err(|error| CliError::new(ErrorCode::ManifestInvalid, error.to_string()))?;
    let has_main_input = manifest.plugin.kind == PluginKind::Effect;
    let configs = manifest
        .audio
        .io_config_specs(has_main_input)
        .map_err(|error| CliError::new(ErrorCode::ManifestInvalid, error.to_string()))?;
    let kind = match manifest.plugin.kind {
        PluginKind::Effect => "effect",
        PluginKind::Instrument => "instrument",
        PluginKind::NoteEffect => "note-effect",
    };
    let params: Vec<Value> = params
        .iter()
        .enumerate()
        .map(|(index, param)| {
            json!({
                "index": index,
                "key": param.key,
                "id": format!("0x{:08x}", param.id),
                "name": param.name,
                "kind": format!("{:?}", param.kind).to_lowercase(),
                "range": [param.min, param.max],
                "default": param.default,
                "unit": param.unit,
                "choices": param.choices,
                "group": if param.group.is_empty() { Value::Null } else { json!(manifest.group_path(&param.group)) },
                "automatable": param.automatable,
                "readonly": param.readonly,
                "polyphonic": param.polyphonic,
                "bypass": param.bypass,
                "smoothing_ms": param.smoothing_ms,
            })
        })
        .collect();
    let signals: Vec<Value> = manifest
        .signals
        .iter()
        .map(|signal| {
            json!({
                "key": signal.key,
                "kind": signal.kind.as_str(),
                "source": signal.source(),
                "size": signal.size(),
            })
        })
        .collect();
    let buses: Vec<Value> = manifest
        .buses
        .iter()
        .map(|bus| {
            json!({
                "key": bus.key,
                "name": bus.name,
                "direction": format!("{:?}", bus.direction).to_lowercase(),
                "channels": bus.channel_count(),
                "layout": bus.layout_spec().map(|spec| spec.name).ok(),
            })
        })
        .collect();
    let layouts: Vec<Value> = configs
        .iter()
        .map(|(input, output)| json!({ "input": input.map(|spec| spec.name), "output": output.name }))
        .collect();
    let presets: Vec<String> = std::fs::read_dir(presets_dir)
        .map(|entries| {
            let mut names: Vec<String> = entries
                .flatten()
                .filter_map(|entry| {
                    let path = entry.path();
                    if path.extension()? != "json" {
                        return None;
                    }
                    Some(path.file_stem()?.to_string_lossy().into_owned())
                })
                .collect();
            names.sort();
            names
        })
        .unwrap_or_default();
    let summary = format!(
        "{} ({kind}, {}): {} parameters, {} signals, {} buses, layouts {}",
        manifest.plugin.name,
        match manifest.ui.option.as_str() {
            "none" => "no editor".to_string(),
            option => format!("{option} editor"),
        },
        params.len(),
        signals.len(),
        buses.len(),
        configs
            .iter()
            .map(|(input, output)| match input {
                Some(input) if input.name != output.name =>
                    format!("{}→{}", input.name, output.name),
                _ => output.name.to_string(),
            })
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(json!({
        "plugin": {
            "id": manifest.plugin.id,
            "name": manifest.plugin.name,
            "vendor": manifest.plugin.vendor,
            "kind": kind,
            "formats": manifest.plugin.formats.iter().map(|format| format!("{format:?}").to_lowercase()).collect::<Vec<_>>(),
            "state_version": manifest.state.version,
        },
        "ui": { "option": manifest.ui.option.as_str(), "size": manifest.ui.size, "resizable": manifest.ui.resizable },
        "midi": {
            "input": manifest.midi_input(),
            "output": manifest.midi_output(),
            "voices": manifest.midi.voices,
            "mpe": manifest.midi.mpe,
            "channels": manifest.midi.channels.unwrap_or(1),
        },
        "layouts": layouts,
        "params": params,
        "signals": signals,
        "buses": buses,
        "presets": presets,
        "note_names": manifest.note_names.iter().map(|note| json!({ "key": note.key, "name": note.name })).collect::<Vec<_>>(),
        "summary": summary,
    }))
}
