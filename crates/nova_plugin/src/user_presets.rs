//! User presets: files the user saves from the editor and loads back, in the platform's
//! preset folder, which hosts can also index through CLAP preset discovery.
//!
//! A `.novapreset` file is JSON: `{ "format": "nova-preset", "version": 1, "plugin": <id>,
//! "name", "category", "state": <the session state chunk> }`. Loading runs the state's
//! migrations like a session load, so presets saved by an older version still load.

use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value;
#[cfg(feature = "editor")]
use serde_json::json;

use crate::info::PluginInfo;

pub(crate) const EXTENSION: &str = "novapreset";
const FORMAT: &str = "nova-preset";
/// The largest preset file read. A state is at most
/// [`MAX_STATE_BYTES`](nova_params::state::MAX_STATE_BYTES) as compact JSON; the file
/// holds it pretty-printed, which this leaves room for.
const MAX_FILE_BYTES: u64 = 4 * nova_params::state::MAX_STATE_BYTES as u64;

/// The folder user presets go in: `~/Library/Audio/Presets/<vendor>/<name>` (macOS, where
/// AU presets live too), `%APPDATA%\<vendor>\<name>\Presets` (Windows),
/// `$XDG_DATA_HOME/<vendor>/<name>/presets` elsewhere. `NOVA_USER_PRESETS` overrides it.
pub(crate) fn dir(info: &PluginInfo) -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("NOVA_USER_PRESETS").filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let vendor = safe_name(info.vendor);
    let name = safe_name(info.name);
    if cfg!(target_os = "macos") {
        let home = std::env::var_os("HOME")?;
        Some(
            PathBuf::from(home)
                .join("Library/Audio/Presets")
                .join(vendor)
                .join(name),
        )
    } else if cfg!(windows) {
        let appdata = std::env::var_os("APPDATA")?;
        Some(
            PathBuf::from(appdata)
                .join(vendor)
                .join(name)
                .join("Presets"),
        )
    } else {
        let data = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
            })?;
        Some(data.join(vendor).join(name).join("presets"))
    }
}

/// A file name from a preset or plugin name: no separators or characters the file
/// systems reject.
pub(crate) fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "Preset".to_string()
    } else {
        trimmed.chars().take(120).collect()
    }
}

/// What the browser shows for one file.
#[derive(Debug)]
pub(crate) struct PresetFile {
    pub name: String,
    pub category: String,
    pub path: PathBuf,
}

/// A preset file's fields, with its state as `S`: [`IgnoredAny`] skips it unparsed.
#[derive(Deserialize)]
struct Contents<S> {
    #[serde(default, deserialize_with = "text")]
    format: Option<String>,
    #[serde(default, deserialize_with = "text")]
    plugin: Option<String>,
    #[serde(default, deserialize_with = "text")]
    name: Option<String>,
    #[serde(default, deserialize_with = "text")]
    category: Option<String>,
    #[serde(default)]
    state: S,
}

/// A field's text, or `None` when it holds anything else.
fn text<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::String(text) => Some(text),
        _ => None,
    })
}

/// Parses JSON from `reader`, taking at most `limit` bytes from it: `None` when it holds
/// more.
fn json_within<T: for<'de> Deserialize<'de>>(
    reader: impl Read,
    limit: u64,
) -> Option<serde_json::Result<T>> {
    let mut reader = std::io::BufReader::new(reader.take(limit.saturating_add(1)));
    let parsed = serde_json::from_reader(&mut reader);
    (reader.get_ref().limit() > 0).then_some(parsed)
}

/// Parses a preset file, checking its size and that it belongs to this plugin.
fn parse<S: Default + for<'de> Deserialize<'de>>(
    info: &PluginInfo,
    path: &Path,
) -> Result<(PresetFile, S), String> {
    let failed = |error: &dyn std::fmt::Display| format!("{}: {error}", path.display());
    let too_large = |size: &str| {
        format!(
            "{} is {size}; a preset holds at most {MAX_FILE_BYTES} bytes",
            path.display()
        )
    };
    // Before opening it: opening a pipe would wait for its other end.
    let metadata = std::fs::metadata(path).map_err(|error| failed(&error))?;
    if !metadata.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err(too_large(&format!("{} bytes", metadata.len())));
    }
    let file = std::fs::File::open(path).map_err(|error| failed(&error))?;
    // The file may have grown since its length was read: the read has the same limit.
    let contents: Contents<S> = json_within(file, MAX_FILE_BYTES)
        .ok_or_else(|| too_large("larger"))?
        .map_err(|error| failed(&error))?;
    if contents.format.as_deref() != Some(FORMAT) {
        return Err(format!("{} is not a Nova preset", path.display()));
    }
    if contents.plugin.as_deref() != Some(info.id) {
        return Err(format!(
            "{} is a preset for {}, not {}",
            path.display(),
            contents.plugin.as_deref().unwrap_or("another plugin"),
            info.id
        ));
    }
    let file = PresetFile {
        name: contents.name.unwrap_or_else(|| {
            path.file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default()
        }),
        category: contents.category.unwrap_or_default(),
        path: path.to_path_buf(),
    };
    Ok((file, contents.state))
}

/// Reads a preset file: what the browser shows for it, and its state.
pub(crate) fn read(info: &PluginInfo, path: &Path) -> Result<(PresetFile, Value), String> {
    parse(info, path)
}

/// Reads what the browser shows for a preset file, without building its state.
pub(crate) fn header(info: &PluginInfo, path: &Path) -> Result<PresetFile, String> {
    parse::<IgnoredAny>(info, path).map(|(file, _)| file)
}

