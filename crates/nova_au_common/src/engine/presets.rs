//! Factory presets, by number in the plugin's order, offered only when the plugin can load
//! them.

use nova_plugin_api::PresetDescriptor;

use super::Engine;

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
}
