//! Factory presets, by number in the plugin's order, offered only when the plugin can load
//! them, and the plugin's own user presets, which AU hosts know by a negative number.

use std::path::Path;

use nova_plugin_api::{PresetDescriptor, UserPreset};

use super::Engine;

/// The number AU hosts know one of the plugin's user presets by: negative, as user
/// presets' are, the same for the same file whatever else the folder holds, and far from
/// the small numbers hosts give the presets they save themselves.
pub fn user_preset_number(preset: &UserPreset) -> isize {
    // FNV-1a over the file name.
    let name = preset.path.file_name().map(|name| name.as_encoded_bytes());
    let hash = name
        .unwrap_or_default()
        .iter()
        .fold(0x811c_9dc5_u32, |hash, &byte| {
            (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
        });
    -(0x4000_0000 + (hash & 0x3fff_ffff) as isize)
}

/// The user preset of `presets` whose file is called `file`: a bare file name, never a
/// path, as a state dictionary may come from anywhere.
pub fn user_preset_by_file<'a>(presets: &'a [UserPreset], file: &str) -> Option<&'a UserPreset> {
    if Path::new(file).file_name().and_then(|name| name.to_str()) != Some(file) {
        return None;
    }
    presets
        .iter()
        .find(|preset| preset.path.file_name().is_some_and(|name| name == file))
}

impl<R> Engine<R> {
    /// Whether the unit offers factory presets: it has some and can load them.
    pub fn has_factory_presets(&self) -> bool {
        self.caps.preset_load.is_some() && !self.presets.is_empty()
    }

    /// The host picked factory preset `number`: its index and descriptor once the plugin
    /// has loaded it. `None` for a number that names no preset or a load the plugin
    /// refused (logged), after which the host must not be shown it as the present one.
    pub fn load_factory_preset(&self, number: isize) -> Option<(usize, &'static PresetDescriptor)> {
        let loader = self.caps.preset_load.as_ref()?;
        let index = usize::try_from(number).ok()?;
        let preset = *self.presets.get(index)?;
        if let Err(error) = loader.load_preset(None, &preset.load_key.to_string_lossy()) {
            log::warn!("{}: loading preset {number} failed: {error}", self.label);
            return None;
        }
        Some((index, preset))
    }

    /// The factory preset the plugin loaded itself (from its own editor) under `load_key`.
    pub fn factory_preset_index(&self, load_key: &str) -> Option<usize> {
        self.presets
            .iter()
            .position(|preset| preset.load_key.to_bytes() == load_key.as_bytes())
    }

    /// The plugin's own user presets, when it can load presets. `[main-thread]`
    pub fn user_presets(&self) -> Vec<UserPreset> {
        self.caps
            .preset_load
            .as_ref()
            .map(|loader| loader.user_presets())
            .unwrap_or_default()
    }

    /// Loads one of the plugin's user presets; false (logged) when it refused.
    /// `[main-thread]`
    pub fn load_user_preset(&self, preset: &UserPreset) -> bool {
        let Some(loader) = self.caps.preset_load.as_ref() else {
            return false;
        };
        let Some(path) = preset.path.to_str() else {
            log::warn!(
                "{}: {:?} isn't a path the plugin takes",
                self.label,
                preset.path
            );
            return false;
        };
        loader
            .load_preset(Some(path), "")
            .inspect_err(|error| log::warn!("{}: {path} not loaded: {error}", self.label))
            .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preset(file: &str) -> UserPreset {
        UserPreset {
            name: file.trim_end_matches(".novapreset").to_owned(),
            path: Path::new("/Users/me/Library/Audio/Presets/Acme/Gain").join(file),
        }
    }

    #[test]
    fn a_user_preset_keeps_its_negative_number_whatever_else_is_listed() {
        let warm = user_preset_number(&preset("Warm.novapreset"));
        assert!(warm < -0x3fff_ffff);
        assert_eq!(warm, user_preset_number(&preset("Warm.novapreset")));
        assert_ne!(warm, user_preset_number(&preset("Bright.novapreset")));
    }

    #[test]
    fn a_user_preset_is_found_by_its_file_name_only() {
        let presets = [preset("Warm.novapreset"), preset("Bright.novapreset")];
        assert_eq!(
            user_preset_by_file(&presets, "Bright.novapreset").map(|preset| &preset.name[..]),
            Some("Bright")
        );
        assert!(user_preset_by_file(&presets, "Dull.novapreset").is_none());
        assert!(user_preset_by_file(&presets, "../Gain/Warm.novapreset").is_none());
        assert!(user_preset_by_file(&presets, "/Users/me/Warm.novapreset").is_none());
        assert!(user_preset_by_file(&presets, "").is_none());
    }
}
