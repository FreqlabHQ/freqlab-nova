//! A hosted plugin's presets whatever its format, in one form a browser lists and loads.
//!
//! - The plugin's own presets, which its code reports ([`HostedPlugin::presets`]): CLAP
//!   preset discovery, VST3 programs, Audio Unit factory presets. Out of process the helper
//!   asks the plugin, so no plugin code runs in the host.
//! - Preset files in the format's standard folders ([`preset_files`]): `.vstpreset` and
//!   `.aupreset`, under the vendor's and the plugin's names. Listing them reads folders
//!   only; loading one hands its bytes to the plugin.
//!
//! [`HostedPlugin::presets`]: crate::HostedPlugin::presets

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::presets::{Preset, PresetLocation};
use crate::{PluginDescription, PluginFormat};

/// A preset file bigger than this isn't read (a preset is a plugin's state, not a sample
/// library).
pub const MAX_PRESET_FILE: u64 = 64 << 20;

/// Folders deeper than this under a plugin's preset folder aren't listed.
const MAX_DEPTH: usize = 4;

/// `CLAP_PRESET_DISCOVERY_IS_FACTORY_CONTENT`.
const CLAP_FACTORY: u32 = 1 << 0;

/// A preset for a browser: what to show, and what loads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginPreset {
    /// Display name.
    pub name: String,
    /// A group to show it under (a CLAP feature word, a preset subfolder); empty when none.
    pub category: String,
    /// Who made it; empty when not known.
    pub creator: String,
    /// It came with the plugin (factory content), rather than from the user.
    pub factory: bool,
    /// What loads it ([`HostedPlugin::load_preset`](crate::HostedPlugin::load_preset)).
    pub preset: PresetRef,
}

/// What loads a preset, in its format's terms.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum PresetRef {
    /// A CLAP preset: inside the plugin or in a file, named by its load key (CLAP
    /// preset-load).
    Clap {
        /// Inside the plugin, or the file it is in.
        location: PresetLocation,
        /// Names it within its location.
        #[serde(rename = "loadKey")]
        load_key: String,
    },
    /// A VST3 program of the root unit.
    Program {
        /// Its place in the list.
        index: usize,
    },
    /// An Audio Unit factory preset.
    Factory {
        /// The unit's number for it.
        number: i32,
    },
    /// A `.vstpreset` or `.aupreset` file.
    File {
        /// The file.
        path: PathBuf,
    },
    /// An LV2 preset, by its URI (in the plugin's bundle or a preset bundle).
    Lv2 {
        /// The preset's URI.
        uri: String,
    },
    /// An Audio Unit v3 user preset (`AUAudioUnit.userPresets`).
    AuUser {
        /// The unit's number for it (below zero).
        number: i64,
    },
}

impl PluginPreset {
    /// A CLAP preset-discovery result.
    pub(crate) fn from_clap(preset: Preset) -> Self {
        Self {
            category: preset
                .features
                .first()
                .cloned()
                .or(preset.soundpack)
                .unwrap_or_default(),
            creator: preset.creators.join(", "),
            factory: preset.flags & CLAP_FACTORY != 0,
            preset: PresetRef::Clap {
                location: preset.location,
                load_key: preset.load_key,
            },
            name: preset.name,
        }
    }

    /// An Audio Unit v3 user preset.
    #[cfg(target_os = "macos")]
    pub(crate) fn au_user(preset: crate::au::AuUserPreset) -> Self {
        Self {
            name: preset.name,
            category: String::new(),
            creator: String::new(),
            factory: false,
            preset: PresetRef::AuUser {
                number: preset.number,
            },
        }
    }

    /// A program or factory preset named `name`, reached through `preset`.
    #[cfg_attr(
        not(any(feature = "vst3", target_os = "macos")),
        allow(
            dead_code,
            reason = "VST3 programs and Audio Unit factory presets use it"
        )
    )]
    pub(crate) fn factory(name: String, preset: PresetRef) -> Self {
        Self {
            name,
            category: String::new(),
            creator: String::new(),
            factory: true,
            preset,
        }
    }
}

