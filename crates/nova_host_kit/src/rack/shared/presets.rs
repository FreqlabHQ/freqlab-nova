//! The hosted plugin's presets in the rack (on the main thread): its own and its preset
//! files, listed once per plugin and loaded only as listed, and the user's, saved as the
//! plugin's state in the rack's data folder, or through the plugin where it keeps them
//! (an Audio Unit v3's user presets, an LV2's preset bundles).

use std::path::Path;

use nova_plugin_host::{PluginPreset, PresetLocation, PresetRef};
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

/// The name to show for a preset the plugin loaded by itself: as listed (the same key, or
/// for a preset inside the plugin the same name), else its file's name, else its key.
fn loaded_name(
    listed: &[PluginPreset],
    location: &PresetLocation,
    load_key: &str,
) -> Option<String> {
    let same_key = |preset: &&PluginPreset| match &preset.preset {
        PresetRef::Clap {
            location: at,
            load_key: key,
        } => at == location && key == load_key,
        _ => false,
    };
    let same_name = |preset: &&PluginPreset| {
        *location == PresetLocation::Plugin && !load_key.is_empty() && preset.name == load_key
    };
    if let Some(found) = listed
        .iter()
        .find(same_key)
        .or_else(|| listed.iter().find(same_name))
    {
        return Some(found.name.clone());
    }
    match location {
        PresetLocation::File(path) if load_key.is_empty() => path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned()),
        _ => (!load_key.is_empty()).then(|| load_key.to_owned()),
    }
}

impl Main {
    /// Slot `id`'s plugin loaded one of its presets by itself (its own browser): the strip
    /// names it.
    pub(super) fn preset_loaded(&mut self, id: SlotId, location: &PresetLocation, load_key: &str) {
        let plugin = self.preset_plugin(id).ok();
        let Some(presets) = self.slots.get_mut(&id).map(|slot| &mut slot.presets) else {
            return;
        };
        let listed = presets
            .listed
            .as_ref()
            .filter(|(of, _)| Some(of) == plugin.as_ref())
            .map_or(&[][..], |(_, listed)| listed.as_slice());
        presets.current = loaded_name(listed, location, load_key);
    }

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
        let to_plugin = slot
            .plugin()
            .is_some_and(crate::plugin::LoadedPlugin::can_save_presets);
        Ok(json!({
            "plugin": own,
            "user": user,
            "current": presets.current,
            "canSave": presets.user.is_some(),
            "canSaveToPlugin": to_plugin,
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

    /// Saves slot `id`'s plugin's state as its own preset `name` (replacing one of the
    /// user's of that name), where the plugin keeps them; it is listed afresh.
    pub(crate) fn save_plugin_preset(&mut self, id: SlotId, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("a preset needs a name".into());
        }
        let hosted = self
            .graph
            .slot_mut(id)
            .and_then(Slot::plugin_mut)
            .ok_or("no plugin is hosted")?;
        if !hosted.can_save_presets() {
            return Err(format!("{} keeps no presets of its own", hosted.name()));
        }
        let saved = hosted
            .save_preset(name)
            .map_err(|error| format!("{name}: {error}"))?;
        let presets = self.presets_mut(id)?;
        presets.listed = None;
        presets.current = Some(saved.name);
        Ok(())
    }

    /// Deletes one of slot `id`'s plugin's own presets the user saved through it, as
    /// listed: a factory preset, or one the list didn't give, isn't touched.
    pub(crate) fn delete_plugin_preset(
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
            .and_then(|(_, listed)| {
                listed
                    .iter()
                    .find(|each| each.preset == *preset && !each.factory)
            })
            .map(|found| found.name.clone())
            .ok_or("that preset isn't one the user saved in this plugin")?;
        let hosted = self
            .graph
            .slot_mut(id)
            .and_then(Slot::plugin_mut)
            .ok_or("no plugin is hosted")?;
        hosted
            .delete_preset(preset)
            .map_err(|error| format!("{name}: {error}"))?;
        let presets = self.presets_mut(id)?;
        presets.listed = None;
        if presets.current.as_deref() == Some(name.as_str()) {
            presets.current = None;
        }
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn listed(name: &str, preset: PresetRef) -> PluginPreset {
        PluginPreset {
            name: name.into(),
            category: String::new(),
            creator: String::new(),
            factory: true,
            preset,
        }
    }

    #[test]
    fn a_preset_the_plugin_loaded_is_named_as_listed_else_by_its_file_or_key() {
        let file = PathBuf::from("/presets/Warm.clappreset");
        let list = [
            listed(
                "Bright Pad",
                PresetRef::Clap {
                    location: PresetLocation::Plugin,
                    load_key: "7".into(),
                },
            ),
            listed("Init", PresetRef::Factory { number: 0 }),
        ];
        let name = |location: &PresetLocation, key: &str| loaded_name(&list, location, key);
        assert_eq!(
            name(&PresetLocation::Plugin, "7").as_deref(),
            Some("Bright Pad")
        );
        // An Audio Unit names its preset.
        assert_eq!(
            name(&PresetLocation::Plugin, "Init").as_deref(),
            Some("Init")
        );
        let in_file = PresetLocation::File(file);
        assert_eq!(name(&in_file, "").as_deref(), Some("Warm"));
        assert_eq!(name(&in_file, "Lead").as_deref(), Some("Lead"));
        assert_eq!(name(&PresetLocation::Plugin, ""), None);
    }
}
