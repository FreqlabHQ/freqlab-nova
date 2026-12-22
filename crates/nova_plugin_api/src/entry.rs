use crate::{PluginFactory, PluginResult};
pub use nova_log::{LogConfig, LogOutput};

/// What a backend knows when it initialises the entry.
#[derive(Debug)]
pub struct EntryContext<'a> {
    /// The path of the plugin's bundle or binary as the host loaded it; `None` when the
    /// format doesn't say.
    pub plugin_path: Option<&'a str>,
}

/// The plugin binary's entry: what the format's module entry (CLAP `clap_entry`, VST3
/// `GetPluginFactory`, the AU factory function) hands to the backend.
pub trait PluginEntry: Send + Sync + 'static {
    /// Process-wide logger configuration.
    ///
    /// May run in the host loader's context (a Windows AAX wrapper loading the library).
    /// Return static data only; don't log, read the environment, start threads or touch
    /// the filesystem here.
    ///
    /// The backend opens the log file at the first log write or the first plugin instance.
    /// Return the same configuration every time: entry initialization can repeat and must
    /// not change the logger's destination.
    ///
    /// Plugins must not call `nova_log` configure APIs directly. Binaries that don't enter
    /// through a backend call `nova_log::configure_standalone` and hold the returned
    /// runtime themselves. `[non-realtime]`
    fn log_config(&'static self) -> Option<&'static LogConfig>;

    /// Initializes entry-level state.
    ///
    /// May run while scanning, with no plugin instance, and more than once. clap-wrapper's
    /// Windows AAX calls it under the Windows loader lock, so it must be loader-lock-safe:
    /// don't log, open files, write to stderr, start worker threads, initialize COM or GUI
    /// state, launch external processes or do expensive work here. `[non-realtime]`
    ///
    /// # Errors
    ///
    /// When entry-level state can't be set up. The backend logs it and fails the format's
    /// module entry (CLAP `clap_entry.init` returns false), so the host loads no plugin
    /// from the binary.
    fn init(&self, _context: EntryContext<'_>) -> PluginResult<()> {
        Ok(())
    }

    /// Releases entry-level state.
    ///
    /// The last call before the host may unload the library, so it is where an
    /// implementation waits (with a bound) for threads still running the library's code:
    /// unloading under them crashes the host. It may log when that wait times out. It must
    /// not start work, release thread-affine GUI/COM state, or do per-instance cleanup,
    /// which belongs to the last plugin instance's destruction.
    /// `[non-realtime]`
    fn deinit(&self) {}

    /// Begins one plugin main-thread lifetime, as the host or wrapper designates it.
    ///
    /// Plugin objects may be created concurrently on wrapper control threads, so
    /// synchronize entry-wide attachment state.
    /// `[non-realtime & thread-safe]`
    fn attach_main_thread(&self) {}

    /// Ends one plugin main-thread lifetime, as the host or wrapper designates it.
    ///
    /// Plugin objects may be destroyed concurrently on wrapper control threads, so
    /// synchronize entry-wide attachment state and don't infer native CLAP thread affinity.
    /// `[non-realtime & thread-safe]`
    fn detach_main_thread(&self) {}

    /// The factory that describes and creates the plugins.
    ///
    /// Requested while the descriptor cache is built, and later possibly concurrently by
    /// independent plugin initialization callbacks.
    /// `[non-realtime & thread-safe]`
    fn plugin_factory(&self) -> Option<&dyn PluginFactory>;

    /// Factory presets compiled into the plugin (CLAP preset discovery, the VST3 program
    /// list, AU factory presets). Static data only; may be called while scanning, with no
    /// plugin instance.
    fn presets(&self) -> &'static [crate::PresetDescriptor] {
        &[]
    }

    /// Where the user's preset files live, for hosts that index them (a CLAP preset
    /// discovery `FILE` location, AU user presets). May be called while scanning, with no
    /// plugin instance.
    fn user_presets(&self) -> Option<UserPresetLocation> {
        None
    }

    /// A preset file's name, category and description, or `None` when it
    /// isn't one of this plugin's presets.
    fn preset_file(&self, _path: &str) -> Option<PresetFileInfo> {
        None
    }

    /// The editor's default size, in logical points, before any instance exists; `None`
    /// without an editor. An AUv3 extension shows its view before its first unit is made,
    /// and hosts size their window from it. Static data only.
    fn editor_size(&self, _plugin_id: &str) -> Option<crate::GuiSize> {
        None
    }
}

/// The user preset folder and its file type.
#[derive(Debug, Clone)]
pub struct UserPresetLocation {
    /// The plugin whose presets the folder holds.
    pub plugin_id: String,
    /// Shown by hosts ("User Presets").
    pub name: String,
    /// The folder's absolute path.
    pub path: String,
    /// Without the dot ("novapreset").
    pub extension: String,
}

/// What a host's preset browser shows for one file.
#[derive(Debug, Clone, Default)]
pub struct PresetFileInfo {
    /// The preset's name as the browser lists it.
    pub name: String,
    /// Empty for none.
    pub category: String,
    /// Empty for none.
    pub description: String,
}
