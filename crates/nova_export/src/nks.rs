//! An NKS-ready bundle: what a developer with Native Instruments' NKS SDK needs to make
//! `.nksf` files, in an open format. Nova has no NI SDK content and writes no `.nksf`.
//!
//! ```text
//! nks/<plugin>/nks.json          the plugin, its pages and every preset (below)
//! nks/<plugin>/states/<key>.bin  each preset's plugin state
//! ```
//!
//! `nks.json` (`"format": "nova-nks-bundle"`, `"version": 1`):
//!
//! - `plugin`: `id` (CLAP), `name`, `vendor`, `kind` (`effect`, `instrument`,
//!   `note-effect`), `vst3_class_id`, `au` (`type`, `subtype`, `manufacturer` as
//!   four-character codes), `bundle_name`.
//! - `pages`: the `[[remote_page]]`s in order, each `key`, `id`, `name`, `section` and
//!   eight `controls` (`null` for an empty slot): `param` (key), `id` (host ID), `label`,
//!   `name`, `unit`, `kind`, `min`, `max`, `default`, `choices`, `range` (the plain values
//!   a macro sweeps) and `range_normalized` (the same as 0..1 host values).
//! - `presets`: each `key`, `name`, `category`, `tags`, `author`, `comment`, `state` (the
//!   state file, relative to `nks.json`) and `values` (every saved parameter's plain
//!   value by key).
//!
//! The state is the plugin's own state chunk: what the VST3 component's `getState`
//! writes, so it is the plugin chunk an NKS file carries for the VST3 build.

use std::path::{Path, PathBuf};

use nova_manifest::nova_schema::{ParamKindDecl, PluginKind};
use serde_json::{Value, json};

use crate::{ExportError, PluginExport, Result, write_file};

/// The bundle format's name, in `nks.json`.
pub const FORMAT: &str = "nova-nks-bundle";
/// The `nks.json` format version this writes.
pub const VERSION: u32 = 1;

pub(crate) fn export(plugin: &PluginExport, out: &Path) -> Result<Vec<PathBuf>> {
    let dir = out.join(crate::file_name(&plugin.name));
    let mut written = Vec::new();
    for preset in &plugin.presets {
        written.push(write_file(
            &dir.join(state_path(&preset.key)),
            &preset.state,
        )?);
    }
    let text = serde_json::to_string_pretty(&document(plugin))
        .map_err(|error| ExportError::Manifest(format!("nks.json: {error}")))?;
    written.push(write_file(
        &dir.join("nks.json"),
        format!("{text}\n").as_bytes(),
    )?);
    Ok(written)
}

/// The preset's state file, relative to `nks.json`.
fn state_path(key: &str) -> String {
    format!("states/{}.bin", crate::file_name(key))
}

fn code(value: u32) -> String {
    String::from_utf8_lossy(&value.to_be_bytes()).into_owned()
}

/// `nks.json`.
pub fn document(plugin: &PluginExport) -> Value {
    let pages: Vec<Value> = plugin
        .pages
        .iter()
        .map(|page| {
            let controls: Vec<Value> = page
                .controls
                .iter()
                .map(|control| {
                    let Some(control) = control else {
                        return Value::Null;
                    };
                    let Some(param) = plugin.param(&control.param) else {
                        return Value::Null;
                    };
                    json!({
                        "param": control.param,
                        "id": control.id,
                        "label": control.label,
                        "name": param.name,
                        "unit": param.unit,
                        "kind": match param.kind {
                            ParamKindDecl::Float => "float",
                            ParamKindDecl::Int => "int",
                            ParamKindDecl::Bool => "bool",
                            ParamKindDecl::Choice => "choice",
                        },
                        "min": param.min,
                        "max": param.max,
                        "default": param.default,
                        "choices": param.choices,
                        "range": [control.range.0, control.range.1],
                        "range_normalized": [
                            param.host_normalized(control.range.0),
                            param.host_normalized(control.range.1),
                        ],
                    })
                })
                .collect();
            json!({
                "key": page.key,
                "id": page.id,
                "name": page.name,
                "section": page.section,
                "controls": controls,
            })
        })
        .collect();
    let presets: Vec<Value> = plugin
        .presets
        .iter()
        .map(|preset| {
            let values: serde_json::Map<String, Value> = preset
                .values
                .iter()
                .map(|(key, value)| (key.clone(), json!(value)))
                .collect();
            json!({
                "key": preset.key,
                "name": preset.name,
                "category": preset.category,
                "tags": preset.tags,
                "author": preset.author,
                "comment": preset.comment,
                "state": state_path(&preset.key),
                "values": values,
            })
        })
        .collect();
    json!({
        "format": FORMAT,
        "version": VERSION,
        "plugin": {
            "id": plugin.id,
            "name": plugin.name,
            "vendor": plugin.vendor,
            "kind": match plugin.kind {
                PluginKind::Effect => "effect",
                PluginKind::Instrument => "instrument",
                PluginKind::NoteEffect => "note-effect",
            },
            "vst3_class_id": plugin.vst3_class_id,
            "au": {
                "type": code(plugin.au.kind),
                "subtype": code(plugin.au.subtype),
                "manufacturer": code(plugin.au.manufacturer),
            },
            "bundle_name": plugin.bundle_name,
        },
        "pages": pages,
        "presets": presets,
    })
}
