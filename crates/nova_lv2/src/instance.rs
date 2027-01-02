//! One plugin instance: the core instance, its frozen capabilities, the port map, the
//! processing state, and what its main thread still has to do.
//!
//! Locks:
//! - `core` is held for calls into the core instance. A call that arrives while the core
//!   is in use further up the same stack is refused before it has taken anything
//!   ([`Instance::with_core`]).
//! - `proc` guards the processor. `run` only ever `try_lock`s it and outputs silence when
//!   it loses; activation, deactivation and the restart emulation hold it while the
//!   processor is exchanged.
//! - `timers` and `fds` are held only to copy in or out, never across a call into the
//!   plugin.

use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_void};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use nova_format_runtime::{FaultLatch, lock_beside_render};
use nova_lv2_sys::ffi::{Feature, MidnamUpdate, OptionsOption, UridMap};
use nova_lv2_sys::uris;
use nova_plugin_api::layout::IoConfig;
use nova_plugin_api::{
    ActivateContext, ActiveProcessor, HostContext, InactiveProcessor, Keyswitch, LoadedFormat,
    PluginAudioPortsExtension, PluginDescriptor, PluginGuiExtension, PluginInstance,
    PluginInstanceContext, PluginLatencyExtension, PluginNoteNameExtension, PluginParamsQuery,
    PluginPosixFdSupportExtension, PluginPresetLoadExtension, PluginRenderExtension,
    PluginRenderMode, PluginStateExtension, PluginTimerSupportExtension, PosixFdFlags, ProcessMode,
    SampleFormat,
};
use parking_lot::{Mutex, ReentrantMutex};

use crate::controls::Controls;
use crate::editor::Editor;
use crate::entry::Lv2Entry;
use crate::host::HostProxy;
use crate::midnam::HostMidnam;
use crate::ports::{Connections, PortMap};
use crate::run::Block;

/// The block length when the host names none (no `bufsz:maxBlockLength` or
/// `bufsz:nominalBlockLength` option). `run` splits longer blocks, so any length works.
const DEFAULT_MAX_BLOCK: u32 = 4096;

/// What the host offered at `instantiate`.
pub(crate) struct Features {
    map: Option<(
        *mut c_void,
        unsafe extern "C" fn(*mut c_void, *const c_char) -> u32,
    )>,
    options: Vec<OptionsOption>,
    /// The host's `midnam#update`, when it reads key names.
    pub(crate) midnam: Option<MidnamUpdate>,
}

impl Features {
    /// Reads the host's feature list.
    ///
    /// # Safety
    ///
    /// `features` must be null or the host's null-terminated list, each feature's data
    /// what its URI says, valid for the instance's life as LV2 requires.
    pub(crate) unsafe fn read(features: *const *const Feature) -> Self {
        let mut found = Self {
            map: None,
            options: Vec::new(),
            midnam: None,
        };
        if features.is_null() {
            return found;
        }
        let mut at = features;
        // SAFETY: the caller's contract: a null-terminated array of feature pointers.
        while let Some(feature) = unsafe { (*at).as_ref() } {
            at = at.wrapping_add(1);
            if feature.uri.is_null() {
                continue;
            }
            // SAFETY: a feature's URI is a NUL-terminated string.
            let uri = unsafe { CStr::from_ptr(feature.uri) }.to_bytes();
            if uri == uris::urid::MAP.as_bytes() && !feature.data.is_null() {
                // SAFETY: `urid:map`'s data is an `LV2_URID_Map`.
                let map = unsafe { &*feature.data.cast::<UridMap>() };
                found.map = Some((map.handle, map.map));
            } else if uri == uris::midnam::UPDATE.as_bytes() && !feature.data.is_null() {
                // SAFETY: `midnam#update`'s data is an `LV2_Midnam`.
                let update = unsafe { *feature.data.cast::<MidnamUpdate>() };
                found.midnam = update.update.is_some().then_some(update);
            } else if uri == uris::options::OPTIONS.as_bytes() && !feature.data.is_null() {
                let mut option = feature.data.cast::<OptionsOption>().cast_const();
                // SAFETY: `opts:options`' data is an array ending with an all-zero option.
                while let Some(entry) = unsafe { option.as_ref() }
                    .filter(|entry| entry.key != 0 || !entry.value.is_null())
                {
                    found.options.push(*entry);
                    option = option.wrapping_add(1);
                }
            }
        }
        found
    }

