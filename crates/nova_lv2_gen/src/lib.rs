//! The Turtle files of a Nova plugin built as LV2, written from its plugin.toml and
//! params.lock: what `nova build -t lv2` puts beside the binary.
//!
//! - `manifest.ttl`: each plugin's URI, binary and description file, and each preset's,
//!   as hosts read at every scan;
//! - one description per plugin (`<bundle>.ttl`, or `<bundle>-<member>.ttl` in a bundle
//!   of several): its name, class, features and ports, for each of its layout variants
//!   (a plugin of its own, `<uri>#<layout>`, since LV2 ports are fixed);
//! - one more per plugin with an editor (`<description>-ui.ttl`): its user interface,
//!   which every variant shares;
//! - `presets.ttl` when the bundle carries factory presets, written by `nova_export`.
//!
//! Port indices follow `nova_lv2_sys::ports`, which the binary follows too, so the two
//! always agree. The output is deterministic: no dates, and everything in a fixed order.

use std::path::Path;

use nova_codegen::Registry;
use nova_manifest::nova_schema::ResolvedParam;
use nova_manifest::{NovaManifest, PluginManifest, PluginProduct};

mod audio;
mod params;
mod plugin;
mod symbols;
mod turtle;
mod ui;

/// The file of a bundle that describes its presets.
pub const PRESETS_FILE: &str = "presets.ttl";

/// Something plugin.toml or params.lock can't be described from.
#[derive(Debug)]
pub struct Error(String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<nova_manifest::Error> for Error {
    fn from(error: nova_manifest::Error) -> Self {
        Self(error.to_string())
    }
}

impl From<nova_codegen::Error> for Error {
    fn from(error: nova_codegen::Error) -> Self {
        Self(error.to_string())
    }
}

/// What a fallible step here returns.
pub type Result<T> = std::result::Result<T, Error>;

/// One plugin of the bundle, as its description is written from.
#[derive(Debug)]
pub struct PluginSource<'a> {
    /// Its plugin.toml.
    pub manifest: &'a NovaManifest,
    /// Its product entry (URI, name, features, channels).
    pub product: &'a PluginProduct,
    /// Its parameters, the automatic bypass included.
    pub params: &'a [ResolvedParam],
    /// Every parameter key in release order, removed ones included (params.lock).
    pub order: &'a [String],
}

/// A file of the bundle: its name and its text.
pub type File = (String, String);

/// Presets a bundle carries: what its manifest says of each, and the text of
/// [`PRESETS_FILE`], which describes them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BundlePresets {
    /// One statement per preset, using the `lv2`, `pset` and `rdfs` prefixes.
    pub entries: Vec<String>,
    /// The presets' descriptions, a file of its own.
    pub file: String,
}

/// What a preset of a plugin names it by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetTarget {
    /// The plugin's URI: its state property is `<uri>#state`.
    pub uri: String,
    /// Every plugin URI a preset applies to: the plugin's, then its variants'.
    pub plugins: Vec<String>,
    /// Each parameter with a control input, and its port's symbol.
    pub ports: Vec<PortSymbol>,
}

/// A parameter's control input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortSymbol {
    /// The parameter's key.
    pub key: String,
    /// The parameter's ID.
    pub id: u32,
    /// The port's symbol, which presets name it by.
    pub symbol: String,
}

impl PresetTarget {
    /// What presets of `plugin` name it by.
    pub fn of(plugin: &PluginSource<'_>) -> Self {
        let uri = plugin.product.lv2_uri.clone();
        let plugins = plugin_uris(plugin);
        let ports = params::slots(plugin, &mut symbols::Symbols::new())
            .into_iter()
            .filter(|slot| slot.port == nova_lv2_sys::ports::ParamPort::Input)
            .filter_map(|slot| {
                Some(PortSymbol {
                    key: slot.key.to_string(),
                    id: slot.param?.id,
                    symbol: slot.symbol?,
                })
            })
            .collect();
        Self {
            uri,
            plugins,
            ports,
        }
    }

    /// The port symbol of parameter `key`, when it has a control input.
    pub fn symbol(&self, key: &str) -> Option<&str> {
        self.ports
            .iter()
            .find(|port| port.key == key)
            .map(|port| port.symbol.as_str())
    }
}

/// Every plugin URI `plugin` is in the bundle under: its own, or its layout variants'
/// (the main layout's being its own).
fn plugin_uris(plugin: &PluginSource<'_>) -> Vec<String> {
    let uri = &plugin.product.lv2_uri;
    let mut plugins: Vec<String> = plugin
        .product
        .lv2_variants
        .iter()
        .map(|variant| variant.uri(uri))
        .collect();
    if plugins.is_empty() {
        plugins.push(uri.clone());
    }
    plugins
}

