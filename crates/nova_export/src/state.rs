//! A factory preset's state chunk, built as the plugin builds one.
//!
//! Loading a preset in the plugin (`Shared::apply_preset`) sets every parameter to the
//! preset's value or its default (the bypass stays off), replaces the plugin data and
//! records the preset's key as the editor's current preset. Saving then writes
//! `nova_params::state::save`'s chunk; this writes the same chunk without running the
//! plugin, so exporters need no build. `nova_export`'s tests load these chunks into the
//! built plugins and compare what they save.

use std::collections::BTreeMap;

use nova_codegen::PresetFile;
use nova_manifest::nova_schema::{NovaManifest, ResolvedParam};
use nova_params::state::{CHUNK_FORMAT, StateChunk};

use crate::{ExportError, ExportPreset, Result};

/// The editor-state key Nova keeps its own settings under (`nova_plugin`'s
/// `NOVA_EDITOR_KEY`), and the setting naming the loaded preset.
const NOVA_EDITOR_KEY: &str = "nova";
const PRESET_SETTING: &str = "preset";

pub(crate) fn preset(
    manifest: &NovaManifest,
    params: &[ResolvedParam],
    file: &PresetFile,
) -> Result<ExportPreset> {
    let values: Vec<(String, f64)> = params
        .iter()
        // Read-only outputs aren't saved (nova_params::state::save).
        .filter(|param| !param.readonly)
        .map(|param| {
            let value = if param.bypass {
                param.default
            } else {
                file.params
                    .iter()
                    .find(|(key, _)| *key == param.key)
                    .map_or(param.default, |(_, value)| *value)
            };
            (param.key.clone(), value)
        })
        .collect();
    let choices: BTreeMap<String, String> = params
        .iter()
        .filter(|param| !param.choice_keys.is_empty())
        .filter_map(|param| {
            let value = values.iter().find(|(key, _)| *key == param.key)?.1;
            let position = (value - param.min).round().max(0.0) as usize;
            Some((param.key.clone(), param.choice_keys.get(position)?.clone()))
        })
        .collect();
    let extra: serde_json::Value = serde_json::from_str(&file.data)
        .map_err(|error| ExportError::Manifest(format!("preset {:?}: data: {error}", file.key)))?;
    let chunk = StateChunk {
        nova: CHUNK_FORMAT,
        plugin: manifest.plugin.id.clone(),
        version: manifest.state.version,
        params: values.iter().cloned().collect(),
        editor: serde_json::json!({ NOVA_EDITOR_KEY: { PRESET_SETTING: file.key } }),
        extra,
        choices,
    };
    let state = serde_json::to_vec(&chunk)
        .map_err(|error| ExportError::Manifest(format!("preset {:?}: state: {error}", file.key)))?;
    Ok(ExportPreset {
        key: file.key.clone(),
        name: file.name.clone(),
        category: file.category.clone(),
        tags: file.tags.clone(),
        author: file.author.clone(),
        comment: file.description.clone(),
        values,
        state,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"
schema = 1
[plugin]
id = "com.test.state"
name = "State"
vendor = "Test"
kind = "effect"
[ids]
au_manufacturer = "Test"
au_subtype = "TsSt"
vst3_component = "1f6c4e1e-0000-4000-8000-000000000009"
[state]
version = 3
[[param]]
key = "gain"
range = [-24.0, 24.0]
default = 0.0
[[param]]
key = "mode"
kind = "choice"
choices = ["Soft", "Hard"]
choice_keys = ["soft", "hard"]
[[param]]
key = "meter"
range = [0.0, 1.0]
readonly = true
"#;

    #[test]
    fn the_chunk_holds_every_saved_parameter_and_parses_as_nova_state() {
        let manifest = NovaManifest::parse(MANIFEST).unwrap();
        let params = manifest.resolved_params().unwrap();
        let file = PresetFile {
            key: "hot".into(),
            name: "Hot".into(),
            category: String::new(),
            description: String::new(),
            tags: vec![],
            author: "Test".into(),
            params: vec![("mode".into(), 1.0)],
            data: r#"{"curve":[1,2]}"#.into(),
        };
        let preset = preset(&manifest, &params, &file).unwrap();
        let chunk = nova_params::state::parse(
            &preset.state,
            "com.test.state",
            3,
            &nova_params::state::no_migrations,
        )
        .unwrap();
        assert_eq!(chunk.params["gain"], 0.0, "the default");
        assert_eq!(chunk.params["mode"], 1.0);
        assert_eq!(chunk.params["bypass"], 0.0);
        assert!(!chunk.params.contains_key("meter"), "outputs aren't saved");
        assert_eq!(chunk.choices["mode"], "hard");
        assert_eq!(chunk.extra, serde_json::json!({ "curve": [1, 2] }));
        assert_eq!(chunk.editor["nova"]["preset"], "hot");
        assert_eq!(preset.value("mode"), Some(1.0));
    }
}