    /// `uri`'s number through the host's map, 0 without one.
    pub(crate) fn map(&self, uri: &str) -> u32 {
        let Some((handle, map)) = self.map else {
            return 0;
        };
        let Ok(text) = std::ffi::CString::new(uri) else {
            return 0;
        };
        // SAFETY: the host's map function with its own handle and a NUL-terminated URI.
        unsafe { map(handle, text.as_ptr()) }
    }

    /// An integer option's value, whatever integer type the host gave it.
    fn integer_option(&self, key: u32, int: u32, long: u32) -> Option<u32> {
        let option = self.options.iter().find(|option| option.key == key)?;
        if option.value.is_null() {
            return None;
        }
        // SAFETY: an option's value is `size` bytes of `value_type`.
        let value = unsafe {
            match (option.value_type, option.size) {
                (kind, 4) if kind == int => i64::from(option.value.cast::<i32>().read_unaligned()),
                (kind, 8) if kind == long => option.value.cast::<i64>().read_unaligned(),
                _ => return None,
            }
        };
        u32::try_from(value).ok().filter(|value| *value > 0)
    }
}

/// The URIDs the backend uses, mapped once at `instantiate`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Urids {
    pub(crate) sequence: u32,
    pub(crate) chunk: u32,
    pub(crate) object: u32,
    pub(crate) midi: u32,
    pub(crate) state_changed: u32,
    pub(crate) string: u32,
    /// The property the state is stored under (`<plugin URI>#state`).
    pub(crate) state_key: u32,
    /// The property a mirrored user preset names its file by
    /// (`<plugin URI>#user-preset`, `user_presets`).
    pub(crate) user_preset_key: u32,
    pub(crate) time: nova_lv2_sys::time::Urids,
}

/// The capabilities the plugin returned when the instance was created; frozen.
pub(crate) struct Caps {
    pub(crate) params: Arc<dyn PluginParamsQuery>,
    pub(crate) audio_ports: Option<Arc<dyn PluginAudioPortsExtension>>,
    pub(crate) state: Option<Arc<dyn PluginStateExtension>>,
    pub(crate) latency: Option<Arc<dyn PluginLatencyExtension>>,
    pub(crate) render: Option<Arc<dyn PluginRenderExtension>>,
    pub(crate) timer_support: Option<Arc<dyn PluginTimerSupportExtension>>,
    #[cfg_attr(
        not(target_os = "linux"),
        allow(
            dead_code,
            reason = "only the Linux main thread watches file descriptors"
        )
    )]
    pub(crate) posix_fd_support: Option<Arc<dyn PluginPosixFdSupportExtension>>,
    pub(crate) note_name: Option<Arc<dyn PluginNoteNameExtension>>,
    pub(crate) keyswitches: &'static [Keyswitch],
    pub(crate) preset_load: Option<Arc<dyn PluginPresetLoadExtension>>,
    pub(crate) gui: Option<Arc<dyn PluginGuiExtension>>,
}

impl Caps {
    fn of(core: &dyn PluginInstance) -> Self {
        Self {
            params: core.params(),
            audio_ports: core.audio_ports(),
            state: core.state(),
            latency: core.latency(),
            render: core.render(),
            timer_support: core.timer_support(),
            posix_fd_support: core.posix_fd_support(),
            note_name: core.note_name(),
            keyswitches: core
                .keyswitches()
                .map_or(&[], |keyswitches| keyswitches.keyswitches()),
            preset_load: core.preset_load(),
            gui: core.gui(),
        }
    }
}

/// No render mode change waits.
pub(crate) const RENDER_UNCHANGED: u8 = 0;
/// The free-wheeling port went to 0.
pub(crate) const RENDER_REALTIME: u8 = 1;
/// The free-wheeling port went to 1.
pub(crate) const RENDER_OFFLINE: u8 = 2;

