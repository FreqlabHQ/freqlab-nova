//! LV2 presets: `pset:Preset`s that apply to a plugin, in its own bundle (factory
//! presets) or in preset bundles of their own in the LV2 folders (the user's), each with
//! values for the plugin's control ports by symbol and the plugin's own state
//! (`state:state`), whose properties the plugin's state interface takes.
//!
//! A state property's value is a Turtle literal of an XSD type (as an atom of the
//! matching type), a file (as a path) or another URI (as a URI's number); other values,
//! such as nested objects, are left out.

use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use super::ffi::STATE_POD_PORTABLE;
use super::paths::is_local;
use super::state::Property;
use super::store::{Node, Store, file_uri_to_path};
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
    /// The plugin's own state.
    pub(crate) properties: Vec<Property>,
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
        // A manifest that says whose preset it is saves reading another plugin's.
        let applies: Vec<&Node> = store.objects(&preset, applies::APPLIES_TO).collect();
        if !applies.is_empty() && !applies.contains(&&target) {
            continue;
        }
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
        let properties = store
            .object(&preset, pset::STATE)
            .map(|state| properties(&store, state))
            .unwrap_or_default();
        found.push(Lv2Preset {
            uri: uri.to_owned(),
            name,
            factory,
            values,
            properties,
        });
    }
    found
}

const XSD: &str = "http://www.w3.org/2001/XMLSchema#";
const ATOM: &str = "http://lv2plug.in/ns/ext/atom#";

/// A `state:state` node's properties, as the plugin's state interface takes them.
fn properties(store: &Store, state: &Node) -> Vec<Property> {
    store
        .about(state)
        .filter_map(|(key, value)| {
            let (kind, bytes) = value_of(value)?;
            Some(Property {
                key: key.to_owned(),
                kind: format!("{ATOM}{kind}"),
                flags: STATE_POD_PORTABLE,
                value: STANDARD.encode(bytes),
            })
        })
        .collect()
}

/// A value's atom type (its name in the atom vocabulary) and bytes.
fn value_of(node: &Node) -> Option<(&'static str, Vec<u8>)> {
    let text_of = |text: &str| {
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(0);
        bytes
    };
    match node {
        Node::Uri(uri) if uri.starts_with("file:") => {
            let path = file_uri_to_path(uri)?;
            let path = path.to_str().filter(|path| is_local(path))?;
            // A file URI's separators are `/`; the platform's are given.
            #[cfg(windows)]
            let path = &path.replace('/', "\\");
            Some(("Path", text_of(path)))
        }
        // A URI's number, kept as its text (see `state`).
        Node::Uri(uri) => Some(("URID", uri.as_bytes().to_vec())),
        Node::Literal(raw, datatype) => {
            let text = raw.trim();
            let kind = datatype.strip_prefix(XSD)?;
            Some(match kind {
                "int" => ("Int", text.parse::<i32>().ok()?.to_ne_bytes().to_vec()),
                "long" => ("Long", text.parse::<i64>().ok()?.to_ne_bytes().to_vec()),
                "integer" => match text.parse::<i64>().ok()? {
                    small if i32::try_from(small).is_ok() => {
                        ("Int", (small as i32).to_ne_bytes().to_vec())
                    }
                    large => ("Long", large.to_ne_bytes().to_vec()),
                },
                "float" => ("Float", text.parse::<f32>().ok()?.to_ne_bytes().to_vec()),
                "double" | "decimal" => {
                    ("Double", text.parse::<f64>().ok()?.to_ne_bytes().to_vec())
                }
                "boolean" => {
                    let value = matches!(text, "true" | "1");
                    ("Bool", i32::from(value).to_ne_bytes().to_vec())
                }
                "base64Binary" => ("Chunk", STANDARD.decode(text).ok()?),
                "string" => ("String", text_of(raw)),
                _ => return None,
            })
        }
        Node::Blank(_) => None,
    }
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

    #[test]
    fn a_presets_state_becomes_properties_of_the_matching_types() {
        let dir = PrivateTempDir::new("nova-lv2-preset-state").unwrap();
        let bundle = preset_bundle(dir.path(), "amp.lv2", "urn:nova:test:amp#full", "Full", 1.0);
        let extra = "@prefix state: <http://lv2plug.in/ns/ext/state#> .\n\
             @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\
             <urn:nova:test:amp#full> state:state [\n\
               <urn:k:int> 42 ;\n\
               <urn:k:float> \"0.5\"^^xsd:float ;\n\
               <urn:k:double> 0.25 ;\n\
               <urn:k:bool> true ;\n\
               <urn:k:text> \" spaced \" ;\n\
               <urn:k:blob> \"AQID\"^^xsd:base64Binary ;\n\
               <urn:k:file> <kick.wav> ;\n\
               <urn:k:uri> <urn:nova:test:mode#fast> ;\n\
               <urn:k:nested> [ <urn:k:inner> 1 ]\n\
             ] .\n";
        let mut text = std::fs::read_to_string(bundle.join("preset.ttl")).unwrap();
        text.push_str(extra);
        std::fs::write(bundle.join("preset.ttl"), text).unwrap();
        let found = find(PLUGIN, &bundle, &[]);
        let properties: Vec<(String, String, Vec<u8>)> = found[0]
            .properties
            .iter()
            .map(|property| {
                (
                    property.key.trim_start_matches("urn:k:").to_owned(),
                    property.kind.trim_start_matches(ATOM).to_owned(),
                    STANDARD.decode(&property.value).unwrap(),
                )
            })
            .collect();
        let path = bundle.join("kick.wav");
        let mut path = path.to_str().unwrap().as_bytes().to_vec();
        path.push(0);
        let expected: Vec<(String, String, Vec<u8>)> = [
            ("int", "Int", 42_i32.to_ne_bytes().to_vec()),
            ("float", "Float", 0.5_f32.to_ne_bytes().to_vec()),
            ("double", "Double", 0.25_f64.to_ne_bytes().to_vec()),
            ("bool", "Bool", 1_i32.to_ne_bytes().to_vec()),
            ("text", "String", b" spaced \0".to_vec()),
            ("blob", "Chunk", vec![1, 2, 3]),
            ("file", "Path", path),
            ("uri", "URID", b"urn:nova:test:mode#fast".to_vec()),
        ]
        .into_iter()
        .map(|(key, kind, bytes)| (key.to_owned(), kind.to_owned(), bytes))
        .collect();
        assert_eq!(properties, expected, "the nested object is left out");
        assert!(
            found[0]
                .properties
                .iter()
                .all(|p| p.flags == STATE_POD_PORTABLE)
        );
    }
}