/// Every preset in the user folder, by name.
pub(crate) fn list(info: &PluginInfo) -> Vec<PresetFile> {
    let Some(dir) = dir(info) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut presets: Vec<PresetFile> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == EXTENSION)
        })
        .filter_map(|path| match header(info, &path) {
            Ok(file) => Some(file),
            Err(error) => {
                log::warn!("skipping user preset: {error}");
                None
            }
        })
        .collect();
    presets.sort_by_key(|preset| preset.name.to_lowercase());
    presets
}

/// The file contents for a saved state chunk.
#[cfg(feature = "editor")]
pub(crate) fn encode(
    info: &PluginInfo,
    name: &str,
    category: &str,
    state: &[u8],
) -> Result<Vec<u8>, String> {
    let state: Value = serde_json::from_slice(state).map_err(|error| error.to_string())?;
    serde_json::to_vec_pretty(&json!({
        "format": FORMAT,
        "version": 1,
        "plugin": info.id,
        "name": name,
        "category": category,
        "state": state,
    }))
    .map_err(|error| error.to_string())
}

/// Where a new preset called `name` goes in the user folder.
#[cfg(feature = "editor")]
pub(crate) fn path_for(info: &PluginInfo, name: &str) -> Result<PathBuf, String> {
    let dir = dir(info).ok_or("no user preset folder (no home directory)")?;
    Ok(dir.join(format!("{}.{EXTENSION}", safe_name(name))))
}

/// Deletes a preset, only inside the user folder.
#[cfg(feature = "editor")]
pub(crate) fn delete(info: &PluginInfo, path: &Path) -> Result<(), String> {
    let dir = dir(info).ok_or("no user preset folder")?;
    let dir = dir.canonicalize().map_err(|error| error.to_string())?;
    let target = path
        .canonicalize()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if target.parent() != Some(dir.as_path())
        || target.extension().is_none_or(|ext| ext != EXTENSION)
    {
        return Err(format!(
            "{} isn't a preset in {}",
            path.display(),
            dir.display()
        ));
    }
    std::fs::remove_file(&target).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::offline::tests::INFO;

    fn preset_dir(test: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("nova-user-presets-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn names_are_safe_file_names() {
        assert_eq!(safe_name("Warm / Pad: 2"), "Warm _ Pad_ 2");
        assert_eq!(safe_name("  ..  "), "Preset");
        assert_eq!(safe_name("Lead"), "Lead");
    }

    #[test]
    fn a_preset_reads_back_and_its_header_reads_without_its_state() {
        let dir = preset_dir("read");
        let path = dir.join("Warm.novapreset");
        let state = r#"{"params":{"gain":0.5}}"#;
        std::fs::write(
            &path,
            format!(
                r#"{{"format":"nova-preset","version":1,"plugin":"{}","name":"Warm","category":"Pads","state":{state}}}"#,
                INFO.id
            ),
        )
        .unwrap();
        let (file, read_state) = read(&INFO, &path).unwrap();
        assert_eq!(
            (file.name.as_str(), file.category.as_str()),
            ("Warm", "Pads")
        );
        assert_eq!(read_state, serde_json::from_str::<Value>(state).unwrap());
        let listed = header(&INFO, &path).unwrap();
        assert_eq!(
            (listed.name.as_str(), listed.category.as_str(), &listed.path),
            ("Warm", "Pads", &path)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_name_that_is_not_text_falls_back_to_the_file_name() {
        let dir = preset_dir("name");
        let path = dir.join("From File.novapreset");
        std::fs::write(
            &path,
            format!(
                r#"{{"format":"nova-preset","plugin":"{}","name":7}}"#,
                INFO.id
            ),
        )
        .unwrap();
        let (file, state) = read(&INFO, &path).unwrap();
        assert_eq!(
            (file.name.as_str(), file.category.as_str()),
            ("From File", "")
        );
        assert_eq!(state, Value::Null);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn other_files_are_refused_by_format_plugin_and_size() {
        let dir = preset_dir("refused");
        let path = dir.join("x.novapreset");
        std::fs::write(&path, r#"{"format":"something-else"}"#).unwrap();
        assert!(
            header(&INFO, &path)
                .unwrap_err()
                .ends_with("is not a Nova preset")
        );
        std::fs::write(&path, r#"{"format":"nova-preset","plugin":"com.other"}"#).unwrap();
        assert!(
            header(&INFO, &path)
                .unwrap_err()
                .ends_with("is a preset for com.other, not com.test.offline")
        );
        // Sparse: the length alone refuses it, before anything is read.
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_FILE_BYTES + 1).unwrap();
        drop(file);
        let error = header(&INFO, &path).unwrap_err();
        assert!(error.contains("a preset holds at most"), "{error}");
        assert!(read(&INFO, &path).is_err());
        // A folder with a preset's name is never opened.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(header(&INFO, &path).unwrap_err().ends_with("is not a file"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_read_stops_at_the_size_limit_whatever_the_length_said() {
        let json = br#"{"a":1}"#;
        let parsed = |limit| json_within::<Value>(&json[..], limit).map(Result::ok);
        assert_eq!(
            parsed(json.len() as u64),
            Some(Some(serde_json::json!({ "a": 1 })))
        );
        assert_eq!(parsed(json.len() as u64 - 1), None);
        // Valid JSON within the limit, with more after it than the limit allows.
        let padded = [&json[..], &[b' '; 64]].concat();
        assert!(json_within::<Value>(&padded[..], 16).is_none());
        // Not JSON, within the limit: the parser's error.
        assert!(matches!(json_within::<Value>(&b"x"[..], 16), Some(Err(_))));
    }
}