/// Requests raised on any thread (the audio thread included), served by the main thread
/// or the next `run`. Shared with the host proxy, so raising one never touches the
/// instance itself.
#[derive(Debug, Default)]
pub(crate) struct Requests {
    /// `on_main_thread` is owed.
    pub(crate) callback: AtomicBool,
    /// The plugin asked for a restart: deactivate and reactivate on the main thread.
    pub(crate) restart: AtomicBool,
    /// A render mode for the main thread to set ([`RENDER_OFFLINE`] ...).
    pub(crate) render_mode: AtomicU8,
    /// The plugin's state changed: the next `run` sends `state:StateChanged`.
    pub(crate) state_changed: AtomicBool,
    /// The plugin's key names changed: the next `run` tells the host (`midnam#update`).
    pub(crate) note_names: AtomicBool,
    /// The user's presets changed: the main thread mirrors them (`user_presets`).
    pub(crate) user_presets: AtomicBool,
}

/// The processing side; `run` only ever `try_lock`s it.
pub(crate) struct ProcState {
    /// The control inputs' shadows, for the instance's life.
    pub(crate) controls: Controls,
    pub(crate) inactive: Option<Box<dyn InactiveProcessor>>,
    pub(crate) active: Option<Box<dyn ActiveProcessor>>,
    /// The buffers and per-run bookkeeping, built at activation.
    pub(crate) block: Option<Box<Block>>,
}

/// A timer the plugin registered, fired by the main thread.
struct Timer {
    id: u32,
    period: Duration,
    next: Instant,
}

pub(crate) struct Instance {
    pub(crate) entry: &'static Lv2Entry,
    pub(crate) token: u64,
    /// The plugin this is an instance of (of any of its layout variants).
    pub(crate) descriptor: PluginDescriptor,
    /// The plugin's URI, which its state and presets are named under in every variant.
    pub(crate) uri: String,
    /// The host's `midnam#update`, when it reads key names.
    pub(crate) midnam: Option<HostMidnam>,
    core: ReentrantMutex<RefCell<Option<Box<dyn PluginInstance>>>>,
    pub(crate) caps: Caps,
    pub(crate) map: PortMap,
    pub(crate) ports: Connections,
    pub(crate) urids: Urids,
    pub(crate) sample_rate: f64,
    pub(crate) max_block: u32,
    pub(crate) proc: Mutex<ProcState>,
    /// Set by a panic in the processor: it is not called again until the next activation.
    pub(crate) fault: FaultLatch,
    pub(crate) requests: Arc<Requests>,
    /// The latency the latency port reports, in frames.
    pub(crate) latency: AtomicU32,
    active: AtomicBool,
    timers: Mutex<Vec<Timer>>,
    #[cfg_attr(
        not(target_os = "linux"),
        allow(
            dead_code,
            reason = "only the Linux main thread watches file descriptors"
        )
    )]
    pub(crate) fds: Mutex<Vec<(i32, PosixFdFlags)>>,
    /// This instance, for work handed to the main thread.
    this: OnceLock<Weak<Instance>>,
    pub(crate) host: Arc<HostProxy>,
    /// The editor, opened by the plugin's UI.
    pub(crate) editor: Editor,
}

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