/// The Turtle files of a bundle: `manifest.ttl` first, then each plugin's description and
/// its UI's, then [`PRESETS_FILE`] when there are `presets`. `binary` is the library's file
/// name in the bundle (`nova-gain.so`), its extension also naming the window system the UI
/// embeds in (`ui::class`); `version` is the plugin's version (`1.2.3`).
///
/// # Errors
///
/// A layout or bus plugin.toml names that isn't known.
pub fn bundle_files(
    manifest: &PluginManifest,
    plugins: &[PluginSource<'_>],
    binary: &str,
    version: &str,
    presets: Option<&BundlePresets>,
) -> Result<Vec<File>> {
    let names: Vec<String> = plugins
        .iter()
        .map(|plugin| match &plugin.product.module {
            Some(module) => format!("{}-{module}.ttl", manifest.lv2_bundle_name),
            None => format!("{}.ttl", manifest.lv2_bundle_name),
        })
        .collect();
    let presets = presets.filter(|presets| !presets.entries.is_empty());
    let mut prefixes = vec!["lv2", "rdfs"];
    if presets.is_some() {
        prefixes.push("pset");
    }
    if plugins.iter().any(ui::has_editor) {
        prefixes.push("ui");
    }
    let mut index = turtle::Document::new(&prefixes);
    for (plugin, name) in plugins.iter().zip(&names) {
        let editor = ui::has_editor(plugin);
        for uri in plugin_uris(plugin) {
            let mut entry = format!(
                "<{uri}>\n    a lv2:Plugin ;\n    lv2:binary <{}> ;\n    rdfs:seeAlso <{}>",
                turtle::iri_text(binary),
                turtle::iri_text(name)
            );
            if editor {
                entry.push_str(&format!(
                    " , <{}> ;\n    ui:ui <{}>",
                    turtle::iri_text(&ui::file_name(name)),
                    ui::uri(&plugin.product.lv2_uri)
                ));
            }
            entry.push_str(" .");
            index.line(&entry);
        }
        if editor {
            index.line(&ui::manifest_entry(&plugin.product.lv2_uri, binary, name));
        }
    }
    for entry in presets.iter().flat_map(|presets| &presets.entries) {
        index.line(entry);
    }
    let mut files = vec![("manifest.ttl".to_string(), index.finish())];
    for (plugin, name) in plugins.iter().zip(names) {
        let description = plugin::describe(manifest, plugin, version)?;
        let ui_file = ui::has_editor(plugin).then(|| {
            (
                ui::file_name(&name),
                ui::describe(plugin, &plugin_uris(plugin), binary),
            )
        });
        files.push((name, description));
        files.extend(ui_file);
    }
    if let Some(presets) = presets {
        files.push((PRESETS_FILE.to_string(), presets.file.clone()));
    }
    Ok(files)
}

/// [`bundle_files`] for the plugin crate at `crate_dir` (the folder of its plugin.toml and
/// Cargo.toml), reading plugin.toml, each plugin's params.lock and the crate's version.
///
/// # Errors
///
/// plugin.toml, params.lock or Cargo.toml can't be read or don't agree (as `nova codegen`
/// would report), or a layout isn't known.
pub fn crate_bundle_files(
    crate_dir: &Path,
    binary: &str,
    presets: Option<&BundlePresets>,
) -> Result<Vec<File>> {
    with_crate(crate_dir, |manifest, plugins| {
        let version = match &manifest.package.version {
            Some(version) => version.clone(),
            None => nova_manifest::read_cargo_package_info(&crate_dir.join("Cargo.toml"))?
                .version
                .unwrap_or_default(),
        };
        bundle_files(manifest, plugins, binary, &version, presets)
    })
}

/// [`PresetTarget::of`] each plugin of the crate at `crate_dir`, in plugin.toml's order.
///
/// # Errors
///
/// As [`crate_bundle_files`].
pub fn crate_preset_targets(crate_dir: &Path) -> Result<Vec<PresetTarget>> {
    with_crate(crate_dir, |_, plugins| {
        Ok(plugins.iter().map(PresetTarget::of).collect())
    })
}

/// Reads the crate at `crate_dir` and hands its manifest and plugins to `use_it`.
fn with_crate<T>(
    crate_dir: &Path,
    use_it: impl FnOnce(&PluginManifest, &[PluginSource<'_>]) -> Result<T>,
) -> Result<T> {
    let manifest_path = crate_dir.join(nova_manifest::NOVA_MANIFEST_FILE);
    let crate_manifest = nova_manifest::CrateManifest::read(&manifest_path)?;
    let manifest = crate_manifest.to_plugin_manifest()?;
    let members = crate_manifest.plugins();
    let mut params = Vec::new();
    let mut orders = Vec::new();
    for (module, nova) in &members {
        let resolved = nova.resolved_params()?;
        let lock = match module {
            Some(name) => crate_dir.join(name).join(nova_codegen::REGISTRY_FILE),
            None => crate_dir.join(nova_codegen::REGISTRY_FILE),
        };
        let registry = match std::fs::read_to_string(&lock) {
            Ok(text) => Registry::parse(&text)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Registry::default(),
            Err(error) => return Err(Error(format!("{}: {error}", lock.display()))),
        };
        orders.push(release_order(&registry.updated(&resolved)?));
        params.push(resolved);
    }
    let plugins: Vec<PluginSource<'_>> = members
        .iter()
        .zip(&manifest.plugins)
        .zip(params.iter().zip(&orders))
        .map(|(((_, nova), product), (params, order))| PluginSource {
            manifest: nova,
            product,
            params,
            order,
        })
        .collect();
    use_it(&manifest, &plugins)
}

/// Every key of `registry` in release order, removed ones included: the keys of
/// [`Registry::order_ids`], the order the plugin binary lists its parameters in.
pub fn release_order(registry: &Registry) -> Vec<String> {
    registry
        .order_ids()
        .into_iter()
        .filter_map(|id| {
            registry
                .params
                .iter()
                .chain(&registry.retired)
                .find(|(_, known)| **known == id)
                .map(|(key, _)| key.clone())
        })
        .collect()
}

#[cfg(test)]
mod tests;
