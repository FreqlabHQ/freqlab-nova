//! Saving an LV2 preset as other LV2 hosts do: a preset bundle of its own in the user's
//! LV2 folder (`~/.lv2`, `%APPDATA%\LV2` on Windows), whose manifest names the preset and
//! whose file holds the control values by port symbol and the plugin's state
//! (`state:state`). The preset's URI is its file's.
//!
//! State values are written as the Turtle literals [`presets`](super::presets) reads back
//! as the same atom types; a file is written as its `file:` URI. Values of other types (a
//! plugin's own objects) are left out: LV2 presets carry plain values.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use super::paths::folder_for;
use super::state::Property;
use super::store::{Node, Store, path_to_file_uri};
use super::uris::{pset, rdf};
use crate::error::HostError;

const ATOM: &str = "http://lv2plug.in/ns/ext/atom#";
const XSD: &str = "http://www.w3.org/2001/XMLSchema#";

/// The user's LV2 folder, where saved presets go: `~/.lv2` (`%APPDATA%\LV2` on Windows),
/// the first of the standard folders LV2 hosts search there.
pub(crate) fn user_folder() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("APPDATA").map(|dir| PathBuf::from(dir).join("LV2"))
    } else {
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".lv2"))
    }
}

/// What a saved preset holds.
pub(crate) struct Saved<'a> {
    pub(crate) plugin_uri: &'a str,
    pub(crate) plugin_name: &'a str,
    pub(crate) name: &'a str,
    pub(crate) values: &'a [(String, f32)],
    pub(crate) properties: &'a [Property],
}

/// Writes `preset` as a bundle in `folder` (replacing a preset of the same plugin and name
/// saved there before); returns the preset's URI.
///
/// # Errors
///
/// [`HostError::InvalidArgument`] for a name with nothing to name a file by;
/// [`HostError::State`] when the bundle can't be written.
pub(crate) fn write(folder: &Path, preset: &Saved<'_>) -> Result<String, HostError> {
    let stem = file_name(preset.name);
    if stem.is_empty() {
        return Err(HostError::InvalidArgument(format!(
            "no file name in the preset name {:?}",
            preset.name
        )));
    }
    let bundle = folder.join(format!("{}_{stem}.lv2", file_name(preset.plugin_name)));
    let file = bundle.join(format!("{stem}.ttl"));
    let unwritable =
        |error: std::io::Error| HostError::State(format!("{}: {error}", bundle.display()));
    std::fs::create_dir_all(&bundle).map_err(unwritable)?;
    let uri = path_to_file_uri(&file)
        .ok_or_else(|| HostError::State(format!("{} isn't text", file.display())))?;
    let plugin = iri(preset.plugin_uri);
    let manifest = format!(
        "@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n\
         @prefix pset: <http://lv2plug.in/ns/ext/presets#> .\n\
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\n\
         <{stem}.ttl> a pset:Preset ;\n    lv2:appliesTo {plugin} ;\n    rdfs:seeAlso <{stem}.ttl> .\n"
    );
    let body = preset_text(preset, &plugin);
    nova_files::write_atomically(&file, body.as_bytes()).map_err(unwritable)?;
    nova_files::write_atomically(&bundle.join("manifest.ttl"), manifest.as_bytes())
        .map_err(unwritable)?;
    Ok(uri)
}

/// The preset file: its label, the control values and the plugin's state.
fn preset_text(preset: &Saved<'_>, plugin: &str) -> String {
    let mut text = String::from(
        "@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n\
         @prefix pset: <http://lv2plug.in/ns/ext/presets#> .\n\
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
         @prefix state: <http://lv2plug.in/ns/ext/state#> .\n\
         @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\n",
    );
    let _ = write!(
        text,
        "<> a pset:Preset ;\n    lv2:appliesTo {plugin} ;\n    rdfs:label {}",
        string(preset.name)
    );
    let ports: Vec<String> = preset
        .values
        .iter()
        .filter(|(_, value)| value.is_finite())
        .map(|(symbol, value)| {
            format!(
                "[ lv2:symbol {} ; pset:value {} ]",
                string(symbol),
                decimal(f64::from(*value))
            )
        })
        .collect();
    if !ports.is_empty() {
        let _ = write!(text, " ;\n    lv2:port {}", ports.join(" ,\n        "));
    }
    let state: Vec<String> = preset
        .properties
        .iter()
        .filter_map(|property| {
            let value = literal(property, preset.plugin_uri)?;
            Some(format!("{} {value}", iri(&property.key)))
        })
        .collect();
    if !state.is_empty() {
        let _ = write!(
            text,
            " ;\n    state:state [\n        {}\n    ]",
            state.join(" ;\n        ")
        );
    }
    text.push_str(" .\n");
    text
}

