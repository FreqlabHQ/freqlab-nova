//! The plugin's own user presets for AU v2 hosts, which list the `.aupreset` files in the
//! unit's folder under `~/Library/Audio/Presets` (`<vendor>/<plugin>`, where the plugin
//! keeps its own presets too). Each of the plugin's presets gets an `.aupreset` beside it
//! that names the preset's file (`class_info::PRESET_FILE_KEY`) instead of holding its
//! state, so it never goes stale; a host that sets it as `ClassInfo` has the plugin load
//! that file. Only `.aupreset` files with that key, for this unit, are ever written over
//! or removed: presets the user saved from a host stay as they are.

use std::path::{Path, PathBuf};

use nova_au_common::class_info::{
    DATA_KEY, MANUFACTURER_KEY, NAME_KEY, PRESET_FILE_KEY, SUBTYPE_KEY, TYPE_KEY, VERSION_KEY,
};
use nova_plugin_api::UserPreset;
use plist::{Dictionary, Value};

use crate::sys::AudioComponentDescription;

const EXTENSION: &str = "aupreset";

/// A four-character code as the dictionary holds it: SInt32.
fn code(value: u32) -> Value {
    Value::Integer(i64::from(value as i32).into())
}

/// The `.aupreset` that stands for the preset `name` in the file `file`.
fn mirror(description: &AudioComponentDescription, name: &str, file: &str) -> Vec<u8> {
    let mut dictionary = Dictionary::new();
    dictionary.insert(VERSION_KEY.into(), code(0));
    dictionary.insert(TYPE_KEY.into(), code(description.componentType));
    dictionary.insert(SUBTYPE_KEY.into(), code(description.componentSubType));
    dictionary.insert(
        MANUFACTURER_KEY.into(),
        code(description.componentManufacturer),
    );
    dictionary.insert(NAME_KEY.into(), Value::String(name.to_owned()));
    dictionary.insert(DATA_KEY.into(), Value::Data(Vec::new()));
    dictionary.insert(PRESET_FILE_KEY.into(), Value::String(file.to_owned()));
    let mut bytes = Vec::new();
    // Writing a dictionary of plain values into memory can't fail.
    let _ = Value::Dictionary(dictionary).to_writer_xml(&mut bytes);
    bytes.push(b'\n');
    bytes
}

/// The preset file the `.aupreset` at `path` stands for, when it is one of these mirrors
/// for this unit.
fn mirrored_file(path: &Path, description: &AudioComponentDescription) -> Option<String> {
    let value = Value::from_file(path).ok()?;
    let dictionary = value.as_dictionary()?;
    let matches = |key: &str, expected: u32| {
        dictionary
            .get(key)
            .and_then(Value::as_signed_integer)
            .is_some_and(|value| value == i64::from(expected as i32))
    };
    if !matches(SUBTYPE_KEY, description.componentSubType)
        || !matches(MANUFACTURER_KEY, description.componentManufacturer)
    {
        return None;
    }
    dictionary
        .get(PRESET_FILE_KEY)
        .and_then(Value::as_string)
        .map(str::to_owned)
}

/// Writes `bytes` to `path` whole or not at all.
fn write_whole(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);
    std::fs::write(&temporary, bytes)?;
    std::fs::rename(&temporary, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })
}

