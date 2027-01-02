//! The plugin's own user presets as AU hosts find them: an `.aupreset` names its preset by
//! file name (`nova-preset`), alike for Nova's AU backend and clap-wrapper's AU build
//! (`com.freqlab.nova.user-preset-file/1`).

use std::path::Path;

use nova_plugin_api::UserPreset;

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
