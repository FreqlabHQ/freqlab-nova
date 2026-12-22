use std::sync::OnceLock;

use nova_format_runtime::EntryRuntime;
use nova_plugin_api::PluginEntry;
use parking_lot::Mutex;

use crate::factory::PluginRegistrationStorage;

/// A plugin binary's CLAP entry: the shared entry runtime, CLAP's init count, and the
/// factory storage the host's pointers lead into. `export_clap_entry!` makes the one
/// static each binary has.
pub struct EntryRegistration {
    runtime: EntryRuntime,
    storage: OnceLock<PluginRegistrationStorage>,
    /// The CLAP preset discovery factory, built on first request.
    pub(crate) preset_factory: OnceLock<Box<crate::abi::PresetFactoryState>>,
    /// `clap_entry.init` calls not yet matched by `deinit`; hosts may init more than once.
    init_count: Mutex<u32>,
}

impl std::fmt::Debug for EntryRegistration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("EntryRegistration");
        debug
            .field("runtime", &self.runtime)
            .field("factories_built", &self.storage.get().is_some());
        // A tried lock: formatting must not wait on the host's `init` or `deinit`.
        if let Some(count) = self.init_count.try_lock() {
            debug.field("init_count", &*count);
        }
        debug.finish_non_exhaustive()
    }
}

impl EntryRegistration {
    /// The registration for `entry`'s plugins; nothing is built until the host asks.
    pub const fn new(entry: &'static dyn PluginEntry) -> Self {
        Self {
            runtime: EntryRuntime::new(entry, "clap"),
            storage: OnceLock::new(),
            preset_factory: OnceLock::new(),
            init_count: Mutex::new(0),
        }
    }

    pub(crate) fn entry(&self) -> &'static dyn PluginEntry {
        self.runtime.entry()
    }

    /// The entry's init state, logger and live instance count.
    pub(crate) fn runtime(&self) -> &EntryRuntime {
        &self.runtime
    }

    pub(crate) fn storage(&'static self) -> &'static PluginRegistrationStorage {
        self.storage
            .get_or_init(|| PluginRegistrationStorage::new(self))
    }

    /// `clap_entry.init`: initialises the plugin entry at the first of the host's calls and
    /// counts the rest. `plugin_path` is `Err` when the host's path was not UTF-8.
    pub(crate) fn init(&self, plugin_path: Result<Option<&str>, std::str::Utf8Error>) -> bool {
        let mut count = self.init_count.lock();
        if *count == 0 {
            let plugin_path = match plugin_path {
                Ok(plugin_path) => plugin_path,
                Err(error) => {
                    log::warn!("entry.init: plugin path is not UTF-8: {error}");
                    return false;
                }
            };
            if !self.runtime.ensure_initialized(plugin_path) {
                return false;
            }
        }
        *count = count.saturating_add(1);
        true
    }

    /// `clap_entry.deinit`: deinitialises the plugin entry when the last `init` is matched.
    /// A `deinit` with no `init` before it is ignored.
    pub(crate) fn deinit(&self) {
        let mut count = self.init_count.lock();
        if *count == 0 {
            return;
        }
        *count -= 1;
        if *count == 0 {
            drop(count);
            self.runtime.deinitialize();
        }
    }
}