impl Instance {
    /// Creates the plugin instance, with the main-bus configuration `config` for a layout
    /// variant: `None` when the host can't map URIs or the plugin can't be made (or can't
    /// take the configuration). `[instantiation]`
    pub(crate) fn create(
        entry: &'static Lv2Entry,
        plugin_index: usize,
        config: Option<IoConfig>,
        sample_rate: f64,
        features: &Features,
    ) -> Option<Arc<Self>> {
        if features.map.is_none() {
            log::warn!("lv2: the host offers no urid:map, which every LV2 plugin needs");
            return None;
        }
        if !entry.ensure_initialized() {
            return None;
        }
        let descriptor = entry.descriptor_of(plugin_index)?;
        let uri = descriptor.lv2.map_or_else(
            || nova_lv2_sys::names::derived_uri(descriptor.id),
            |lv2| lv2.uri.to_string(),
        );
        let urids = Urids {
            sequence: features.map(uris::atom::SEQUENCE),
            chunk: features.map(uris::atom::CHUNK),
            object: features.map(uris::atom::OBJECT),
            midi: features.map(uris::midi::MIDI_EVENT),
            state_changed: features.map(uris::state::STATE_CHANGED),
            string: features.map(uris::atom::STRING),
            state_key: features.map(&format!("{uri}#state")),
            user_preset_key: features.map(&crate::user_presets::property(&uri)),
            time: nova_lv2_sys::time::Urids::new(|uri| features.map(uri)),
        };
        let numbers = urids.time.numbers;
        let max_block = features
            .integer_option(
                features.map(uris::buf_size::MAX_BLOCK_LENGTH),
                numbers.int,
                numbers.long,
            )
            .or_else(|| {
                features.integer_option(
                    features.map(uris::buf_size::NOMINAL_BLOCK_LENGTH),
                    numbers.int,
                    numbers.long,
                )
            })
            .unwrap_or(DEFAULT_MAX_BLOCK);
        let (host_context, _) = HostContext::detect_native(LoadedFormat::Lv2, None);
        let requests = Arc::new(Requests::default());
        let host = Arc::new(HostProxy::new(requests.clone()));
        let fault = FaultLatch::new();
        let context = PluginInstanceContext {
            host_params: host.clone(),
            host_state: host.clone(),
            host_audio_ports: host.clone(),
            host_note_ports: host.clone(),
            host_lifecycle: host.clone(),
            host_gui: host.clone(),
            host_run_loop: host.clone(),
            host_context,
            format: LoadedFormat::Lv2,
            processor_fault: fault.fault(),
        };
        entry.retain_instance();
        let created = entry
            .plugin_factory()
            .and_then(|factory| factory.create_plugin(descriptor.id, context));
        let Some(mut core) = created else {
            log::warn!(
                "lv2: the plugin factory created no {} instance",
                descriptor.id
            );
            entry.release_instance();
            return None;
        };
        let caps = Caps::of(core.as_ref());
        if let Some(config) = config
            && !crate::ports::configure(core.as_ref(), config)
        {
            log::warn!(
                "lv2: {} doesn't take the layout {} in, {} out",
                descriptor.id,
                config.input.map_or("none", |layout| layout.name),
                config.output.name
            );
            core.destroy();
            drop(core);
            entry.release_instance();
            return None;
        }
        let inactive = match core.initialize_processor() {
            Ok(inactive) => inactive,
            Err(error) => {
                log::warn!("lv2: {} failed to initialize: {error}", descriptor.id);
                core.destroy();
                drop(core);
                entry.release_instance();
                return None;
            }
        };
        let map = PortMap::build(caps.params.as_ref(), caps.audio_ports.as_deref());
        let controls = Controls::new(caps.params.as_ref(), &map);
        let editor = Editor::new(caps.gui.clone(), |uri| features.map(uri));
        let instance = Arc::new(Self {
            entry,
            token: NEXT_TOKEN.fetch_add(1, Ordering::Relaxed),
            descriptor,
            uri: uri.clone(),
            midnam: features.midnam.map(HostMidnam),
            core: ReentrantMutex::new(RefCell::new(Some(core))),
            caps,
            ports: Connections::new(map.count),
            map,
            urids,
            sample_rate,
            max_block,
            proc: Mutex::new(ProcState {
                controls,
                inactive: Some(inactive),
                active: None,
                block: None,
            }),
            fault,
            requests,
            latency: AtomicU32::new(0),
            active: AtomicBool::new(false),
            timers: Mutex::new(Vec::new()),
            fds: Mutex::new(Vec::new()),
            this: OnceLock::new(),
            host,
            editor,
        });
        let _ = instance.this.set(Arc::downgrade(&instance));
        instance
            .latency
            .store(instance.plugin_latency(), Ordering::Release);
        instance.host.bind(Arc::downgrade(&instance));
        crate::main_thread::register(&instance);
        // The proxies are live: the plugin registers its timers and fds here, on the
        // thread that owns its run loop.
        instance.on_main_thread(|instance| {
            instance.with_core(|core| core.host_extensions_ready());
            crate::user_presets::mirror(instance);
        });
        log::info!("lv2: created {} ({uri})", descriptor.id);
        Some(instance)
    }