/// Brings the mirrors in `folder` in line with the plugin's `presets`: one for each
/// preset kept there, none for a preset that's gone. Failures are logged and skipped.
pub(crate) fn sync(folder: &Path, presets: &[UserPreset], description: &AudioComponentDescription) {
    let mut mirrors: Vec<(String, PathBuf)> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == EXTENSION)
        })
        .filter_map(|path| Some((mirrored_file(&path, description)?, path)))
        .collect();
    for preset in presets {
        if preset.path.parent() != Some(folder) {
            continue;
        }
        let (Some(file), Some(stem)) = (
            preset.path.file_name().and_then(|name| name.to_str()),
            preset.path.file_stem().and_then(|stem| stem.to_str()),
        ) else {
            continue;
        };
        let target = folder.join(format!("{stem}.{EXTENSION}"));
        let bytes = mirror(description, &preset.name, file);
        let ours = mirrors
            .iter()
            .any(|(mirrored, path)| *path == target && mirrored == file);
        if target.exists() && !ours {
            log::info!(
                "au: {} is the user's own; the preset {file} gets no .aupreset",
                target.display()
            );
            continue;
        }
        if ours && std::fs::read(&target).is_ok_and(|current| current == bytes) {
            continue;
        }
        if let Err(error) = write_whole(&target, &bytes) {
            log::warn!("au: {}: {error}", target.display());
        }
    }
    // A mirror goes with its preset: when the plugin no longer lists it and its file is
    // gone (a list that failed to read leaves every mirror standing).
    mirrors.retain(|(file, _)| {
        !presets.iter().any(|preset| {
            preset
                .path
                .file_name()
                .is_some_and(|name| name == file.as_str())
        }) && !folder.join(file).exists()
    });
    for (_, path) in mirrors {
        if let Err(error) = std::fs::remove_file(&path) {
            log::warn!("au: {}: {error}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn description(subtype: &[u8; 4]) -> AudioComponentDescription {
        AudioComponentDescription {
            componentType: u32::from_be_bytes(*b"aufx"),
            componentSubType: u32::from_be_bytes(*subtype),
            componentManufacturer: u32::from_be_bytes(*b"Frql"),
            componentFlags: 0,
            componentFlagsMask: 0,
        }
    }

    /// A new empty folder for one test.
    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir()
            .join(format!("nova_auv2_user_presets_{}", std::process::id()))
            .join(name);
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn preset(folder: &Path, name: &str) -> UserPreset {
        let path = folder.join(format!("{name}.novapreset"));
        std::fs::write(&path, b"{}").unwrap();
        UserPreset {
            name: name.to_owned(),
            path,
        }
    }

    fn aupresets(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name.ends_with(".aupreset"))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn each_user_preset_gets_an_aupreset_that_names_its_file() {
        let folder = folder("each");
        let gain = description(b"NvGn");
        let presets = [preset(&folder, "Warm"), preset(&folder, "Bright")];
        sync(&folder, &presets, &gain);
        assert_eq!(aupresets(&folder), ["Bright.aupreset", "Warm.aupreset"]);
        let warm = folder.join("Warm.aupreset");
        assert_eq!(
            mirrored_file(&warm, &gain).as_deref(),
            Some("Warm.novapreset")
        );
        assert_eq!(
            mirrored_file(&warm, &description(b"NvSy")),
            None,
            "another unit's"
        );
        let value = Value::from_file(&warm).unwrap();
        let dictionary = value.as_dictionary().unwrap();
        assert_eq!(
            dictionary.get(NAME_KEY).and_then(Value::as_string),
            Some("Warm")
        );
        assert_eq!(
            dictionary.get(DATA_KEY).and_then(Value::as_data),
            Some(&[][..])
        );
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_mirror_goes_with_its_preset_and_the_users_own_stay() {
        let folder = folder("stale");
        let gain = description(b"NvGn");
        let warm = preset(&folder, "Warm");
        let bright = preset(&folder, "Bright");
        // One the user saved from a host, under a name a plugin preset also has.
        std::fs::write(folder.join("Dark.aupreset"), b"not ours").unwrap();
        let dark = preset(&folder, "Dark");
        sync(&folder, &[warm.clone(), bright.clone(), dark], &gain);
        assert_eq!(
            std::fs::read(folder.join("Dark.aupreset")).unwrap(),
            b"not ours"
        );

        std::fs::remove_file(&bright.path).unwrap();
        sync(&folder, std::slice::from_ref(&warm), &gain);
        assert_eq!(aupresets(&folder), ["Dark.aupreset", "Warm.aupreset"]);

        // A list that came back empty while the file is still there removes nothing.
        sync(&folder, &[], &gain);
        assert_eq!(aupresets(&folder), ["Dark.aupreset", "Warm.aupreset"]);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_preset_outside_the_folder_is_left_alone() {
        let folder = folder("outside");
        let elsewhere = self::folder("outside_other");
        sync(
            &folder,
            &[preset(&elsewhere, "Warm")],
            &description(b"NvGn"),
        );
        assert!(aupresets(&folder).is_empty());
        assert!(aupresets(&elsewhere).is_empty());
        std::fs::remove_dir_all(&folder).unwrap();
        std::fs::remove_dir_all(&elsewhere).unwrap();
    }
}
