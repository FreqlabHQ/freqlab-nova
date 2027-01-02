//! Presets the user saves from a host: the hosted plugin's state in a file, one folder per
//! plugin. Any plugin in any format and either isolation mode gets them: a format's own
//! preset files need the plugin's help, and a state always loads back.
//!
//! The folder is the plugin's identifier made safe for a file name; a preset's file is its
//! name with `.preset`. A name is checked before it is used, so no name reaches another
//! folder.

use std::io;
use std::path::PathBuf;

/// A preset name longer than this (in characters) is refused.
pub const MAX_PRESET_NAME: usize = 120;

/// The file extension of a saved preset.
const EXTENSION: &str = "preset";

/// The user's presets, under one folder.
#[derive(Debug, Clone)]
pub struct UserPresets {
    root: PathBuf,
}

impl UserPresets {
    /// Presets kept under `root` (made when the first is saved).
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// The names of `plugin`'s presets (its [identifier](nova_plugin_host::PluginDescription::identifier)),
    /// sorted; none when its folder can't be read.
    pub fn list(&self, plugin: &str) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.folder(plugin)) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                if !path.extension().is_some_and(|found| found == EXTENSION) {
                    return None;
                }
                path.file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
            })
            .filter(|name| check_name(name).is_ok())
            .collect();
        names.sort_by_key(|name| name.to_lowercase());
        names
    }

    /// Saves `state` as `plugin`'s preset `name`, replacing one of that name.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::InvalidInput`] for a name [`check_name`] refuses; the file
    /// system's error otherwise.
    pub fn save(&self, plugin: &str, name: &str, state: &[u8]) -> io::Result<()> {
        let path = self.file(plugin, name)?;
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        nova_files::write_atomically(&path, state)
    }

    /// `plugin`'s preset `name`.
    ///
    /// # Errors
    ///
    /// As [`save`](Self::save), and [`io::ErrorKind::InvalidData`] for a file that can't
    /// be read or is bigger than a preset may be
    /// ([`read_preset_file`](nova_plugin_host::read_preset_file)).
    pub fn read(&self, plugin: &str, name: &str) -> io::Result<Vec<u8>> {
        let path = self.file(plugin, name)?;
        nova_plugin_host::read_preset_file(&path)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))
    }

    /// Deletes `plugin`'s preset `name`.
    ///
    /// # Errors
    ///
    /// As [`save`](Self::save).
    pub fn delete(&self, plugin: &str, name: &str) -> io::Result<()> {
        std::fs::remove_file(self.file(plugin, name)?)
    }

    fn folder(&self, plugin: &str) -> PathBuf {
        let safe: String = plugin
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        // The prefix keeps `.` and `..` from naming this folder or the one above; the
        // suffix keeps a trailing dot, which Windows drops from a folder's name.
        self.root.join(format!("plugin-{safe}-"))
    }

    fn file(&self, plugin: &str, name: &str) -> io::Result<PathBuf> {
        check_name(name).map_err(|why| io::Error::new(io::ErrorKind::InvalidInput, why))?;
        Ok(self.folder(plugin).join(format!("{name}.{EXTENSION}")))
    }
}

/// Why `name` can't be a preset's name, if it can't: empty or only spaces, longer than
/// [`MAX_PRESET_NAME`], starting with a dot or a space, or holding a path separator, a
/// colon or a control character.
///
/// # Errors
///
/// What is wrong with the name, for the user.
pub fn check_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("a preset needs a name".into());
    }
    if name.chars().count() > MAX_PRESET_NAME {
        return Err(format!(
            "a preset name has at most {MAX_PRESET_NAME} characters"
        ));
    }
    if name.starts_with(['.', ' ']) || name.ends_with([' ', '.']) {
        return Err("a preset name can't start or end with a dot or a space".into());
    }
    if name.chars().any(|c| {
        matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control()
    }) {
        return Err("a preset name can't hold / \\ : * ? \" < > | or control characters".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_save_list_read_and_delete_per_plugin() {
        let presets = UserPresets::new(crate::testing::scratch("user-presets"));
        assert!(presets.list("clap:com.acme.verb").is_empty());
        presets
            .save("clap:com.acme.verb", "Big Hall", b"hall")
            .unwrap();
        presets
            .save("clap:com.acme.verb", "booth", b"booth")
            .unwrap();
        presets.save("vst3:ABCD", "Big Hall", b"other").unwrap();
        assert_eq!(presets.list("clap:com.acme.verb"), ["Big Hall", "booth"]);
        assert_eq!(
            presets.read("clap:com.acme.verb", "Big Hall").unwrap(),
            b"hall"
        );
        assert_eq!(presets.read("vst3:ABCD", "Big Hall").unwrap(), b"other");
        presets
            .save("clap:com.acme.verb", "Big Hall", b"hall 2")
            .unwrap();
        assert_eq!(
            presets.read("clap:com.acme.verb", "Big Hall").unwrap(),
            b"hall 2"
        );
        presets.delete("clap:com.acme.verb", "booth").unwrap();
        assert_eq!(presets.list("clap:com.acme.verb"), ["Big Hall"]);
    }

    #[test]
    fn a_name_that_could_leave_its_folder_is_refused() {
        let presets = UserPresets::new(crate::testing::scratch("user-preset-names"));
        for bad in [
            "",
            "  ",
            "../up",
            "a/b",
            "a\\b",
            ".hidden",
            "C:x",
            "tab\there",
            "end.",
        ] {
            assert!(check_name(bad).is_err(), "{bad:?}");
            assert!(presets.save("clap:x", bad, b"s").is_err(), "{bad:?}");
        }
        assert!(check_name(&"x".repeat(MAX_PRESET_NAME + 1)).is_err());
        assert!(check_name("Lead – bright (v2)").is_ok());
        // Odd identifiers stay inside the root.
        presets.save("..", "ok", b"s").unwrap();
        presets.save("a/../../b", "ok", b"s").unwrap();
        assert_eq!(presets.list(".."), ["ok"]);
        assert!(presets.folder("a/../../b").starts_with(&presets.root));
    }
}