    /// Runs `call` on the main thread, waiting for it (`main_thread::run_sync`).
    pub(crate) fn on_main_thread(&self, call: impl FnOnce(&Instance) + Send + 'static) {
        let Some(this) = self.this.get().and_then(Weak::upgrade) else {
            return;
        };
        crate::main_thread::run_sync(move || call(&this));
    }

    /// Runs `call` on the core instance, unless it is already in use further up this
    /// thread's stack: then `call` is not run and the answer is `None`.
    pub(crate) fn with_core<R>(
        &self,
        call: impl FnOnce(&mut dyn PluginInstance) -> R,
    ) -> Option<R> {
        let guard = self.core.lock();
        let mut slot = guard.try_borrow_mut().ok()?;
        slot.as_mut().map(|core| call(core.as_mut()))
    }

    /// The processor's state, from any thread but `run`'s, which only tries the lock.
    pub(crate) fn lock_proc(&self) -> parking_lot::MutexGuard<'_, ProcState> {
        lock_beside_render(&self.proc)
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    fn plugin_latency(&self) -> u32 {
        self.caps
            .latency
            .as_ref()
            .map_or(0, |latency| latency.latency_frames())
    }

    /// LV2 `activate`. `[instantiation]`
    pub(crate) fn activate(&self) {
        if self.is_active() {
            return;
        }
        let context = ActivateContext {
            sample_rate: self.sample_rate,
            min_frames_count: 1,
            max_frames_count: self.max_block,
            process_mode: Some(ProcessMode::Realtime),
            sample_format: Some(SampleFormat::F32),
            host_tail: None,
        };
        let activated = self.with_core(|core| {
            let inactive = match self.lock_proc().inactive.take() {
                Some(inactive) => inactive,
                // An earlier activation or deactivation failed without leaving one.
                None => core.initialize_processor()?,
            };
            core.activate(context, inactive).inspect_err(|_| {
                // `activate` consumed the processor: the next attempt needs a new one.
                match core.initialize_processor() {
                    Ok(inactive) => self.lock_proc().inactive = Some(inactive),
                    Err(error) => {
                        log::error!("lv2: no processor after the failed activation: {error}");
                    }
                }
            })
        });
        let result = match activated {
            Some(Ok(result)) => result,
            Some(Err(error)) => {
                log::warn!("lv2: activation failed: {error}");
                return;
            }
            None => {
                log::warn!("lv2: activate arrived while the plugin was in use; refused");
                return;
            }
        };
        let block = Block::new(self);
        self.fault.rearm();
        {
            let mut proc = self.lock_proc();
            proc.active = Some(result.processor);
            proc.block = Some(Box::new(block));
        }
        self.latency.store(self.plugin_latency(), Ordering::Release);
        self.active.store(true, Ordering::Release);
    }

    /// LV2 `deactivate`. `[instantiation]`
    pub(crate) fn deactivate(&self) {
        if !self.is_active() {
            return;
        }
        let deactivated = self.with_core(|core| {
            let active = {
                let mut proc = self.lock_proc();
                proc.block = None;
                proc.active.take()
            };
            let Some(active) = active else {
                return;
            };
            let inactive = match core.deactivate(active) {
                Ok(inactive) => Some(inactive),
                Err(error) => {
                    log::warn!("lv2: deactivation failed: {error}");
                    core.initialize_processor()
                        .inspect_err(|error| {
                            log::error!("lv2: no processor after the failed deactivation: {error}");
                        })
                        .ok()
                }
            };
            self.lock_proc().inactive = inactive;
        });
        if deactivated.is_none() {
            log::warn!("lv2: deactivate arrived while the plugin was in use; refused");
            return;
        }
        self.active.store(false, Ordering::Release);
    }

    /// LV2 `cleanup`: deactivates if the host didn't, and destroys the core on the main
    /// thread. `[instantiation]`
    pub(crate) fn destroy(self: Arc<Self>) {
        // A host that ends the plugin before its UI: the editor goes first.
        self.on_main_thread(|instance| instance.editor.close());
        self.deactivate();
        crate::main_thread::unregister(self.token);
        let core = {
            let guard = self.core.lock();
            guard.try_borrow_mut().ok().and_then(|mut slot| slot.take())
        };
        if let Some(core) = core {
            crate::main_thread::run_sync(move || {
                let mut core = core;
                core.destroy();
                drop(core);
            });
        }
        {
            let mut proc = self.lock_proc();
            proc.block = None;
            proc.active = None;
            proc.inactive = None;
        }
        self.entry.release_instance();
    }