/// A property's value as the Turtle [`presets`](super::presets) reads back as its type;
/// `None` for a type a preset doesn't carry.
fn literal(property: &Property, plugin_uri: &str) -> Option<String> {
    let bytes = STANDARD.decode(&property.value).ok()?;
    let four = || -> Option<[u8; 4]> { bytes.get(..4)?.try_into().ok() };
    let eight = || -> Option<[u8; 8]> { bytes.get(..8)?.try_into().ok() };
    let text = || {
        let end = bytes
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(bytes.len());
        String::from_utf8(bytes[..end].to_vec()).ok()
    };
    Some(match property.kind.strip_prefix(ATOM)? {
        "Int" => typed(i32::from_ne_bytes(four()?), "int"),
        "Long" => typed(i64::from_ne_bytes(eight()?), "long"),
        "Float" => {
            let value = f32::from_ne_bytes(four()?);
            value
                .is_finite()
                .then(|| typed(decimal(f64::from(value)), "float"))?
        }
        "Double" => {
            let value = f64::from_ne_bytes(eight()?);
            value.is_finite().then(|| typed(decimal(value), "double"))?
        }
        "Bool" => typed(i32::from_ne_bytes(four()?) != 0, "boolean"),
        "String" => format!("{}^^xsd:string", string(&text()?)),
        "Chunk" => format!("\"{}\"^^xsd:base64Binary", STANDARD.encode(&bytes)),
        "URID" => iri(&text()?),
        "Path" => {
            let path = PathBuf::from(text()?);
            // A relative path is one in the plugin's own state folder.
            let path = if path.is_absolute() {
                path
            } else {
                folder_for(plugin_uri).join(path)
            };
            format!("<{}>", path_to_file_uri(&path)?)
        }
        _ => return None,
    })
}

fn typed(value: impl std::fmt::Display, kind: &str) -> String {
    format!("\"{value}\"^^<{XSD}{kind}>")
}

/// A number Turtle reads as a decimal (with a point).
fn decimal(value: f64) -> String {
    let text = format!("{value:?}");
    if text.contains(['.', 'e', 'E']) {
        text
    } else {
        format!("{text}.0")
    }
}

