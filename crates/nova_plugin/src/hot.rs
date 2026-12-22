//! DSP hot reload for debug builds.
//!
//! A debug plugin watches its own library in cargo's target directory
//! (`target/debug/lib<crate>.dylib`). When cargo rebuilds it (`nova dev --hot`, or any
//! `cargo build`), the plugin loads a copy and asks the host to restart it. At the next
//! activation the processor builds its DSP from the new code: parameter values and plugin
//! data are kept, DSP internals start fresh. Only `Dsp` methods called on the DSP value
//! move to the new code (`process`, `reset`, `message`, ...); `prepare_data`, `run_task`
//! and `migrate_state` stay as the DAW loaded them.
//!
//! The new library must match the loaded one: same plugin.toml, params.lock and Nova. A
//! fingerprint of those, plus the sizes of the types crossing between the two, is
//! compared before anything is called; a mismatch is logged and the reload skipped (restart
//! the DAW). Libraries are never unloaded. Release builds contain none of this: only
//! [`DspSlot`], which is then the plugin's `Dsp` and nothing else.

use crate::data::Data;
#[cfg(not(target_family = "wasm"))]
use crate::plugin_dsp::Tail;
use crate::plugin_dsp::{Block, Dsp, Message};

/// The `Dsp` methods called on the DSP value, listed once: the processor's [`DspSlot`]
/// and (debug builds) the reloaded library's side are generated from this list, so a new
/// method is one line here. `$S` is the DSP's sample type as the caller names it.
/// Mutating methods run on the audio thread; a reloaded library runs them under its own
/// allocation guard. The methods marked `not(wasm)` are the ones only a host calls: the
/// web build runs the DSP through the offline runner, which has no host to stop it,
/// switch MIDI-CI profiles or ask for its tail and voices.
macro_rules! dsp_methods {
    ($callback:ident, $S:ty) => {
        $callback! {
            mutating {
                /// [`Dsp::process`] on the DSP inside.
                fn process(block: &mut Block<'_, $S>);
                /// [`Dsp::message`]: a message from the editor.
                fn message(message: Message);
                /// [`Dsp::reset`]: clear the processing state.
                fn reset();
                /// [`Dsp::param_changed`] with the plain value.
                fn param_changed(index: usize, value: f32);
                /// [`Dsp::state_loaded`] with every plain value after a state load.
                fn state_loaded(params: &[f32]);
                /// [`Dsp::receive_data`]: prepared data in, the replaced data back out to drop.
                fn receive_data(data: Data) -> Option<Data>;
                /// [`Dsp::message_bytes`]: a byte message from the editor.
                fn message_bytes(tag: u32, data: &[u8], reply: &mut crate::Reply<'_>);
                /// The plugin's `MidiCiHandler::profile_changed`; nothing without [`Dsp::MIDI_CI`].
                #[cfg(not(target_family = "wasm"))]
                fn midi_ci_profile(profile: crate::midi::ci::Profile, enabled: bool);
                /// [`Dsp::stop_processing`]: the host stopped calling `process`.
                #[cfg(not(target_family = "wasm"))]
                fn stop_processing();
            }
            reading {
                /// [`Dsp::latency`], in samples.
                fn latency() -> u32;
                /// [`Dsp::voice_count`]: the voice limit right now, `None` for plugin.toml's.
                #[cfg(not(target_family = "wasm"))]
                fn voice_count() -> Option<u32>;
                /// [`Dsp::tail`]: how long it sounds after its input goes silent.
                #[cfg(not(target_family = "wasm"))]
                fn tail() -> Tail;
            }
        }
    };
}

/// `MidiCiHandler::profile_changed` as a method every `Dsp` has (a no-op without
/// [`Dsp::MIDI_CI`]), so the profile call rides the method list above like the others.
#[cfg(not(target_family = "wasm"))]
pub(crate) trait ProfileChanged {
    fn midi_ci_profile(&mut self, profile: crate::midi::ci::Profile, enabled: bool);
}

#[cfg(not(target_family = "wasm"))]
impl<D: Dsp> ProfileChanged for D {
    #[inline]
    fn midi_ci_profile(&mut self, profile: crate::midi::ci::Profile, enabled: bool) {
        if let Some(support) = D::MIDI_CI {
            (support.profile_changed)(self, profile, enabled);
        }
    }
}

/// The processor's DSP: the one the DAW loaded, or (debug builds) one from a reloaded
/// library. Release builds and the web build have only the first, so every call below is
/// a direct, inlinable call into the plugin's `Dsp`.
pub(crate) enum DspSlot<D: Dsp> {
    Static(D),
    #[cfg(all(debug_assertions, not(target_family = "wasm")))]
    Hot(Box<dyn reload::ErasedDsp<D::Sample>>),
}

macro_rules! slot_methods {
    (
        mutating { $($(#[$attr:meta])* fn $name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?;)* }
        reading { $($(#[$get_attr:meta])* fn $get:ident() -> $got:ty;)* }
    ) => {
        $(
            $(#[$attr])*
            #[inline]
            pub(crate) fn $name(&mut self $(, $arg: $ty)*) $(-> $ret)? {
                match self {
                    Self::Static(dsp) => dsp.$name($($arg),*),
                    #[cfg(all(debug_assertions, not(target_family = "wasm")))]
                    Self::Hot(dsp) => dsp.$name($($arg),*),
                }
            }
        )*
        $(
            $(#[$get_attr])*
            #[inline]
            pub(crate) fn $get(&self) -> $got {
                match self {
                    Self::Static(dsp) => dsp.$get(),
                    #[cfg(all(debug_assertions, not(target_family = "wasm")))]
                    Self::Hot(dsp) => dsp.$get(),
                }
            }
        )*
    };
}

impl<D: Dsp> DspSlot<D> {
    dsp_methods!(slot_methods, D::Sample);

    /// The plugin's own DSP value, for callers that built the slot from one (the
    /// offline and web runners, tests).
    ///
    /// # Panics
    ///
    /// When the DSP came from a reloaded library, which hides its type.
    pub(crate) fn as_static(&self) -> &D {
        match self {
            Self::Static(dsp) => dsp,
            #[cfg(all(debug_assertions, not(target_family = "wasm")))]
            Self::Hot(_) => panic!("the DSP came from a reloaded library"),
        }
    }

    /// As [`as_static`](Self::as_static), mutable.
    pub(crate) fn as_static_mut(&mut self) -> &mut D {
        match self {
            Self::Static(dsp) => dsp,
            #[cfg(all(debug_assertions, not(target_family = "wasm")))]
            Self::Hot(_) => panic!("the DSP came from a reloaded library"),
        }
    }

    /// Allocations a reloaded DSP made on the audio thread since the last call, with the
    /// size of the latest (`NOVA_ALLOC_CHECK=report`). The reloaded library counts its
    /// own, apart from this library's `nova_alloc_check::take_violations`.
    #[cfg(all(debug_assertions, not(target_family = "wasm")))]
    pub(crate) fn take_alloc_violations(&mut self) -> Option<(u64, usize)> {
        match self {
            Self::Static(_) => None,
            Self::Hot(dsp) => dsp.take_alloc_violations(),
        }
    }

    /// The DSP for a new processor: from the reloaded library when there is one.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn create(context: &crate::DspContext, params: &[f32]) -> Self {
        #[cfg(all(debug_assertions, not(target_family = "wasm")))]
        if let Some(factory) = reload::factory::<D::Sample>() {
            return Self::Hot(factory(context, params));
        }
        Self::Static(D::new(context, params))
    }
}

#[cfg(all(debug_assertions, not(target_family = "wasm")))]
pub use reload::{ErasedDsp, Guarded, HotConfig, fingerprint};
#[cfg(all(debug_assertions, not(target_family = "wasm")))]
pub(crate) use reload::{register, reloads};

#[cfg(all(debug_assertions, not(target_family = "wasm")))]
mod reload {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, OnceLock, Weak};
    use std::time::{Duration, SystemTime};

    use parking_lot::Mutex;

    use super::ProfileChanged as _;
    use crate::Sample;
    use crate::data::Data;
    use crate::plugin_dsp::{Block, Dsp, DspContext, Message, Tail};
    use crate::shared::Shared;

    macro_rules! erased_trait {
        (
            mutating { $($(#[$attr:meta])* fn $name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?;)* }
            reading { $($(#[$get_attr:meta])* fn $get:ident() -> $got:ty;)* }
        ) => {
            /// The object-safe part of [`Dsp`]: what a reloaded library provides.
            pub trait ErasedDsp<S: Sample>: Send {
                $($(#[$attr])* fn $name(&mut self $(, $arg: $ty)*) $(-> $ret)?;)*
                $($(#[$get_attr])* fn $get(&self) -> $got;)*
                /// Allocations the calls above made since the last call, and the size of
                /// the latest, as the reloaded library's own checker counted them.
                fn take_alloc_violations(&mut self) -> Option<(u64, usize)>;
            }
        };
    }
    dsp_methods!(erased_trait, S);

    /// A reloaded DSP under the allocation guard. Built inside the reloaded library, so
    /// the guard is that library's own copy of the checker: its global allocator counts
    /// against its own counters, which the host's guard around `process` can't see.
    pub struct Guarded<D: Dsp>(D);

    impl<D: Dsp> Guarded<D> {
        /// Wraps `dsp`. The reloaded library's checker starts in its default mode, so it
        /// reads `NOVA_ALLOC_CHECK` here as the loaded library did at plugin load.
        pub fn new(dsp: D) -> Self {
            nova_alloc_check::init_from_env();
            Self(dsp)
        }
    }

    impl<D: Dsp> std::fmt::Debug for Guarded<D> {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Guarded(..)")
        }
    }

    macro_rules! guarded_impl {
        (
            mutating { $($(#[$attr:meta])* fn $name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?;)* }
            reading { $($(#[$get_attr:meta])* fn $get:ident() -> $got:ty;)* }
        ) => {
            impl<D: Dsp> ErasedDsp<D::Sample> for Guarded<D> {
                $(
                    $(#[$attr])*
                    fn $name(&mut self $(, $arg: $ty)*) $(-> $ret)? {
                        nova_alloc_check::assert_no_alloc(|| self.0.$name($($arg),*))
                    }
                )*
                $(
                    $(#[$get_attr])*
                    fn $get(&self) -> $got {
                        self.0.$get()
                    }
                )*
                fn take_alloc_violations(&mut self) -> Option<(u64, usize)> {
                    nova_alloc_check::take_violations()
                }
            }
        };
    }
    dsp_methods!(guarded_impl, D::Sample);

    /// Builds a DSP from a reloaded library.
    pub(crate) type HotFactory<S> = fn(&DspContext, &[f32]) -> Box<dyn ErasedDsp<S>>;

    /// Where a debug plugin finds its own library, from `export_plugin!`.
    #[derive(Debug, Clone, Copy)]
    pub struct HotConfig {
        /// cargo's profile directory (`target/debug`).
        pub profile_dir: &'static str,
        /// The plugin crate's name, which names its library file.
        pub crate_name: &'static str,
        /// Hash of plugin.toml and params.lock, from the build script.
        pub fingerprint: &'static str,
    }

    /// What both sides must agree on before a reloaded DSP is used: the plugin's
    /// declaration, Nova's version, the sample type and the sizes of the types that cross
    /// between the two libraries.
    pub fn fingerprint<S: Sample>(config_fingerprint: &str) -> u64 {
        let mut hash = nova_params::fnv1a_64(config_fingerprint.as_bytes());
        let mut feed = |bytes: &[u8]| hash = nova_params::fnv1a_64_extend(hash, bytes);
        feed(env!("CARGO_PKG_VERSION").as_bytes());
        for size in [
            size_of::<S>(),
            size_of::<Block<'static, S>>(),
            size_of::<DspContext>(),
            size_of::<Message>(),
            size_of::<Tail>(),
            size_of::<Data>(),
            size_of::<crate::plugin_dsp::BlockOutput>(),
            size_of::<crate::Reply<'static>>(),
        ] {
            feed(&size.to_le_bytes());
        }
        hash
    }

    const POLL: Duration = Duration::from_secs(1);

    #[derive(Default)]
    struct State {
        /// A `HotFactory<S>` for the plugin's sample type (one DSP type per library).
        factory: Option<Box<dyn std::any::Any + Send>>,
        instances: Vec<Weak<Shared>>,
        watching: bool,
        reloads: u32,
    }

    fn state() -> &'static Mutex<State> {
        static STATE: OnceLock<Mutex<State>> = OnceLock::new();
        STATE.get_or_init(Mutex::default)
    }

    pub(crate) fn factory<S: Sample>() -> Option<HotFactory<S>> {
        let state = state().lock();
        state
            .factory
            .as_ref()?
            .downcast_ref::<HotFactory<S>>()
            .copied()
    }

    /// Adds an instance to restart on reload; starts the watcher with the first one.
    /// Opt out with `NOVA_HOT_RELOAD=0`.
    pub(crate) fn register<S: Sample>(shared: &Arc<Shared>, config: &'static HotConfig) {
        if std::env::var("NOVA_HOT_RELOAD").is_ok_and(|value| value == "0") {
            return;
        }
        let mut state = state().lock();
        state.instances.retain(|weak| weak.strong_count() > 0);
        if !state
            .instances
            .iter()
            .any(|weak| weak.as_ptr() == Arc::as_ptr(shared))
        {
            state.instances.push(Arc::downgrade(shared));
        }
        start_watcher(&mut state, || {
            let live = crate::data::LIVE_THREADS.enter();
            std::thread::Builder::new()
                .name("nova-hot-reload".into())
                .spawn(move || {
                    let _live = live;
                    watch::<S>(config);
                })
                .map(drop)
        });
    }

    /// Starts the watcher unless one is running. A failed spawn leaves `watching` false, so
    /// the next instance to register tries again.
    fn start_watcher(state: &mut State, spawn: impl FnOnce() -> std::io::Result<()>) {
        if state.watching {
            return;
        }
        match spawn() {
            Ok(()) => state.watching = true,
            Err(error) => log::warn!("hot reload: could not start the library watcher: {error}"),
        }
    }

    /// How many reloads this process has loaded (tests).
    pub(crate) fn reloads() -> u32 {
        state().lock().reloads
    }

    /// `NOVA_HOT_LIBRARY` when set (tests), else the crate's library in cargo's profile
    /// directory.
    fn library_path(config: &HotConfig) -> PathBuf {
        if let Some(path) = std::env::var_os("NOVA_HOT_LIBRARY").filter(|path| !path.is_empty()) {
            return PathBuf::from(path);
        }
        let file = if cfg!(target_os = "macos") {
            format!("lib{}.dylib", config.crate_name)
        } else if cfg!(windows) {
            format!("{}.dll", config.crate_name)
        } else {
            format!("lib{}.so", config.crate_name)
        };
        Path::new(config.profile_dir).join(file)
    }

    /// What identifies a build of the library: its time and size, and on Unix its inode
    /// (a linker writes a new file; a metadata-preserving copy keeps the time).
    fn modified(path: &Path) -> Option<(SystemTime, u64, u64)> {
        let metadata = std::fs::metadata(path).ok()?;
        #[cfg(unix)]
        let inode = std::os::unix::fs::MetadataExt::ino(&metadata);
        #[cfg(not(unix))]
        let inode = 0;
        Some((metadata.modified().ok()?, metadata.len(), inode))
    }

    fn watch<S: Sample>(config: &'static HotConfig) {
        let path = library_path(config);
        let mut seen = modified(&path);
        log::info!("hot reload: watching {}", path.display());
        loop {
            let unloading = crate::data::LIVE_THREADS.pause(POLL);
            // No instances left, or the library is about to be unloaded: stop, so none
            // of its code runs afterwards (a new instance starts the watcher again).
            {
                let mut state = state().lock();
                state.instances.retain(|weak| weak.strong_count() > 0);
                if unloading || state.instances.is_empty() {
                    state.watching = false;
                    return;
                }
            }
            let current = modified(&path);
            if current.is_none() || current == seen {
                continue;
            }
            // Wait until the linker has finished writing it.
            if crate::data::LIVE_THREADS.pause(POLL) || modified(&path) != current {
                continue;
            }
            seen = current;
            match load::<S>(config, &path) {
                Ok(factory) => restart_all(factory),
                Err(error) => log::warn!("hot reload: {error}"),
            }
        }
    }

    fn load<S: Sample>(config: &HotConfig, path: &Path) -> Result<HotFactory<S>, String> {
        let reload = state().lock().reloads + 1;
        let copy = private_copy(config, path, reload)?;
        // SAFETY: the plugin's own crate, rebuilt by the developer. Never unloaded.
        let library = unsafe { libloading::Library::new(&copy) }
            .map_err(|error| format!("load {}: {error}", copy.display()))?;
        // SAFETY: symbols `export_plugin!` defines, with these exact signatures.
        let (theirs, factory) = unsafe {
            let fingerprint_fn = library
                .get::<fn() -> u64>(b"__nova_hot_fingerprint\0")
                .map_err(|error| format!("{}: {error}", copy.display()))?;
            let factory = library
                .get::<HotFactory<S>>(b"__nova_hot_new\0")
                .map_err(|error| format!("{}: {error}", copy.display()))?;
            (fingerprint_fn(), *factory)
        };
        let ours = fingerprint::<S>(config.fingerprint);
        if theirs != ours {
            // Leave it loaded but unused: dropping a library mid-session is the riskier path.
            std::mem::forget(library);
            return Err(
                "the rebuilt library has a different plugin.toml, params.lock or Nova; restart the DAW to load it"
                    .into(),
            );
        }
        std::mem::forget(library);
        state().lock().reloads = reload;
        log::info!("hot reload: loaded {} (reload {reload})", copy.display());
        Ok(factory)
    }

    /// Copies the library to a fresh, unguessable path in a directory only this user can
    /// enter, inside the project's own target directory, so nothing else can swap the file
    /// between the copy and the load. A fresh path each time also defeats the loader's
    /// cache of images by path.
    fn private_copy(config: &HotConfig, path: &Path, reload: u32) -> Result<PathBuf, String> {
        use std::hash::{BuildHasher, Hasher};
        use std::io::Write as _;

        let dir = Path::new(config.profile_dir).join("nova-hot");
        std::fs::create_dir_all(&dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|error| format!("{}: {error}", dir.display()))?;
        }
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u32(reload);
        hasher.write_u32(std::process::id());
        let extension = path
            .extension()
            .map(|extension| format!(".{}", extension.to_string_lossy()))
            .unwrap_or_default();
        let copy = dir.join(format!(
            "{}-{}-{reload}-{:016x}{extension}",
            config.crate_name,
            std::process::id(),
            hasher.finish()
        ));
        let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
        // create_new refuses an existing file or symlink at the path.
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&copy)
            .map_err(|error| format!("{}: {error}", copy.display()))?;
        file.write_all(&bytes)
            .map_err(|error| format!("{}: {error}", copy.display()))?;
        Ok(copy)
    }

    fn restart_all<S: Sample>(factory: HotFactory<S>) {
        let instances = {
            let mut state = state().lock();
            state.factory = Some(Box::new(factory));
            state.instances.retain(|weak| weak.strong_count() > 0);
            state.instances.clone()
        };
        for instance in instances.iter().filter_map(Weak::upgrade) {
            // The host deactivates and reactivates; activation builds the new DSP.
            instance.host.request_restart();
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{State, start_watcher};

        #[test]
        fn a_failed_watcher_spawn_is_retried_by_the_next_instance() {
            let mut state = State::default();
            start_watcher(&mut state, || Err(std::io::Error::other("no threads")));
            assert!(
                !state.watching,
                "a failed spawn must not mark the watcher as running"
            );

            let mut spawned = 0;
            start_watcher(&mut state, || {
                spawned += 1;
                Ok(())
            });
            assert!(state.watching);
            start_watcher(&mut state, || {
                spawned += 1;
                Ok(())
            });
            assert_eq!(spawned, 1, "a running watcher is not started twice");
        }
    }
}