    /// The main thread's work for this instance: the plugin's callback, a restart it asked
    /// for, a render mode the free-wheeling port changed, and its timers. `[main-thread]`
    pub(crate) fn idle(&self) {
        if self.requests.callback.swap(false, Ordering::AcqRel)
            && self.with_core(|core| core.on_main_thread()).is_none()
        {
            // The core is in use further up this stack: the callback waits a tick.
            self.requests.callback.store(true, Ordering::Release);
        }
        if self.requests.restart.swap(false, Ordering::AcqRel) {
            self.restart();
        }
        if self.requests.user_presets.swap(false, Ordering::AcqRel) {
            crate::user_presets::mirror(self);
        }
        // Taken only by a plugin with render modes to set; for any other it stays as the
        // free-wheeling port last left it.
        if let Some(render) = &self.caps.render
            && let mode = self
                .requests
                .render_mode
                .swap(RENDER_UNCHANGED, Ordering::AcqRel)
            && mode != RENDER_UNCHANGED
        {
            let mode = if mode == RENDER_OFFLINE {
                PluginRenderMode::Offline
            } else {
                PluginRenderMode::Realtime
            };
            if let Err(error) = render.set_render_mode(mode) {
                log::warn!("lv2: the plugin refused render mode {mode:?}: {error}");
            }
        }
        self.fire_timers();
        self.editor.serve(self);
    }

    /// LV2 has no restart request, so the backend restarts the plugin itself with the
    /// host's setup: `run` outputs silence for the blocks it meets the processor taken,
    /// and the latency port reports the new latency from the next block. `[main-thread]`
    fn restart(&self) {
        if !self.is_active() {
            self.latency.store(self.plugin_latency(), Ordering::Release);
            return;
        }
        self.deactivate();
        self.activate();
    }

    /// Registers a timer the main thread fires every `period_ms`. `[main-thread]`
    pub(crate) fn register_timer(&self, period_ms: u32) -> u32 {
        let mut timers = self.timers.lock();
        let id = nova_format_runtime::free_timer_id(timers.iter().map(|timer| timer.id));
        let period = Duration::from_millis(u64::from(period_ms.max(1)));
        timers.push(Timer {
            id,
            period,
            next: Instant::now() + period,
        });
        drop(timers);
        crate::main_thread::wake();
        id
    }

    /// `[main-thread]`
    pub(crate) fn unregister_timer(&self, id: u32) -> bool {
        let mut timers = self.timers.lock();
        let before = timers.len();
        timers.retain(|timer| timer.id != id);
        timers.len() != before
    }

    /// When the next timer is due, if one is registered.
    #[cfg(target_os = "linux")]
    pub(crate) fn next_timer(&self) -> Option<Instant> {
        self.timers.lock().iter().map(|timer| timer.next).min()
    }

    /// Fires every timer that is due, once each, with no lock held. `[main-thread]`
    fn fire_timers(&self) {
        let Some(support) = &self.caps.timer_support else {
            return;
        };
        let now = Instant::now();
        let due: Vec<u32> = {
            let mut timers = self.timers.lock();
            timers
                .iter_mut()
                .filter(|timer| timer.next <= now)
                .map(|timer| {
                    // From now, not from when it was due: a stalled thread doesn't fire a
                    // burst of late ticks.
                    timer.next = now + timer.period;
                    timer.id
                })
                .collect()
        };
        for id in due {
            support.on_timer(id);
        }
    }

    /// `[main-thread]`
    #[cfg(target_os = "linux")]
    pub(crate) fn fire_fd(&self, fd: i32, flags: PosixFdFlags) {
        if let Some(support) = &self.caps.posix_fd_support {
            support.on_fd(fd, flags);
        }
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        // What `destroy` didn't get to (a host that never calls `cleanup` drops nothing;
        // this only runs for an instance torn down on an error path).
        let proc = self.proc.get_mut();
        proc.block = None;
        proc.active = None;
        proc.inactive = None;
    }
}
