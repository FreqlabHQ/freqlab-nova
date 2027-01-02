//! LV2 presets (`pset:Preset`): each factory preset with its control port values by
//! symbol and the plugin's state chunk (`state:state`), applying to the plugin and every
//! layout variant of it. Hosts that apply only port values still get the preset; the
//! others restore the state, which carries everything.
//!
//! The build puts them in the plugin's bundle ([`bundle_presets`]); `nova export lv2`
//! writes a preset bundle of their own (`<plugin>-presets.lv2`), installable beside it.

use std::path::{Path, PathBuf};

use nova_lv2_gen::{BundlePresets, PRESETS_FILE};
use nova_lv2_sys::turtle::{PRESET_PREFIXES, Preset, StateValue, iri_text, state_property, string};

use crate::{PluginExport, Result, write_file};

/// The prefixes a manifest listing presets declares.
const MANIFEST_PREFIXES: &str = "@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n\
     @prefix pset: <http://lv2plug.in/ns/ext/presets#> .\n\
     @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n";

/// The presets of `plugins` as a bundle carries them: the manifest's entries and the file
/// describing them. Empty when none has a preset.
pub fn bundle_presets(plugins: &[PluginExport]) -> BundlePresets {
    let mut presets = BundlePresets::default();
    let mut descriptions = Vec::new();
    for plugin in plugins {
        let lv2 = &plugin.lv2;
        let state_key = format!("{}#state", lv2.uri);
        let mut banks: Vec<(String, &str)> = Vec::new();
        for preset in &plugin.presets {
            let uri = format!("{}#preset-{}", lv2.uri, iri_text(&preset.key));
            let bank = (!preset.category.is_empty()).then(|| {
                let bank = format!(
                    "{}#bank-{}",
                    lv2.uri,
                    nova_lv2_sys::names::slug(&preset.category)
                );
                if !banks.iter().any(|(known, _)| *known == bank) {
                    banks.push((bank.clone(), &preset.category));
                }
                bank
            });
            let ports: Vec<(String, f64)> = preset
                .values
                .iter()
                .filter_map(|(key, value)| Some((lv2.symbol(key)?.to_string(), *value)))
                .collect();
            let state = [(state_key.clone(), StateValue::Chunk(&preset.state))];
            let described = Preset {
                uri: &uri,
                plugins: &lv2.plugins,
                label: &preset.name,
                bank: bank.as_deref(),
                comment: &preset.comment,
                ports: &ports,
                state: &state,
            };
            presets.entries.push(described.manifest_entry(PRESETS_FILE));
            descriptions.push(described.description());
        }
        if !plugin.presets.is_empty() {
            descriptions.push(state_property(&state_key, "Plugin state"));
        }
        for (bank, label) in banks {
            descriptions.push(format!(
                "<{bank}>\n    a pset:Bank ;\n    rdfs:label {} .",
                string(label)
            ));
        }
    }
    if !descriptions.is_empty() {
        presets.file = format!("{PRESET_PREFIXES}\n{}\n", descriptions.join("\n\n"));
    }
    presets
}

/// [`bundle_presets`] for the plugin crate at `crate_dir` (its `src-plugin` folder).
///
/// # Errors
///
/// As [`PluginExport::load`].
pub fn crate_bundle_presets(crate_dir: &Path) -> Result<BundlePresets> {
    Ok(bundle_presets(&PluginExport::load(crate_dir)?))
}

/// Writes `<out>/<plugin>-presets.lv2/` with `manifest.ttl` and `presets.ttl`: a preset
/// bundle LV2 hosts find in their LV2 folders. Nothing when the plugin has no presets.
pub(crate) fn export(plugin: &PluginExport, out: &Path) -> Result<Vec<PathBuf>> {
    let presets = bundle_presets(std::slice::from_ref(plugin));
    if presets.entries.is_empty() {
        return Ok(Vec::new());
    }
    let bundle = out.join(format!(
        "{}-presets.lv2",
        nova_lv2_sys::names::slug(&plugin.name)
    ));
    let manifest = format!("{MANIFEST_PREFIXES}\n{}\n", presets.entries.join("\n\n"));
    Ok(vec![
        write_file(&bundle.join("manifest.ttl"), manifest.as_bytes())?,
        write_file(&bundle.join(PRESETS_FILE), presets.file.as_bytes())?,
    ])
}
