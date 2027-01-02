//! The Presets menu: the plugin's factory presets (in submenus by category when they have
//! one), the user's presets from the plugin's own folder, and Save Preset As, which saves
//! into that folder so the plugin's editor and every host list it too.

#![cfg_attr(
    target_os = "linux",
    allow(dead_code, reason = "Linux runs without a window, so without menus")
)]

use std::path::{Path, PathBuf};

use nova_plugin_api::PresetDescriptor;

use crate::app::App;
use crate::menu::{MenuAction, MenuEntry, MenuOutcome};

/// The extension of the plugin's preset files.
pub(crate) const PRESET_EXTENSION: &str = "novapreset";

/// Which preset was loaded last, as the Presets menu ticks it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CurrentPreset {
    /// A factory preset, by load key.
    Factory(String),
    /// A user preset file.
    User(PathBuf),
}

/// The factory entries: those without a category first, then a submenu per category in
/// the order they first appear.
fn factory_entries(
    presets: &[PresetDescriptor],
    current: Option<&CurrentPreset>,
) -> Vec<MenuEntry> {
    let item = |preset: &PresetDescriptor| {
        let key = preset.load_key.to_string_lossy().into_owned();
        let checked = current == Some(&CurrentPreset::Factory(key.clone()));
        MenuEntry::item(
            preset.name.to_string_lossy(),
            checked,
            MenuAction::FactoryPreset(key),
        )
    };
    let mut entries: Vec<MenuEntry> = presets
        .iter()
        .filter(|preset| preset.category.is_empty())
        .map(item)
        .collect();
    let mut categories: Vec<&std::ffi::CStr> = Vec::new();
    for preset in presets {
        if !preset.category.is_empty() && !categories.contains(&preset.category) {
            categories.push(preset.category);
        }
    }
    for category in categories {
        entries.push(MenuEntry::Submenu {
            title: category.to_string_lossy().into_owned(),
            entries: presets
                .iter()
                .filter(|preset| preset.category == category)
                .map(item)
                .collect(),
        });
    }
    entries
}

/// The Presets menu for these presets.
pub(crate) fn entries(
    factory: &[PresetDescriptor],
    user: &[nova_plugin_api::UserPreset],
    current: Option<&CurrentPreset>,
    can_save: bool,
) -> Vec<MenuEntry> {
    let mut entries = factory_entries(factory, current);
    if !entries.is_empty() && !user.is_empty() {
        entries.push(MenuEntry::Separator);
    }
    entries.extend(user.iter().map(|preset| {
        let checked = current == Some(&CurrentPreset::User(preset.path.clone()));
        MenuEntry::item(
            preset.name.clone(),
            checked,
            MenuAction::UserPreset(preset.path.clone()),
        )
    }));
    if entries.is_empty() {
        entries.push(MenuEntry::label("No Presets"));
    }
    if can_save {
        entries.push(MenuEntry::Separator);
        entries.push(MenuEntry::item(
            "Save Preset As…",
            false,
            MenuAction::SavePreset,
        ));
    }
    entries
}

/// The name a preset file gets its preset named by: its file name without the extension.
pub(crate) fn preset_name(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| !stem.trim().is_empty())
        .unwrap_or_else(|| "Preset".to_string())
}

impl App {
    /// Whether the plugin has presets to load or takes user presets.
    pub(crate) fn has_presets(&self) -> bool {
        self.preset_load.is_some()
    }

    /// The folder Save Preset As starts in; `None` when the plugin keeps no user presets.
    pub(crate) fn user_preset_folder(&self) -> Option<PathBuf> {
        self.preset_load.as_ref()?.user_preset_folder()
    }

    pub(crate) fn preset_entries(&mut self) -> Vec<MenuEntry> {
        let current = self.current_preset();
        let Some(preset_load) = self.preset_load.as_ref() else {
            return Vec::new();
        };
        entries(
            &self.factory_presets,
            &preset_load.user_presets(),
            current.as_ref(),
            preset_load.user_preset_folder().is_some(),
        )
    }

    /// The preset loaded last: from the app's menu, or the plugin's own browser.
    pub(crate) fn current_preset(&mut self) -> Option<CurrentPreset> {
        if let Some(key) = self.host.take_preset_loaded() {
            self.preset = Some(CurrentPreset::Factory(key));
        }
        self.preset.clone()
    }

