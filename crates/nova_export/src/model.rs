//! The one model every exporter reads: identity, parameters, pages and presets with their
//! state, from a plugin crate's plugin.toml and `presets/`.

use std::path::{Path, PathBuf};

use nova_codegen::PluginPaths;
use nova_manifest::nova_schema::{NovaManifest, PluginKind, ResolvedPage, ResolvedParam};
use nova_manifest::{CrateManifest, NOVA_MANIFEST_FILE, PluginProduct};

use crate::{ExportError, Result};

/// The AU component codes (`AudioComponentDescription`), as the unit registers them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuCodes {
    /// `componentType` (`aufx`, `aumu`, `aumf`), big-endian four-character code.
    pub kind: u32,
    /// `componentSubType`, big-endian four-character code.
    pub subtype: u32,
    /// `componentManufacturer`, big-endian four-character code.
    pub manufacturer: u32,
}

/// One factory preset, with the state the plugin saves for it.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportPreset {
    /// The preset file's stem: its stable key.
    pub key: String,
    /// The name hosts show.
    pub name: String,
    /// The preset's category, empty for none.
    pub category: String,
    /// Character tags (MediaBay characters or plugin.toml `[presets] tags` entries).
    pub tags: Vec<String>,
    /// The preset's author: its own, else plugin.toml's `[presets] author`, else the vendor.
    pub author: String,
    /// The preset's description.
    pub comment: String,
    /// Every saved parameter's plain value (the preset's, else the default), by key.
    pub values: Vec<(String, f64)>,
    /// The plugin's state chunk for the preset: what `IComponent::getState`, AU
    /// `ClassInfo`'s `data` and CLAP `state.save` hold after loading it.
    pub state: Vec<u8>,
}

impl ExportPreset {
    /// The preset's plain value of `param`; `None` when `param` isn't a saved parameter
    /// (unknown, or a read-only output).
    pub fn value(&self, param: &str) -> Option<f64> {
        self.values
            .iter()
            .find(|(key, _)| key == param)
            .map(|(_, value)| *value)
    }
}

/// One plugin as the exporters see it.
#[derive(Debug, Clone)]
pub struct PluginExport {
    /// The CLAP ID (`[plugin] id`).
    pub id: String,
    /// The plugin's display name (`[plugin] name`).
    pub name: String,
    /// The vendor name (`[plugin] vendor`).
    pub vendor: String,
    /// Effect, instrument or note effect.
    pub kind: PluginKind,
    /// The VST3 component's class ID: 32 uppercase hex digits in UUID order, as
    /// `.vstpreset` headers and hosts print it.
    pub vst3_class_id: String,
    /// VST3 subcategories (`Fx`, `Instrument|Synth`): MediaBay's `PlugInCategory`.
    pub vst3_category: String,
    /// The bundles' file name without extension (`Nova Gain` for `Nova Gain.vst3`).
    pub bundle_name: String,
    /// The AU component codes.
    pub au: AuCodes,
    /// The default main-bus (input, output) channel counts.
    pub main_channels: (u32, u32),
    /// Every parameter in declaration order, then the host bypass.
    pub params: Vec<ResolvedParam>,
    /// The `[[remote_page]]`s, in order.
    pub pages: Vec<ResolvedPage>,
    /// The factory presets from `presets/*.json`.
    pub presets: Vec<ExportPreset>,
    /// `templates/` beside the plugin's plugin.toml (Live-saved Rack templates).
    pub templates: PathBuf,
    /// What LV2 presets name the plugin by: its URIs and its ports' symbols.
    pub lv2: nova_lv2_gen::PresetTarget,
}

