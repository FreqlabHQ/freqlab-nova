//! The hosted plugin's presets in the rack (on the main thread): its own and its preset
//! files, listed once per plugin and loaded only as listed, and the user's, saved as the
//! plugin's state in the rack's data folder.

use std::path::Path;

use nova_plugin_host::{PluginPreset, PresetRef};
use serde_json::{Value, json};

use super::Main;
use crate::slot::Slot;
use crate::user_presets::UserPresets;

/// The presets side of the rack's main-thread state.
pub(crate) struct RackPresets {
    /// The user's presets; `None` without a data folder to keep them in.
    user: Option<UserPresets>,
    /// The hosted plugin's presets, listed the first time they are asked for, with the
    /// identifier of the plugin they belong to.
    listed: Option<(String, Vec<PluginPreset>)>,
    /// The preset loaded last, until the plugin changes.
    current: Option<String>,
}

impl RackPresets {
    pub(super) fn new(data: Option<&Path>) -> Self {
        Self {
            user: data.map(|dir| UserPresets::new(dir.join("Presets"))),
            listed: None,
            current: None,
        }
    }

    /// Another plugin (or build) is hosted: its presets are listed afresh.
    pub(super) fn plugin_changed(&mut self) {
        self.listed = None;
        self.current = None;
    }

    /// The preset loaded last, for the strip.
    pub(crate) fn current(&self) -> Option<&str> {
        self.current.as_deref()
    }

    fn user(&self) -> Result<&UserPresets, String> {
        self.user
            .as_ref()
            .ok_or_else(|| "this rack has no folder to keep presets in".to_owned())
    }
}

impl Main {
    /// The hosted plugin's identifier, or why there are no presets.
    fn preset_plugin(&self) -> Result<String, String> {
        self.slot()
            .and_then(Slot::identity)
            .map(|(plugin, _)| plugin.identifier())
            .ok_or_else(|| "no plugin is hosted".to_owned())
    }

    /// The hosted plugin's presets and the user's, and the one loaded last.
    pub(crate) fn preset_list(&mut self) -> Result<Value, String> {
        let plugin = self.preset_plugin()?;
        if self
            .presets
            .listed
            .as_ref()
            .is_none_or(|(of, _)| *of != plugin)
        {
            let listed = self
                .slot_mut()
                .and_then(Slot::plugin_mut)
                .map(|hosted| hosted.presets())
                .unwrap_or_default();
            self.presets.listed = Some((plugin.clone(), listed));
        }
        let own = self
            .presets
            .listed
            .as_ref()
            .map_or(&[][..], |(_, listed)| listed.as_slice());
        let user = self
            .presets
            .user
            .as_ref()
            .map(|user| user.list(&plugin))
            .unwrap_or_default();
        Ok(json!({
            "plugin": own,
            "user": user,
            "current": self.presets.current,
            "canSave": self.presets.user.is_some(),
        }))
    }

    /// Loads one of the hosted plugin's presets, as listed: a file or key the list didn't
    /// give isn't loaded (the editor names it, and an editor's script isn't trusted with
    /// paths).
    pub(crate) fn load_plugin_preset(&mut self, preset: &PresetRef) -> Result<(), String> {
        let plugin = self.preset_plugin()?;
        let name = self
            .presets
            .listed
            .as_ref()
            .filter(|(of, _)| *of == plugin)
            .and_then(|(_, listed)| listed.iter().find(|each| each.preset == *preset))
            .map(|found| found.name.clone())
            .ok_or("that preset isn't one of this plugin's")?;
        let hosted = self
            .slot_mut()
            .and_then(Slot::plugin_mut)
            .ok_or("no plugin is hosted")?;
        hosted
            .load_preset(preset)
            .map_err(|error| error.to_string())?;
        self.presets.current = Some(name);
        Ok(())
    }

    /// Loads the user's preset `name` into the hosted plugin.
    pub(crate) fn load_user_preset(&mut self, name: &str) -> Result<(), String> {
        let plugin = self.preset_plugin()?;
        let state = self
            .presets
            .user()?
            .read(&plugin, name)
            .map_err(|error| format!("{name}: {error}"))?;
        let hosted = self
            .slot_mut()
            .and_then(Slot::plugin_mut)
            .ok_or("no plugin is hosted")?;
        hosted
            .load_state(&state)
            .map_err(|error| error.to_string())?;
        self.presets.current = Some(name.to_owned());
        Ok(())
    }

    /// Saves the hosted plugin's state as the user's preset `name` (replacing one of that
    /// name).
    pub(crate) fn save_user_preset(&mut self, name: &str) -> Result<(), String> {
        let plugin = self.preset_plugin()?;
        let user = self.presets.user()?.clone();
        let state = self.slot_mut().map(Slot::plugin_state).unwrap_or_default();
        if state.is_empty() {
            return Err("the plugin gave no state to save".into());
        }
        user.save(&plugin, name, &state)
            .map_err(|error| format!("{name}: {error}"))?;
        self.presets.current = Some(name.to_owned());
        Ok(())
    }

    /// Deletes the user's preset `name`.
    pub(crate) fn delete_user_preset(&mut self, name: &str) -> Result<(), String> {
        let plugin = self.preset_plugin()?;
        self.presets
            .user()?
            .delete(&plugin, name)
            .map_err(|error| format!("{name}: {error}"))?;
        if self.presets.current.as_deref() == Some(name) {
            self.presets.current = None;
        }
        Ok(())
    }
}