    /// Loads a factory preset (`location` `None`) or a user preset file.
    pub(crate) fn load_preset(&mut self, location: Option<&str>, key: &str) -> MenuOutcome {
        let Some(preset_load) = self.preset_load.clone() else {
            return MenuOutcome::Done;
        };
        match preset_load.load_preset(location, key) {
            Ok(()) => {
                self.preset = Some(match location {
                    Some(path) => CurrentPreset::User(PathBuf::from(path)),
                    None => CurrentPreset::Factory(key.to_string()),
                });
                // The preset a plugin announces as it loads is this one.
                let _ = self.host.take_preset_loaded();
                MenuOutcome::Done
            }
            Err(error) => MenuOutcome::Failed("The preset didn't load", error.to_string()),
        }
    }

    /// Saves the plugin's state as a user preset at `path`, named after the file.
    ///
    /// # Errors
    ///
    /// The plugin's error, as text, when it keeps no user presets or the file can't be
    /// written.
    pub(crate) fn save_user_preset(&mut self, path: &Path) -> Result<(), String> {
        let preset_load = self
            .preset_load
            .clone()
            .ok_or("the plugin keeps no presets")?;
        let mut path = path.to_path_buf();
        if path
            .extension()
            .is_none_or(|extension| extension != PRESET_EXTENSION)
        {
            path.set_extension(PRESET_EXTENSION);
        }
        preset_load
            .save_user_preset(&preset_name(&path), &path)
            .map_err(|error| error.to_string())?;
        self.preset = Some(CurrentPreset::User(path));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_plugin_api::UserPreset;

    fn preset(key: &'static std::ffi::CStr, category: &'static std::ffi::CStr) -> PresetDescriptor {
        PresetDescriptor {
            plugin_id: c"test",
            load_key: key,
            name: key,
            category,
            description: c"",
            creator: c"",
            tags: &[],
        }
    }

    #[test]
    fn factory_presets_group_by_category_after_the_uncategorised_then_user_presets() {
        let factory = [
            preset(c"Pad A", c"Pads"),
            preset(c"Init", c""),
            preset(c"Bass A", c"Basses"),
            preset(c"Pad B", c"Pads"),
        ];
        let user = [UserPreset {
            name: "Mine".into(),
            path: PathBuf::from("/presets/Mine.novapreset"),
        }];
        let current = CurrentPreset::Factory("Pad B".into());
        let factory_item = |name: &str, checked| {
            MenuEntry::item(name, checked, MenuAction::FactoryPreset(name.into()))
        };
        assert_eq!(
            entries(&factory, &user, Some(&current), true),
            vec![
                factory_item("Init", false),
                MenuEntry::Submenu {
                    title: "Pads".into(),
                    entries: vec![factory_item("Pad A", false), factory_item("Pad B", true)],
                },
                MenuEntry::Submenu {
                    title: "Basses".into(),
                    entries: vec![factory_item("Bass A", false)],
                },
                MenuEntry::Separator,
                MenuEntry::item(
                    "Mine",
                    false,
                    MenuAction::UserPreset(PathBuf::from("/presets/Mine.novapreset"))
                ),
                MenuEntry::Separator,
                MenuEntry::item("Save Preset As…", false, MenuAction::SavePreset),
            ]
        );
    }

    #[test]
    fn without_presets_the_menu_says_so_and_offers_saving_only_when_the_plugin_can() {
        assert_eq!(
            entries(&[], &[], None, false),
            vec![MenuEntry::label("No Presets")]
        );
        let user = [UserPreset {
            name: "Mine".into(),
            path: PathBuf::from("/p/Mine.novapreset"),
        }];
        let current = CurrentPreset::User(PathBuf::from("/p/Mine.novapreset"));
        assert_eq!(
            entries(&[], &user, Some(&current), false),
            vec![MenuEntry::item(
                "Mine",
                true,
                MenuAction::UserPreset(PathBuf::from("/p/Mine.novapreset"))
            )]
        );
    }

    #[test]
    fn a_preset_is_named_after_its_file() {
        assert_eq!(preset_name(Path::new("/a/Warm Pad.novapreset")), "Warm Pad");
        assert_eq!(preset_name(Path::new("/a/ .novapreset")), "Preset");
    }
}