impl PluginExport {
    /// Every plugin of the crate whose `src-plugin` directory is `crate_dir`.
    ///
    /// # Errors
    ///
    /// [`ExportError::Manifest`] when plugin.toml can't be read or is invalid, its plugins
    /// and products don't match, a preset file is invalid or its `data` isn't JSON, or an
    /// AU code or VST3 component ID is malformed.
    pub fn load(crate_dir: &Path) -> Result<Vec<Self>> {
        let manifest_path = crate_dir.join(NOVA_MANIFEST_FILE);
        let invalid = |error: &dyn std::fmt::Display| ExportError::Manifest(error.to_string());
        let crate_manifest = CrateManifest::read(&manifest_path).map_err(|e| invalid(&e))?;
        let products = crate_manifest
            .to_plugin_manifest()
            .map_err(|e| invalid(&e))?;
        let paths = PluginPaths::for_crate(crate_dir).map_err(|e| invalid(&e))?;
        let plugins = crate_manifest.plugins();
        let lv2 = nova_lv2_gen::crate_preset_targets(crate_dir).map_err(|e| invalid(&e))?;
        if plugins.len() != products.plugins.len()
            || plugins.len() != paths.len()
            || plugins.len() != lv2.len()
        {
            return Err(ExportError::Manifest(format!(
                "{}: the plugins and their products don't match",
                manifest_path.display()
            )));
        }
        plugins
            .into_iter()
            .zip(&products.plugins)
            .zip(paths)
            .zip(lv2)
            .map(|((((_, manifest), product), (_, paths)), lv2)| {
                Self::from_manifest(
                    manifest,
                    product,
                    &products.auv2_manufacturer_code,
                    &products.bundle_name,
                    &paths,
                    lv2,
                )
            })
            .collect()
    }

    fn from_manifest(
        manifest: &NovaManifest,
        product: &PluginProduct,
        au_manufacturer: &str,
        bundle_name: &str,
        paths: &PluginPaths,
        lv2: nova_lv2_gen::PresetTarget,
    ) -> Result<Self> {
        let invalid = |error: &dyn std::fmt::Display| ExportError::Manifest(error.to_string());
        let params = manifest.resolved_params().map_err(|e| invalid(&e))?;
        let pages = manifest.resolved_pages(&params).map_err(|e| invalid(&e))?;
        let files = nova_codegen::read_presets(&paths.presets, manifest, &params)
            .map_err(|e| invalid(&e))?;
        let presets = files
            .iter()
            .map(|file| crate::state::preset(manifest, &params, file))
            .collect::<Result<Vec<_>>>()?;
        let fourcc = |code: &str| nova_manifest::fourcc(code).map_err(|e| invalid(&e));
        let vst3_class_id =
            nova_manifest::vst3_class_id(&product.vst3_component_id).map_err(|e| invalid(&e))?;
        Ok(Self {
            id: manifest.plugin.id.clone(),
            name: manifest.plugin.name.clone(),
            vendor: manifest.plugin.vendor.clone(),
            kind: manifest.plugin.kind,
            vst3_class_id,
            vst3_category: product.vst3_subcategories.clone(),
            bundle_name: bundle_name.to_string(),
            au: AuCodes {
                kind: fourcc(&product.auv2_type)?,
                subtype: fourcc(&product.auv2_subtype)?,
                manufacturer: fourcc(au_manufacturer)?,
            },
            main_channels: product.main_channels.first().copied().unwrap_or((2, 2)),
            params,
            pages,
            presets,
            templates: paths
                .manifest
                .parent()
                .unwrap_or(Path::new("."))
                .join("templates"),
            lv2,
        })
    }

    /// The parameter with key `key`.
    pub fn param(&self, key: &str) -> Option<&ResolvedParam> {
        self.params.iter().find(|param| param.key == key)
    }

    /// The presets' file stems as file names: the preset's name, made safe, unique
    /// among the presets (a clash takes the stable key after it).
    pub fn preset_file_names(&self) -> Vec<String> {
        let names: Vec<String> = self
            .presets
            .iter()
            .map(|preset| crate::file_name(&preset.name))
            .collect();
        names
            .iter()
            .zip(&self.presets)
            .map(|(name, preset)| {
                let clashes = names
                    .iter()
                    .filter(|other| other.eq_ignore_ascii_case(name))
                    .count();
                if clashes > 1 {
                    format!("{name} ({})", preset.key)
                } else {
                    name.clone()
                }
            })
            .collect()
    }
}
