//! The Turtle files of a Nova plugin built as LV2, written from its plugin.toml and
//! params.lock: what `nova build -t lv2` puts beside the binary.
//!
//! - `manifest.ttl`: each plugin's URI, binary and description file, as hosts read at
//!   every scan;
//! - one description per plugin (`<bundle>.ttl`, or `<bundle>-<member>.ttl` in a bundle
//!   of several): its name, class, features and ports;
//! - one more per plugin with an editor (`<description>-ui.ttl`): its user interface.
//!
//! Port indices follow `nova_lv2_sys::ports`, which the binary follows too, so the two
//! always agree. The output is deterministic: no dates, and everything in a fixed order.

use std::path::Path;

use nova_codegen::Registry;
use nova_manifest::nova_schema::ResolvedParam;
use nova_manifest::{NovaManifest, PluginManifest, PluginProduct};

mod plugin;
mod symbols;
mod turtle;
mod ui;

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

/// The Turtle files of a bundle: `manifest.ttl` first, then each plugin's description and
/// its UI's. `binary` is the library's file name in the bundle (`nova-gain.so`), its
/// extension also naming the window system the UI embeds in (`ui::class`); `version` is
/// the plugin's version (`1.2.3`).
///
/// # Errors
///
/// A layout or bus plugin.toml names that isn't known.
pub fn bundle_files(
    manifest: &PluginManifest,
    plugins: &[PluginSource<'_>],
    binary: &str,
    version: &str,
) -> Result<Vec<File>> {
    let names: Vec<String> = plugins
        .iter()
        .map(|plugin| match &plugin.product.module {
            Some(module) => format!("{}-{module}.ttl", manifest.lv2_bundle_name),
            None => format!("{}.ttl", manifest.lv2_bundle_name),
        })
        .collect();
    let mut index = turtle::Document::new(&["lv2", "rdfs", "ui"]);
    for (plugin, name) in plugins.iter().zip(&names) {
        let uri = &plugin.product.lv2_uri;
        let mut entry = format!(
            "<{uri}>\n    a lv2:Plugin ;\n    lv2:binary <{}> ;\n    rdfs:seeAlso <{}>",
            turtle::relative_iri(binary),
            turtle::relative_iri(name)
        );
        if ui::has_editor(plugin) {
            entry.push_str(&format!(
                " , <{}> ;\n    ui:ui <{}>",
                turtle::relative_iri(&ui::file_name(name)),
                ui::uri(uri)
            ));
            entry.push_str(" .\n\n");
            entry.push_str(&ui::manifest_entry(uri, binary, name));
        } else {
            entry.push_str(" .");
        }
        index.line(&entry);
    }
    let mut files = vec![("manifest.ttl".to_string(), index.finish())];
    for (plugin, name) in plugins.iter().zip(names) {
        let description = plugin::describe(manifest, plugin, version)?;
        let ui_file =
            ui::has_editor(plugin).then(|| (ui::file_name(&name), ui::describe(plugin, binary)));
        files.push((name, description));
        files.extend(ui_file);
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
pub fn crate_bundle_files(crate_dir: &Path, binary: &str) -> Result<Vec<File>> {
    let manifest_path = crate_dir.join(nova_manifest::NOVA_MANIFEST_FILE);
    let crate_manifest = nova_manifest::CrateManifest::read(&manifest_path)?;
    let mut manifest = crate_manifest.to_plugin_manifest()?;
    if manifest.package.version.is_none() {
        manifest.package.version =
            nova_manifest::read_cargo_package_info(&crate_dir.join("Cargo.toml"))?.version;
    }
    let version = manifest.package.version.clone().unwrap_or_default();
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
    bundle_files(&manifest, &plugins, binary, &version)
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