/// Reads a preset file for loading: a regular file, of at most [`MAX_PRESET_FILE`] bytes
/// however it changes while it is read.
///
/// # Errors
///
/// [`HostError::State`](crate::HostError::State) when it can't be read or isn't a regular
/// file; [`HostError::InvalidArgument`](crate::HostError::InvalidArgument) when it is
/// bigger than a preset may be.
pub fn read_preset_file(path: &Path) -> Result<Vec<u8>, crate::HostError> {
    use std::io::Read;
    let unreadable =
        |error: std::io::Error| crate::HostError::State(format!("{}: {error}", path.display()));
    let file = std::fs::File::open(path).map_err(unreadable)?;
    if !file.metadata().map_err(unreadable)?.is_file() {
        return Err(crate::HostError::State(format!(
            "{} isn't a file",
            path.display()
        )));
    }
    let mut bytes = Vec::new();
    file.take(MAX_PRESET_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if bytes.len() as u64 > MAX_PRESET_FILE {
        return Err(crate::HostError::InvalidArgument(format!(
            "{} is bigger than a preset may be",
            path.display()
        )));
    }
    Ok(bytes)
}

/// `plugin`'s preset files in its format's standard folders: `.vstpreset` for VST3,
/// `.aupreset` for an Audio Unit, under `<folder>/<vendor>/<plugin name>/` (subfolders
/// are categories). None for CLAP, whose files its preset discovery reports. A vendor or
/// name that isn't a plain folder name (a separator, `..`) finds nothing.
pub fn preset_files(plugin: &PluginDescription) -> Vec<PluginPreset> {
    let (extension, roots) = match plugin.format {
        PluginFormat::Vst3 => (
            "vstpreset",
            vst3_preset_folders(|name| std::env::var_os(name)),
        ),
        PluginFormat::Au => ("aupreset", au_preset_folders(|name| std::env::var_os(name))),
        _ => return Vec::new(),
    };
    let (Some(vendor), Some(name)) = (folder_name(&plugin.vendor), folder_name(&plugin.name))
    else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for root in roots {
        let folder = root.join(vendor).join(name);
        collect(&folder, &folder, extension, 0, &mut found);
    }
    found.sort_by(|first, second| {
        (first.category.as_str(), first.name.as_str())
            .cmp(&(second.category.as_str(), second.name.as_str()))
    });
    found
}

/// `text` as one folder name, or `None` when it would name another place.
fn folder_name(text: &str) -> Option<&str> {
    let mut components = Path::new(text).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) if !text.contains(['/', '\\']) => Some(text),
        _ => None,
    }
}

fn collect(root: &Path, dir: &Path, extension: &str, depth: usize, found: &mut Vec<PluginPreset>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if depth < MAX_DEPTH {
                collect(root, &path, extension, depth + 1, found);
            }
            continue;
        }
        if !path
            .extension()
            .is_some_and(|found| found.eq_ignore_ascii_case(extension))
        {
            continue;
        }
        let Some(name) = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
        else {
            continue;
        };
        let category = path
            .parent()
            .and_then(|parent| parent.strip_prefix(root).ok())
            .map(|relative| relative.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        found.push(PluginPreset {
            name,
            category,
            creator: String::new(),
            factory: false,
            preset: PresetRef::File { path },
        });
    }
}

/// Steinberg's preset locations for this OS: the user's, then everyone's.
///
/// - macOS: `~/Library/Audio/Presets`, `/Library/Audio/Presets`
/// - Windows: `Documents\VST3 Presets`, `%APPDATA%\VST3 Presets`, `%PROGRAMDATA%\VST3 Presets`
/// - Linux: `~/.vst3/presets`, `/usr/share/vst3/presets`, `/usr/local/share/vst3/presets`
fn vst3_preset_folders(var: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let mut folders = Vec::new();
    if cfg!(target_os = "macos") {
        folders.extend(var("HOME").map(|home| PathBuf::from(home).join("Library/Audio/Presets")));
        folders.push(PathBuf::from("/Library/Audio/Presets"));
    } else if cfg!(windows) {
        folders.extend(
            var("USERPROFILE")
                .map(|home| PathBuf::from(home).join("Documents").join("VST3 Presets")),
        );
        folders.extend(var("APPDATA").map(|data| PathBuf::from(data).join("VST3 Presets")));
        folders.extend(var("PROGRAMDATA").map(|data| PathBuf::from(data).join("VST3 Presets")));
    } else {
        folders.extend(var("HOME").map(|home| PathBuf::from(home).join(".vst3/presets")));
        folders.push(PathBuf::from("/usr/share/vst3/presets"));
        folders.push(PathBuf::from("/usr/local/share/vst3/presets"));
    }
    folders
}

