//! The component's process-wide state: the plugin entry's init, logging, the plugins it
//! offers by AU description, and the live instance count.

use nova_format_runtime::EntryRuntime;
use nova_plugin_api::{PluginDescriptor, PluginFactory, PresetDescriptor};

use crate::sys::AudioComponentDescription;

/// A plugin binary's AU component, wrapping its core entry. `export_au_entry!` makes the one
/// static each binary has.
pub struct AuEntry {
    runtime: EntryRuntime,
}

impl std::fmt::Debug for AuEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuEntry").finish_non_exhaustive()
    }
}

impl AuEntry {
    /// The component for the binary's core `entry`; initialises nothing until a lookup.
    pub const fn new(entry: &'static dyn nova_plugin_api::PluginEntry) -> Self {
        Self {
            runtime: EntryRuntime::new(entry, "au"),
        }
    }

    /// Initialises the plugin entry once, at the first lookup. Neither AU version has a
    /// module unload hook, so the entry stays initialised for the life of the process.
    fn ensure_initialized(&self) -> bool {
        self.runtime.ensure_initialized(None)
    }

    /// The plugin a host asked for, by the AU description it opened.
    pub fn find(&self, description: &AudioComponentDescription) -> Option<usize> {
        if !self.ensure_initialized() {
            return None;
        }
        let factory = self.runtime.entry().plugin_factory()?;
        (0..factory.plugin_count()).find_map(|index| {
            let descriptor = factory.plugin_descriptor(index)?;
            let au = descriptor.auv2?;
            (u32::from_be_bytes(au.plugin_type) == description.componentType
                && u32::from_be_bytes(au.plugin_subtype) == description.componentSubType
                && u32::from_be_bytes(au.manufacturer_code) == description.componentManufacturer)
                .then_some(index as usize)
        })
    }

    /// The entry's plugin factory, or `None` when it has none. Doesn't initialise the entry.
    pub fn plugin_factory(&self) -> Option<&dyn PluginFactory> {
        self.runtime.entry().plugin_factory()
    }

    /// The descriptor of the factory's plugin at `index`, or `None` when out of range or
    /// there is no factory.
    pub fn descriptor(&self, index: usize) -> Option<PluginDescriptor> {
        self.runtime
            .entry()
            .plugin_factory()?
            .plugin_descriptor(u32::try_from(index).ok()?)
    }

    /// The editor's default size for `plugin_id`, before an instance exists.
    pub fn editor_size(&self, plugin_id: &str) -> Option<nova_plugin_api::GuiSize> {
        self.runtime.entry().editor_size(plugin_id)
    }

    /// The folder of `plugin_id`'s own user presets, when it has one.
    pub fn user_preset_folder(&self, plugin_id: &str) -> Option<std::path::PathBuf> {
        self.runtime
            .entry()
            .user_presets()
            .filter(|location| location.plugin_id == plugin_id)
            .map(|location| location.path.into())
    }

    /// The factory presets the entry ships.
    pub fn presets(&self) -> &'static [PresetDescriptor] {
        self.runtime.entry().presets()
    }

    /// Counts one more live unit instance; call as an instance opens.
    pub fn retain_instance(&self) {
        self.runtime.retain_instance();
    }

    /// Counts one fewer live unit instance; once per
    /// [`retain_instance`](Self::retain_instance).
    pub fn release_instance(&self) {
        self.runtime.release_instance();
    }
}
