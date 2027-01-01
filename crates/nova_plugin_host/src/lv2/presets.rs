//! LV2 presets: `pset:Preset`s that apply to a plugin, in its own bundle (factory
//! presets) or in preset bundles of their own in the LV2 folders (the user's), each with
//! values for the plugin's control ports by symbol.

use std::path::{Path, PathBuf};

use super::store::{Node, Store};
use super::uris::{applies, lv2, pset, rdf, rdfs, rdfs_label};
use super::world::inside;
use crate::plugin_presets::{PluginPreset, PresetRef};

/// A preset found: its URI, name, whether it came with the plugin, and its port values.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Lv2Preset {
    pub(crate) uri: String,
    pub(crate) name: String,
    pub(crate) factory: bool,
    pub(crate) values: Vec<(String, f32)>,
}

impl Lv2Preset {
    pub(crate) fn listed(&self) -> PluginPreset {
        PluginPreset {
            name: self.name.clone(),
            category: String::new(),
            creator: String::new(),
            factory: self.factory,
            preset: PresetRef::Lv2 {
                uri: self.uri.clone(),
            },
        }
    }
}

/// The presets for `plugin` in its `bundle` and in the preset bundles of `folders`, by
/// name (factory ones first).
pub(crate) fn find(plugin: &str, bundle: &Path, folders: &[PathBuf]) -> Vec<Lv2Preset> {
    let mut found = in_bundle(plugin, bundle, true);
    for other in preset_bundles(folders) {
        if other != bundle {
            found.extend(in_bundle(plugin, &other, false));
        }
    }
    found.sort_by(|a, b| (!a.factory, &a.name).cmp(&(!b.factory, &b.name)));
    found.dedup_by(|a, b| a.uri == b.uri);
    found
}

/// The bundles directly in `folders` (where preset bundles live).
fn preset_bundles(folders: &[PathBuf]) -> Vec<PathBuf> {
    let mut bundles: Vec<PathBuf> = folders
        .iter()
        .filter_map(|folder| std::fs::read_dir(folder).ok())
        .flat_map(|entries| entries.flatten().map(|entry| entry.path()))
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("lv2"))
                && path.join("manifest.ttl").is_file()
        })
        .collect();
    bundles.sort();
    bundles
}

fn in_bundle(plugin: &str, bundle: &Path, factory: bool) -> Vec<Lv2Preset> {
    let mut store = Store::default();
    store.read(&bundle.join("manifest.ttl"));
    let preset_type = Node::Uri(pset::PRESET.into());
    let target = Node::Uri(plugin.into());
    let candidates: Vec<Node> = store.subjects(rdf::TYPE, &preset_type).cloned().collect();
    let mut found = Vec::new();
    for preset in candidates {
        let files: Vec<PathBuf> = store
            .objects(&preset, rdfs::SEE_ALSO)
            .filter_map(Node::uri)
            .filter_map(|uri| inside(bundle, uri))
            .collect();
        for file in files {
            store.read(&file);
        }
        if !store.says(&preset, applies::APPLIES_TO, &target) {
            continue;
        }
        let Some(uri) = preset.uri() else {
            continue;
        };
        let name = store
            .object(&preset, rdfs_label::LABEL)
            .and_then(Node::literal)
            .map_or_else(
                || uri.rsplit(['/', '#']).next().unwrap_or(uri).to_owned(),
                str::to_owned,
            );
        let values = store
            .objects(&preset, lv2::PORT)
            .filter_map(|port| {
                let symbol = store.object(port, lv2::SYMBOL)?.literal()?.to_owned();
                let value = store.object(port, pset::VALUE)?.number()? as f32;
                value.is_finite().then_some((symbol, value))
            })
            .collect();
        found.push(Lv2Preset {
            uri: uri.to_owned(),
            name,
            factory,
            values,
        });
    }
    found
}

#[cfg(test)]
mod tests {
    use nova_files::PrivateTempDir;

    use super::*;

    const PLUGIN: &str = "urn:nova:test:amp";

    fn preset_bundle(root: &Path, name: &str, preset: &str, label: &str, gain: f32) -> PathBuf {
        let bundle = root.join(name);
        std::fs::create_dir_all(&bundle).unwrap();
        std::fs::write(
            bundle.join("manifest.ttl"),
            format!(
                "@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n\
                 @prefix pset: <http://lv2plug.in/ns/ext/presets#> .\n\
                 @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
                 <{preset}> a pset:Preset ; lv2:appliesTo <{PLUGIN}> ; rdfs:seeAlso <preset.ttl> .\n"
            ),
        )
        .unwrap();
        std::fs::write(
            bundle.join("preset.ttl"),
            format!(
                "@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n\
                 @prefix pset: <http://lv2plug.in/ns/ext/presets#> .\n\
                 @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
                 <{preset}> rdfs:label \"{label}\" ;\n\
                   lv2:port [ lv2:symbol \"gain\" ; pset:value {gain} ] .\n"
            ),
        )
        .unwrap();
        bundle
    }

    #[test]
    fn presets_come_from_the_plugins_bundle_and_the_users_preset_bundles() {
        let dir = PrivateTempDir::new("nova-lv2-presets").unwrap();
        let own = preset_bundle(dir.path(), "amp.lv2", "urn:nova:test:amp#loud", "Loud", 2.0);
        let user = dir.path().join("user");
        preset_bundle(&user, "mine.lv2", "urn:nova:test:mine", "Mine", 0.5);
        // A preset for another plugin isn't listed.
        let other = preset_bundle(&user, "other.lv2", "urn:nova:test:other", "Other", 1.0);
        let manifest = std::fs::read_to_string(other.join("manifest.ttl"))
            .unwrap()
            .replace(PLUGIN, "urn:nova:test:not-this");
        std::fs::write(other.join("manifest.ttl"), manifest).unwrap();
        let found = find(PLUGIN, &own, &[user]);
        let listed: Vec<_> = found
            .iter()
            .map(|preset| (preset.name.as_str(), preset.factory, preset.values.clone()))
            .collect();
        assert_eq!(
            listed,
            [
                ("Loud", true, vec![("gain".to_owned(), 2.0)]),
                ("Mine", false, vec![("gain".to_owned(), 0.5)]),
            ]
        );
        assert_eq!(
            found[1].listed().preset,
            PresetRef::Lv2 {
                uri: "urn:nova:test:mine".into()
            }
        );
    }
}