/// Apple's preset locations (macOS only): the user's, then everyone's.
fn au_preset_folders(var: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    if !cfg!(target_os = "macos") {
        return Vec::new();
    }
    let mut folders = Vec::new();
    folders.extend(var("HOME").map(|home| PathBuf::from(home).join("Library/Audio/Presets")));
    folders.push(PathBuf::from("/Library/Audio/Presets"));
    folders
}

#[cfg(test)]
mod tests {
    use super::*;

    fn description(format: PluginFormat, vendor: &str, name: &str) -> PluginDescription {
        PluginDescription {
            format,
            id: "id".into(),
            name: name.into(),
            vendor: vendor.into(),
            version: String::new(),
            description: String::new(),
            url: String::new(),
            manual_url: String::new(),
            support_url: String::new(),
            features: Vec::new(),
            path: PathBuf::new(),
            index: 0,
            clap_version: String::new(),
            modified: None,
            ports: None,
        }
    }

    #[test]
    fn a_vendor_or_name_that_leaves_its_folder_finds_nothing() {
        assert_eq!(folder_name("Acme"), Some("Acme"));
        assert_eq!(folder_name("Acme Audio"), Some("Acme Audio"));
        for odd in ["..", ".", "", "a/b", "a\\b", "/etc", "../x"] {
            assert_eq!(folder_name(odd), None, "{odd}");
        }
        let escaping = description(PluginFormat::Vst3, "..", "..");
        assert!(preset_files(&escaping).is_empty());
    }

    #[test]
    fn preset_files_are_listed_with_subfolders_as_categories() {
        let root = std::env::temp_dir().join(format!("nova-presets-{}", std::process::id()));
        let plugin = root.join("Acme").join("Verb");
        std::fs::create_dir_all(plugin.join("Rooms/Small")).unwrap();
        std::fs::write(plugin.join("Init.vstpreset"), b"x").unwrap();
        std::fs::write(plugin.join("Rooms/Hall.VSTPRESET"), b"x").unwrap();
        std::fs::write(plugin.join("Rooms/Small/Booth.vstpreset"), b"x").unwrap();
        std::fs::write(plugin.join("Rooms/notes.txt"), b"x").unwrap();
        let mut found = Vec::new();
        collect(&plugin, &plugin, "vstpreset", 0, &mut found);
        found.sort_by(|a, b| a.name.cmp(&b.name));
        let listed: Vec<_> = found
            .iter()
            .map(|preset| (preset.name.as_str(), preset.category.as_str()))
            .collect();
        assert_eq!(
            listed,
            [("Booth", "Rooms/Small"), ("Hall", "Rooms"), ("Init", "")]
        );
        assert!(
            matches!(&found[0].preset, PresetRef::File { path } if path.ends_with("Booth.vstpreset"))
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_a_regular_file_of_a_presets_size_is_read() {
        let dir = std::env::temp_dir().join(format!("nova-preset-read-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.vstpreset");
        std::fs::write(&file, b"state").unwrap();
        assert_eq!(read_preset_file(&file).unwrap(), b"state");
        assert!(read_preset_file(&dir).is_err(), "a folder");
        assert!(read_preset_file(&dir.join("missing.vstpreset")).is_err());
        let big = dir.join("big.vstpreset");
        let handle = std::fs::File::create(&big).unwrap();
        handle.set_len(MAX_PRESET_FILE + 1).unwrap();
        let refused = read_preset_file(&big).unwrap_err().to_string();
        assert!(refused.contains("bigger than a preset"), "{refused}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_standard_folders_follow_the_os() {
        let home = |name: &str| (name == "HOME").then(|| OsString::from("/home/me"));
        let vst3 = vst3_preset_folders(home);
        if cfg!(target_os = "macos") {
            assert_eq!(vst3[0], PathBuf::from("/home/me/Library/Audio/Presets"));
            assert_eq!(au_preset_folders(home).len(), 2);
        } else if cfg!(target_os = "linux") {
            assert_eq!(vst3[0], PathBuf::from("/home/me/.vst3/presets"));
            assert!(au_preset_folders(home).is_empty());
        }
    }

    #[test]
    fn a_preset_reference_reads_back_from_json() {
        for preset in [
            PresetRef::Clap {
                location: PresetLocation::Plugin,
                load_key: "7".into(),
            },
            PresetRef::Program { index: 3 },
            PresetRef::Factory { number: -1 },
            PresetRef::File {
                path: "/presets/a.vstpreset".into(),
            },
        ] {
            let text = serde_json::to_string(&preset).unwrap();
            assert_eq!(serde_json::from_str::<PresetRef>(&text).unwrap(), preset);
        }
    }
}