/// `text` as a Turtle string.
fn string(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for c in text.chars() {
        match c {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(quoted, "\\u{:04X}", c as u32);
            }
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

/// `uri` as a Turtle IRI, with what an IRI can't hold escaped.
fn iri(uri: &str) -> String {
    let mut text = String::with_capacity(uri.len() + 2);
    text.push('<');
    for c in uri.chars() {
        match c {
            '<' | '>' | '"' | '{' | '}' | '|' | '^' | '`' | '\\' => {
                let _ = write!(text, "\\u{:04X}", c as u32);
            }
            c if c <= ' ' => {
                let _ = write!(text, "\\u{:04X}", c as u32);
            }
            c => text.push(c),
        }
    }
    text.push('>');
    text
}

/// A name as part of a file name: letters, digits, `-` and `_`, the rest `_`.
fn file_name(name: &str) -> String {
    name.trim()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Removes a preset bundle [`write`] made for `plugin_uri`: one directly in `folder` that
/// holds the preset's file and its manifest and nothing else, whose manifest names that
/// preset alone (no plugin) and says it applies to this plugin. Its two files go, then
/// the (empty) folder.
///
/// # Errors
///
/// [`HostError::Unsupported`] for any other preset (the plugin's own, one in a bundle of
/// more, another plugin's); [`HostError::State`] when it can't be removed.
pub(crate) fn delete(folder: &Path, plugin_uri: &str, uri: &str) -> Result<(), HostError> {
    let elsewhere = || HostError::Unsupported("deleting a preset that isn't a user preset");
    let file = super::store::file_uri_to_path(uri).ok_or_else(elsewhere)?;
    let bundle = file.parent().ok_or_else(elsewhere)?;
    let (Ok(real_bundle), Ok(real_folder)) = (bundle.canonicalize(), folder.canonicalize()) else {
        return Err(elsewhere());
    };
    if real_bundle.parent() != Some(real_folder.as_path()) {
        return Err(elsewhere());
    }
    let manifest = bundle.join("manifest.ttl");
    // Exactly the two files a saved preset's bundle has, no links, nothing else.
    let mut entries: Vec<PathBuf> = std::fs::read_dir(bundle)
        .map_err(|_| elsewhere())?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<_, _>>()
        .map_err(|_| elsewhere())?;
    entries.sort();
    let mut expected = vec![manifest.clone(), file.clone()];
    expected.sort();
    let plain_files = expected
        .iter()
        .all(|path| std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file()));
    if entries != expected || !plain_files {
        return Err(elsewhere());
    }
    let mut store = Store::default();
    store.read(&manifest);
    let preset = Node::Uri(uri.to_owned());
    let preset_type = Node::Uri(pset::PRESET.into());
    let presets: Vec<&Node> = store.subjects(rdf::TYPE, &preset_type).collect();
    let plugin_type = Node::Uri(super::uris::lv2::PLUGIN.into());
    let names_a_plugin = store.subjects(rdf::TYPE, &plugin_type).next().is_some();
    let applies = store.says(
        &preset,
        super::uris::applies::APPLIES_TO,
        &Node::Uri(plugin_uri.to_owned()),
    );
    if presets != [&preset] || names_a_plugin || !applies {
        return Err(elsewhere());
    }
    let unremovable =
        |error: std::io::Error| HostError::State(format!("{}: {error}", bundle.display()));
    std::fs::remove_file(&file).map_err(unremovable)?;
    std::fs::remove_file(&manifest).map_err(unremovable)?;
    std::fs::remove_dir(bundle).map_err(unremovable)
}

#[cfg(test)]
mod tests {
    use nova_files::PrivateTempDir;

    use super::*;
    use crate::lv2::ffi::STATE_POD_PORTABLE;
    use crate::lv2::presets::find;

    const PLUGIN: &str = "urn:nova:test:amp";

    fn property(key: &str, kind: &str, bytes: &[u8]) -> Property {
        Property {
            key: format!("urn:k:{key}"),
            kind: format!("{ATOM}{kind}"),
            flags: STATE_POD_PORTABLE,
            value: STANDARD.encode(bytes),
        }
    }

    #[test]
    fn a_saved_preset_reads_back_as_it_was_saved_and_is_deleted() {
        let dir = PrivateTempDir::new("nova-lv2-preset-save").unwrap();
        let folder = dir.path().join("user");
        let sample = dir.path().join("my kick.wav");
        let mut path = sample.to_str().unwrap().as_bytes().to_vec();
        path.push(0);
        let properties = vec![
            property("int", "Int", &42_i32.to_ne_bytes()),
            property("long", "Long", &(1_i64 << 40).to_ne_bytes()),
            property("float", "Float", &0.5_f32.to_ne_bytes()),
            property("double", "Double", &0.1_f64.to_ne_bytes()),
            property("bool", "Bool", &1_i32.to_ne_bytes()),
            property("text", "String", b"say \"hi\"\n\\\0"),
            property("blob", "Chunk", &[0, 1, 2, 255]),
            property("file", "Path", &path),
            property("uri", "URID", b"urn:nova:test:mode#fast"),
        ];
        let values = vec![("gain".to_owned(), 0.75), ("mode".to_owned(), 2.0)];
        let uri = write(
            &folder,
            &Saved {
                plugin_uri: PLUGIN,
                plugin_name: "Test Amp",
                name: "Warm / Loud",
                values: &values,
                properties: &properties,
            },
        )
        .unwrap();
        assert!(
            uri.starts_with("file://") && uri.ends_with("Warm___Loud.ttl"),
            "{uri}"
        );
        let found = find(PLUGIN, Path::new("/nowhere"), std::slice::from_ref(&folder));
        let [preset] = &found[..] else {
            panic!("{}", found.len())
        };
        assert_eq!(
            (preset.uri.as_str(), preset.name.as_str(), preset.factory),
            (uri.as_str(), "Warm / Loud", false)
        );
        assert_eq!(preset.values, values);
        assert_eq!(
            preset.properties, properties,
            "every type comes back as itself"
        );
        // Saved again under the same name, it replaces the first.
        write(
            &folder,
            &Saved {
                plugin_uri: PLUGIN,
                plugin_name: "Test Amp",
                name: "Warm / Loud",
                values: &[("gain".to_owned(), 0.25)],
                properties: &[],
            },
        )
        .unwrap();
        let found = find(PLUGIN, Path::new("/nowhere"), std::slice::from_ref(&folder));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].values, [("gain".to_owned(), 0.25)]);
        assert!(matches!(
            delete(&folder, PLUGIN, "file:///elsewhere/x.ttl"),
            Err(HostError::Unsupported(_))
        ));
        assert!(
            delete(&folder, "urn:nova:test:other", &uri).is_err(),
            "another plugin's"
        );
        // A bundle holding anything more than the preset isn't the host's to remove.
        let bundle = super::super::store::file_uri_to_path(&uri).unwrap();
        let extra = bundle.with_file_name("sample.wav");
        std::fs::write(&extra, b"").unwrap();
        assert!(delete(&folder, PLUGIN, &uri).is_err());
        std::fs::remove_file(&extra).unwrap();
        delete(&folder, PLUGIN, &uri).unwrap();
        assert!(!bundle.parent().unwrap().exists());
        assert!(find(PLUGIN, Path::new("/nowhere"), &[folder]).is_empty());
    }

    #[test]
    fn a_name_without_letters_is_refused() {
        let dir = PrivateTempDir::new("nova-lv2-preset-name").unwrap();
        let saved = Saved {
            plugin_uri: PLUGIN,
            plugin_name: "Amp",
            name: "  ",
            values: &[],
            properties: &[],
        };
        assert!(matches!(
            write(dir.path(), &saved),
            Err(HostError::InvalidArgument(_))
        ));
    }
}
