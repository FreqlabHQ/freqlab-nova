//! `[resources]`: the files a plugin ships besides its code.
//!
//! ```toml
//! [resources]
//! bundled = "resources"  # its contents go into every plugin it builds
//! shared = "content"     # installed once, for every format, by the installer
//! ```
//!
//! Both are folders next to `plugin.toml` (`src-plugin/`), given relative to it. In a crate
//! that builds several plugins (`[bundle]`) the section goes in the crate's own
//! `plugin.toml`: the plugins share one library, so they share its files.
//!
//! - `bundled`: what is in the folder is copied into each built plugin's resource folder,
//!   `Contents/Resources/Bundled` in a bundle (every macOS format, and the VST3 and AAX
//!   everywhere) or a `<Name> Resources` folder beside a plugin that is one file (the CLAP and the
//!   standalone app on Windows and Linux). For files the plugin needs as files (a font, a
//!   model a library opens by path); small data reads best from `include_bytes!`.
//! - `shared`: one folder for every format, which the installer places in the system's
//!   shared data folder under `<vendor>/<name>`: sample libraries and other large content
//!   that shouldn't be copied into each format.

use std::path::{Component, Path};

use serde::Deserialize;

use crate::{Result, invalid};

/// `[resources]`: the folders of files the plugin ships.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourcesSection {
    /// `bundled`: a folder whose contents are copied into each built plugin's resource
    /// folder.
    #[serde(default)]
    pub bundled: Option<String>,
    /// `shared`: a folder the installer places in the system's shared data folder, under
    /// `<vendor>/<name>`.
    #[serde(default)]
    pub shared: Option<String>,
}

impl ResourcesSection {
    /// Whether the section names no folder.
    pub fn is_empty(&self) -> bool {
        self.bundled.is_none() && self.shared.is_none()
    }

    /// Each folder is a relative path inside the plugin's folder.
    pub(crate) fn validate(&self) -> Result<()> {
        for (key, folder) in [
            ("resources.bundled", &self.bundled),
            ("resources.shared", &self.shared),
        ] {
            if let Some(folder) = folder {
                check_folder(key, folder)?;
            }
        }
        Ok(())
    }
}

/// A folder relative to plugin.toml that stays inside its folder: not empty, not absolute,
/// no `..`.
fn check_folder(key: &str, folder: &str) -> Result<()> {
    let path = Path::new(folder);
    if folder.trim().is_empty() {
        return Err(invalid(key, "must name a folder next to plugin.toml"));
    }
    // `\` separates on Windows only: refuse it everywhere, so one manifest reads the same.
    if folder.contains('\\') {
        return Err(invalid(
            key,
            format_args!("{folder:?}: separate folders with /"),
        ));
    }
    let inside = path
        .components()
        .all(|component| matches!(component, Component::Normal(_) | Component::CurDir));
    if !inside {
        return Err(invalid(
            key,
            format_args!(
                "{folder:?} must be a folder inside plugin.toml's folder, written relative to it"
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(bundled: &str) -> ResourcesSection {
        ResourcesSection {
            bundled: Some(bundled.into()),
            shared: None,
        }
    }

    #[test]
    fn folders_inside_the_plugins_folder_pass() {
        for folder in ["resources", "assets/ir", "./content"] {
            assert!(section(folder).validate().is_ok(), "{folder}");
        }
        assert!(ResourcesSection::default().validate().is_ok());
        assert!(ResourcesSection::default().is_empty());
    }

    #[test]
    fn folders_outside_it_are_refused() {
        for folder in ["", " ", "../shared", "a/../../b", "/abs", "assets\\ir"] {
            let error = section(folder).validate().unwrap_err().to_string();
            assert!(error.contains("resources.bundled"), "{folder}: {error}");
        }
    }
}
