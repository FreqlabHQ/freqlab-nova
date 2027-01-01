//! The hosted plugin's presets in the rack (on the main thread): its own and its preset
//! files, listed once per plugin and loaded only as listed, and the user's, saved as the
//! plugin's state in the rack's data folder.

use std::path::Path;

use nova_plugin_host::{PluginPreset, PresetRef};
use serde_json::{Value, json};

use super::{Main, NO_SLOT};
use crate::slot::Slot;
use crate::slot_graph::SlotId;
use crate::user_presets::UserPresets;

/// A slot's presets in the rack: its plugin's, listed, and the user's.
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
    /// Slot `id`'s plugin's identifier, or why there are no presets.
    fn preset_plugin(&self, id: SlotId) -> Result<String, String> {
        self.graph
            .slot(id)
            .and_then(Slot::identity)
            .map(|(plugin, _)| plugin.identifier())
            .ok_or_else(|| "no plugin is hosted".to_owned())
    }

    fn presets_mut(&mut self, id: SlotId) -> Result<&mut RackPresets, String> {
        self.slots
            .get_mut(&id)
            .map(|slot| &mut slot.presets)
            .ok_or_else(|| NO_SLOT.to_owned())
    }

    /// Slot `id`'s plugin's presets and the user's, and the one loaded last.
    pub(crate) fn preset_list(&mut self, id: SlotId) -> Result<Value, String> {
        let plugin = self.preset_plugin(id)?;
        let (Some(slot), Some(rack_slot)) = (self.graph.slot_mut(id), self.slots.get_mut(&id))
        else {
            return Err(NO_SLOT.to_owned());
        };
        let presets = &mut rack_slot.presets;
        if presets.listed.as_ref().is_none_or(|(of, _)| *of != plugin) {
            let listed = slot
                .plugin_mut()
                .map(|hosted| hosted.presets())
                .unwrap_or_default();
            presets.listed = Some((plugin.clone(), listed));
        }
        let own = presets
            .listed
            .as_ref()
            .map_or(&[][..], |(_, listed)| listed.as_slice());
        let user = presets
            .user
            .as_ref()
            .map(|user| user.list(&plugin))
            .unwrap_or_default();
        Ok(json!({
            "plugin": own,
            "user": user,
            "current": presets.current,
            "canSave": presets.user.is_some(),
        }))
    }

    /// Loads one of slot `id`'s plugin's presets, as listed: a file or key the list didn't
    /// give isn't loaded (the editor names it, and an editor's script isn't trusted with
    /// paths).
    pub(crate) fn load_plugin_preset(
        &mut self,
        id: SlotId,
        preset: &PresetRef,
    ) -> Result<(), String> {
        let plugin = self.preset_plugin(id)?;
        let name = self
            .presets_mut(id)?
            .listed
            .as_ref()
            .filter(|(of, _)| *of == plugin)
            .and_then(|(_, listed)| listed.iter().find(|each| each.preset == *preset))
            .map(|found| found.name.clone())
            .ok_or("that preset isn't one of this plugin's")?;
        let hosted = self
            .graph
            .slot_mut(id)
            .and_then(Slot::plugin_mut)
            .ok_or("no plugin is hosted")?;
        hosted
            .load_preset(preset)
            .map_err(|error| error.to_string())?;
        self.presets_mut(id)?.current = Some(name);
        Ok(())
    }

    /// Loads the user's preset `name` into slot `id`'s plugin.
    pub(crate) fn load_user_preset(&mut self, id: SlotId, name: &str) -> Result<(), String> {
        let plugin = self.preset_plugin(id)?;
        let state = self
            .presets_mut(id)?
            .user()?
            .read(&plugin, name)
            .map_err(|error| format!("{name}: {error}"))?;
        let hosted = self
            .graph
            .slot_mut(id)
            .and_then(Slot::plugin_mut)
            .ok_or("no plugin is hosted")?;
        hosted
            .load_state(&state)
            .map_err(|error| error.to_string())?;
        self.presets_mut(id)?.current = Some(name.to_owned());
        Ok(())
    }

    /// Saves slot `id`'s plugin's state as the user's preset `name` (replacing one of that
    /// name).
    pub(crate) fn save_user_preset(&mut self, id: SlotId, name: &str) -> Result<(), String> {
        let plugin = self.preset_plugin(id)?;
        let user = self.presets_mut(id)?.user()?.clone();
        let state = self
            .graph
            .slot_mut(id)
            .map(Slot::plugin_state)
            .unwrap_or_default();
        if state.is_empty() {
            return Err("the plugin gave no state to save".into());
        }
        user.save(&plugin, name, &state)
            .map_err(|error| format!("{name}: {error}"))?;
        self.presets_mut(id)?.current = Some(name.to_owned());
        Ok(())
    }

    /// Deletes the user's preset `name` of slot `id`'s plugin.
    pub(crate) fn delete_user_preset(&mut self, id: SlotId, name: &str) -> Result<(), String> {
        let plugin = self.preset_plugin(id)?;
        let presets = self.presets_mut(id)?;
        presets
            .user()?
            .delete(&plugin, name)
            .map_err(|error| format!("{name}: {error}"))?;
        if presets.current.as_deref() == Some(name) {
            presets.current = None;
        }
        Ok(())
    }
}
