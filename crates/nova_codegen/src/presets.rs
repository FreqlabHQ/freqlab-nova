//! Factory presets: `presets/*.json` validated against the parameters and plugin.toml's
//! `[presets]`, and their Rust and TypeScript tables. The same files feed the DAW
//! exporters (`nova_export`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use nova_manifest::nova_schema::{NovaManifest, ParamKindDecl, ResolvedParam};
use serde::Deserialize;

use crate::rust::rust_str;
use crate::typescript::ts_str;
use crate::{Error, Result};

/// A factory preset file, validated against the parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct PresetFile {
    /// The file stem: the preset's stable load key.
    pub key: String,
    /// The name hosts and the editor show.
    pub name: String,
    /// The preset's category, empty for none.
    pub category: String,
    /// The preset's comment (MediaBay `MediaComment`, CLAP description).
    pub description: String,
    /// Character tags, each a MediaBay character or a plugin.toml `[presets] tags` entry.
    pub tags: Vec<String>,
    /// The file's `author`, else `[presets] author`, else the vendor.
    pub author: String,
    /// Plain values for the parameters the preset sets; the rest take their defaults.
    pub params: Vec<(String, f64)>,
    /// Plugin data (`extra`), as compact JSON.
    pub data: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PresetJson {
    name: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    params: BTreeMap<String, f64>,
    #[serde(default)]
    data: serde_json::Map<String, serde_json::Value>,
}

/// Reads and validates every `*.json` in `dir`, sorted by file name. A missing directory
/// means no presets.
///
/// # Errors
///
/// [`Error::Read`] when the directory or a file can't be read, and [`Error::Preset`]
/// for the first file that isn't a preset or names a parameter, choice or value the
/// plugin doesn't have.
pub fn read_presets(
    dir: &Path,
    manifest: &NovaManifest,
    params: &[ResolvedParam],
) -> Result<Vec<PresetFile>> {
    let unreadable = |error: std::io::Error| Error::read(dir, error);
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(unreadable(error)),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry.map_err(unreadable)?.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            paths.push(path);
        }
    }
    paths.sort();
    paths
        .iter()
        .map(|path| read_preset(path, manifest, params))
        .collect()
}

fn read_preset(
    path: &Path,
    manifest: &NovaManifest,
    params: &[ResolvedParam],
) -> Result<PresetFile> {
    let invalid = |reason: std::fmt::Arguments<'_>| Error::preset(path, reason);
    let key = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default()
        .to_string();
    if key.is_empty()
        || !key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(invalid(format_args!(
            "preset file names are letters, digits, '-', '_' and '.' (the name is its stable key)"
        )));
    }
    let text = std::fs::read_to_string(path).map_err(|error| Error::read(path, error))?;
    let json: PresetJson =
        serde_json::from_str(&text).map_err(|error| Error::preset(path, error))?;
    if json.name.trim().is_empty() || json.name.contains('\0') {
        return Err(invalid(format_args!("name must be non-empty text")));
    }
    // They become C strings for CLAP preset discovery.
    for (field, text) in [
        ("category", &json.category),
        ("description", &json.description),
    ]
    .into_iter()
    .chain(json.author.iter().map(|author| ("author", author)))
    {
        if text.contains('\0') {
            return Err(invalid(format_args!(
                "{field} must not contain a NUL character"
            )));
        }
    }
    let mut tags: Vec<String> = Vec::new();
    for tag in json.tags {
        if !manifest.is_known_preset_tag(&tag) {
            return Err(invalid(format_args!(
                "tag {tag:?} is neither a MediaBay character (Warm, Bright, Analog, ...) \
                 nor in plugin.toml [presets] tags"
            )));
        }
        if tags.contains(&tag) {
            return Err(invalid(format_args!("tag {tag:?} is listed twice")));
        }
        tags.push(tag);
    }
    let mut values = Vec::new();
    for (param_key, value) in &json.params {
        let Some(param) = params.iter().find(|param| &param.key == param_key) else {
            return Err(invalid(format_args!("unknown parameter {param_key:?}")));
        };
        if !value.is_finite() || *value < param.min || *value > param.max {
            return Err(invalid(format_args!(
                "{param_key} = {value} is outside {}..={}",
                param.min, param.max
            )));
        }
        if param.kind != ParamKindDecl::Float && value.fract() != 0.0 {
            return Err(invalid(format_args!(
                "{param_key} = {value} must be a whole number: the parameter is not a float"
            )));
        }
        values.push((param_key.clone(), *value));
    }
    Ok(PresetFile {
        key,
        name: json.name,
        category: json.category,
        description: json.description,
        tags,
        author: json
            .author
            .unwrap_or_else(|| manifest.preset_author().to_string()),
        params: values,
        data: serde_json::Value::Object(json.data).to_string(),
    })
}

/// Writes the `PRESETS` and `PRESET_DESCRIPTORS` statics of the Rust bindings.
pub(crate) fn write_rust_presets(
    out: &mut String,
    manifest: &NovaManifest,
    presets: &[PresetFile],
) {
    out.push_str("pub static PRESETS: &[crate::__nova_plugin::Preset] = &[\n");
    for preset in presets {
        let params = preset
            .params
            .iter()
            .map(|(key, value)| format!("({}, {value:?}_f64)", rust_str(key)))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(
            out,
            "    crate::__nova_plugin::Preset {{ key: {}, name: {}, category: {}, description: {}, params: &[{params}], data: {} }},",
            rust_str(&preset.key),
            rust_str(&preset.name),
            rust_str(&preset.category),
            rust_str(&preset.description),
            rust_str(&preset.data),
        );
    }
    out.push_str("];\n\n/// C strings for CLAP preset discovery.\npub static PRESET_DESCRIPTORS: &[crate::__nova_plugin::__private::PresetDescriptor] = &[\n");
    for preset in presets {
        let tags = preset
            .tags
            .iter()
            .map(|tag| format!("c{}", rust_str(tag)))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(
            out,
            "    crate::__nova_plugin::__private::PresetDescriptor {{ plugin_id: c{}, load_key: c{}, name: c{}, category: c{}, description: c{}, creator: c{}, tags: &[{tags}] }},",
            rust_str(&manifest.plugin.id),
            rust_str(&preset.key),
            rust_str(&preset.name),
            rust_str(&preset.category),
            rust_str(&preset.description),
            rust_str(&preset.author),
        );
    }
    out.push_str("];\n");
}

/// The `presets` list for the TypeScript bindings (browser mode loads them too).
pub(crate) fn generate_typescript_presets(presets: &[PresetFile]) -> String {
    let mut out = String::from("\nexport const presets = [\n");
    for preset in presets {
        let params = preset
            .params
            .iter()
            .map(|(key, value)| format!("{}: {value}", ts_str(key)))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(
            out,
            "  {{ key: {}, name: {}, category: {}, description: {}, params: {{ {params} }}, data: {} }},",
            ts_str(&preset.key),
            ts_str(&preset.name),
            ts_str(&preset.category),
            ts_str(&preset.description),
            preset.data,
        );
    }
    out.push_str("] as const satisfies readonly PresetDecl[];\n");
    out
}
