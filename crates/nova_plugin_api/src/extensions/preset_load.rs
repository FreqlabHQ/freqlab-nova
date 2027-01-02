use std::ffi::CStr;

use crate::PluginResult;

/// A factory preset compiled into the plugin: CLAP preset discovery (a "plugin" location,
/// so `load_key` identifies it), the VST3 program list, AU factory presets.
#[derive(Debug, Clone, Copy)]
pub struct PresetDescriptor {
    /// The plugin this preset belongs to.
    pub plugin_id: &'static CStr,
    /// Stable key passed back to `preset-load`.
    pub load_key: &'static CStr,
    /// The preset's name as hosts list it.
    pub name: &'static CStr,
    /// A feature-style category ("bass", "pad"); empty for none.
    pub category: &'static CStr,
    /// Empty for none.
    pub description: &'static CStr,
    /// Who made it; empty for none.
    pub creator: &'static CStr,
    /// Character tags (`"Warm"`, `"Analog"`): CLAP features beside the category.
    pub tags: &'static [&'static CStr],
}

/// A preset the user saved in the plugin's own preset folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserPreset {
    /// The name hosts list the preset under.
    pub name: String,
    /// Passed back to [`PluginPresetLoadExtension::load_preset`] as the location.
    pub path: std::path::PathBuf,
}

/// Loads a preset the host picked (CLAP preset-load, VST3 program change, AU
/// `PresentPreset`).
pub trait PluginPresetLoadExtension: Send + Sync + 'static {
    /// `location` is `None` for presets inside the plugin. `[main-thread]`
    ///
    /// # Errors
    ///
    /// When no preset matches `location` and `load_key`, or it can't be read. The backend
    /// reports it to the host (CLAP preset-load `on_error`) or logs it, and doesn't tell
    /// the host a preset was loaded.
    fn load_preset(&self, location: Option<&str>, load_key: &str) -> PluginResult<()>;

    /// The user's own presets, after the factory ones in hosts' program lists (VST3); the
    /// host is told when they change ([`HostState::presets_changed`]). `[main-thread]`
    ///
    /// [`HostState::presets_changed`]: crate::HostState::presets_changed
    fn user_presets(&self) -> Vec<UserPreset> {
        Vec::new()
    }

    /// The parameter values a user preset file holds, plain, by parameter ID: for hosts
    /// that list the preset with its values (LV2 presets). Empty when there are none or
    /// the file can't be read. `[main-thread]`
    fn user_preset_values(&self, _path: &std::path::Path) -> Vec<(u32, f64)> {
        Vec::new()
    }

    /// The folder [`user_presets`](Self::user_presets) lists; `None` when the plugin keeps
    /// no user presets. `[main-thread]`
    fn user_preset_folder(&self) -> Option<std::path::PathBuf> {
        None
    }

    /// Saves the plugin's state now as a user preset named `name`, in the file at `path`
    /// (one the user chose, usually in [`user_preset_folder`](Self::user_preset_folder)).
    /// For hosts that keep no preset files of their own: the standalone app. `[main-thread]`
    ///
    /// # Errors
    ///
    /// When the plugin keeps no user presets, or the file can't be written.
    fn save_user_preset(&self, _name: &str, _path: &std::path::Path) -> PluginResult<()> {
        Err(crate::PluginError::Message(
            "the plugin keeps no user presets".into(),
        ))
    }
}
