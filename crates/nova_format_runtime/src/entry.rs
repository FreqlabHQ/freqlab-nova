//! A plugin binary's process-wide state, the same for every format.

use std::sync::OnceLock;

use nova_plugin_api::{EntryContext, PluginEntry};
use parking_lot::Mutex;

/// The plugin entry's lifecycle for one binary: initialised once however many times and
/// in whatever order the host calls the format's entry points, deinitialised when the
/// format says so and no instance is left, with the file logger running while at least
/// one instance lives.
///
/// Each backend keeps one in the static its export macro makes, and adds what only its
/// format has (class tables, factories).
pub struct EntryRuntime {
    entry: &'static dyn PluginEntry,
    /// The format's name in log lines ("vst3").
    format: &'static str,
    state: Mutex<State>,
    log: OnceLock<nova_log::PluginLogRuntime>,
}

struct State {
    initialized: bool,
    /// The format released the module while instances were alive: deinitialise when the
    /// last one goes.
    deinit_deferred: bool,
    instances: u32,
    log_guard: Option<nova_log::PluginLogInstanceGuard>,
}

impl std::fmt::Debug for EntryRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("EntryRuntime");
        debug.field("format", &self.format);
        // A tried lock: formatting must not wait on (or deadlock with) an entry point.
        if let Some(state) = self.state.try_lock() {
            debug
                .field("initialized", &state.initialized)
                .field("deinit_deferred", &state.deinit_deferred)
                .field("instances", &state.instances);
        }
        debug.finish_non_exhaustive()
    }
}

impl EntryRuntime {
    /// The runtime for `entry`, uninitialised; `format` names the backend in log lines
    /// ("vst3"). `const`, for the export macro's static.
    pub const fn new(entry: &'static dyn PluginEntry, format: &'static str) -> Self {
        Self {
            entry,
            format,
            state: Mutex::new(State {
                initialized: false,
                deinit_deferred: false,
                instances: 0,
                log_guard: None,
            }),
            log: OnceLock::new(),
        }
    }

    /// The plugin entry this runtime initialises.
    pub fn entry(&self) -> &'static dyn PluginEntry {
        self.entry
    }

    /// Configures logging and initialises the plugin entry, unless that is already done.
    /// `plugin_path` is the bundle path for formats that are told it. Answers whether the
    /// entry is initialised.
    ///
    /// The entry's `init` runs under the runtime's lock, so that hosts calling a format's
    /// entry points from several threads at once see one initialisation. `init` must not
    /// call back into the format's entry points (the core's contract already keeps it to
    /// process-wide setup).
    pub fn ensure_initialized(&self, plugin_path: Option<&str>) -> bool {
        let mut state = self.state.lock();
        state.deinit_deferred = false;
        if state.initialized {
            return true;
        }
        if let Some(config) = self.entry.log_config() {
            self.log.get_or_init(|| nova_log::configure_plugin(config));
        }
        if let Err(error) = self.entry.init(EntryContext { plugin_path }) {
            log::warn!(
                "{}: the plugin entry failed to initialise: {error}",
                self.format
            );
            return false;
        }
        state.initialized = true;
        true
    }

    /// Deinitialises the plugin entry: now when no instance is alive, otherwise when the
    /// last one is released. For the format's module exit.
    pub fn deinitialize(&self) {
        let mut state = self.state.lock();
        if !state.initialized {
            return;
        }
        if state.instances > 0 {
            state.deinit_deferred = true;
            return;
        }
        state.initialized = false;
        // Outside the lock: the entry's `deinit` is plugin code.
        drop(state);
        self.entry.deinit();
    }

    /// Counts a new instance, starting the file logger at the first.
    pub fn retain_instance(&self) {
        let mut state = self.state.lock();
        state.instances += 1;
        if state.instances == 1
            && let Some(log) = self.log.get()
        {
            state.log_guard = Some(log.retain_instance());
        }
    }

    /// Counts an instance gone, stopping the file logger at the last and running a
    /// deinitialisation the format asked for while instances were alive.
    pub fn release_instance(&self) {
        let mut state = self.state.lock();
        state.instances = state.instances.saturating_sub(1);
        if state.instances > 0 {
            return;
        }
        state.log_guard = None;
        if state.deinit_deferred && state.initialized {
            state.deinit_deferred = false;
            state.initialized = false;
            drop(state);
            self.entry.deinit();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use nova_plugin_api::{LogConfig, PluginFactory, PluginResult};

    use super::*;

    #[derive(Default)]
    struct CountingEntry {
        inits: AtomicU32,
        deinits: AtomicU32,
    }

    impl PluginEntry for CountingEntry {
        fn log_config(&'static self) -> Option<&'static LogConfig> {
            None
        }

        fn init(&self, _context: EntryContext<'_>) -> PluginResult<()> {
            self.inits.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        fn deinit(&self) {
            self.deinits.fetch_add(1, Ordering::Relaxed);
        }

        fn plugin_factory(&self) -> Option<&dyn PluginFactory> {
            None
        }
    }

    fn runtime() -> (&'static CountingEntry, &'static EntryRuntime) {
        let entry: &'static CountingEntry = Box::leak(Box::default());
        (entry, Box::leak(Box::new(EntryRuntime::new(entry, "test"))))
    }

    #[test]
    fn the_entry_is_initialised_once_however_often_it_is_asked() {
        let (entry, runtime) = runtime();
        assert!(runtime.ensure_initialized(None));
        assert!(runtime.ensure_initialized(None));
        assert_eq!(entry.inits.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn deinitialising_with_no_instance_runs_at_once_and_allows_a_new_init() {
        let (entry, runtime) = runtime();
        runtime.ensure_initialized(None);
        runtime.deinitialize();
        runtime.deinitialize();
        assert_eq!(entry.deinits.load(Ordering::Relaxed), 1);
        runtime.ensure_initialized(None);
        assert_eq!(entry.inits.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn deinitialising_while_an_instance_lives_waits_for_its_release() {
        let (entry, runtime) = runtime();
        runtime.ensure_initialized(None);
        runtime.retain_instance();
        runtime.retain_instance();
        runtime.deinitialize();
        runtime.release_instance();
        assert_eq!(entry.deinits.load(Ordering::Relaxed), 0);
        runtime.release_instance();
        assert_eq!(entry.deinits.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_new_init_cancels_a_deferred_deinit() {
        let (entry, runtime) = runtime();
        runtime.ensure_initialized(None);
        runtime.retain_instance();
        runtime.deinitialize();
        runtime.ensure_initialized(None);
        runtime.release_instance();
        assert_eq!(entry.deinits.load(Ordering::Relaxed), 0);
    }
}
