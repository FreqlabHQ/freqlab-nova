//! The C ABI callbacks and the adapter state behind each `clap_plugin`.
//!
//! Every callback body runs inside one of the `ffi::ffi_*` guards, so no panic unwinds into
//! the host, and reaches its instance through [`PluginInstanceState::from_plugin`] or the
//! two lookups built on it ([`PluginInstanceState::initialized`] and
//! [`PluginInstanceState::extension`]).
//!
//! Logging follows one rule. A callback that can run on the audio thread logs through
//! `nova_log::rt*`, which never locks: CLAP's `[audio-thread]` and `[thread-safe]`
//! callbacks, and the queries format wrappers make from their render path (audio and note
//! port counts and infos, parameter counts and values, `gui.is_api_supported`, `tail.get`,
//! `render.has_hard_realtime_requirement`). Every other callback is main-thread and uses
//! `log::*`, the parameter queries that format text among them. [`Via`] carries that
//! choice into the shared lookups.
//!
//! The port queries are lock-free but not allocation-free: the core answers a port's info
//! with its name as an owned string.

use std::cell::UnsafeCell;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::ThreadId;

use clap_sys::host::clap_host;
use clap_sys::plugin::clap_plugin;
use nova_format_runtime::{FaultLatch, Outcome};
use nova_host_context::{AuHostIdentifierWriter, HostContext, LoadedFormat};
use parking_lot::{Mutex, MutexGuard};

mod audio_buffers;
mod audio_ports;
mod audio_ports_activation_extension;
mod audio_ports_config_extension;
mod automation_state_extension;
mod configurable_audio_ports;
mod context_menu_extension;
mod curve_display_extension;
mod entry_callbacks;
mod events;
mod ffi;
mod gain_adjustment_extension;
mod gui_extension;
#[cfg(target_os = "macos")]
mod identity_extension;
mod latency_extension;
mod note_name_extension;
mod note_ports;
mod nova_au_extensions;
mod nova_midi_extensions;
mod nova_param_extensions;
mod param_indication_extension;
mod params_extension;
mod plugin_callbacks;
mod plugin_extensions;
mod preset_discovery;
mod remote_controls_extension;
mod render_extension;
mod run_loop_extensions;
#[cfg(test)]
mod run_loop_tests;
mod state_extension;
mod surround_extension;
mod tail_extension;
#[cfg(test)]
mod test_support;
mod track_info_extension;
mod transport_context_extension;
mod voice_info_extension;
mod vst3_extension;

pub(crate) use self::entry_callbacks::{
    aax_get_extension, aax_get_info, auv2_get_info, entry_deinit, entry_get_factory, entry_init,
    factory_create_plugin, factory_get_plugin_count, factory_get_plugin_descriptor,
    main_thread_hook_attach, main_thread_hook_detach, vst3_get_compatibility, vst3_get_info,
};
use self::plugin_callbacks::{
    plugin_activate, plugin_deactivate, plugin_destroy, plugin_get_extension, plugin_init,
    plugin_on_main_thread, plugin_process, plugin_reset, plugin_start_processing,
    plugin_stop_processing,
};
pub(crate) use self::preset_discovery::PresetFactoryState;
use crate::entry::EntryRegistration;
use crate::host_proxy::{
    HostAudioPortsProxy, HostCurveDisplayProxy, HostGate, HostGuiProxy, HostLatencyProxy,
    HostLifecycleProxy, HostLogProxy, HostNotePortsProxy, HostParamsProxy, HostPtr,
    HostRunLoopProxy, HostStateProxy, HostTailFactory,
};
use crate::yield_wait::YieldWait;
use nova_plugin_api::{
    ActiveProcessor, InactiveProcessor, PluginAudioPortsExtension,
    PluginConfigurableAudioPortsExtension, PluginGuiExtension, PluginInstance,
    PluginLatencyExtension, PluginNotePortsExtension, PluginParamsQuery, PluginPresetLoadExtension,
    PluginRenderExtension, PluginStateExtension, PluginTailExtension,
};

/// Tracks one kind of callback of one instance: `process`, `params.flush`, or a call into
/// the core.
///
/// The thread that entered the callback is recorded so that calls such as `state.load` and
/// `deactivate` can tell a re-entrant call from inside the callback apart from a
/// legitimate call that merely overlaps with it on another thread.
struct CallbackTracker {
    depth: AtomicU32,
    thread: AtomicUsize,
}

impl CallbackTracker {
    const fn new() -> Self {
        Self {
            depth: AtomicU32::new(0),
            thread: AtomicUsize::new(NO_THREAD),
        }
    }

    fn depth(&self) -> u32 {
        self.depth.load(Ordering::Relaxed)
    }

    fn is_entered_by_current_thread(&self) -> bool {
        self.depth.load(Ordering::Acquire) > 0
            && self.thread.load(Ordering::Acquire) == current_thread_token()
    }
}

// Thread tokens are never zero (see `current_thread_token`).
const NO_THREAD: usize = 0;

/// `[realtime-safe]` Identifies the calling thread without allocating.
///
/// Not the address of a const thread-local: in a plugin bundle loaded at runtime, macOS
/// allocates thread-local storage with malloc on a thread's first access, so the first
/// `process` on each new audio thread would allocate. `pthread_self` and
/// `GetCurrentThreadId` read the thread's own descriptor and are never zero.
fn current_thread_token() -> usize {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn pthread_self() -> usize;
        }
        // SAFETY: pthread_self has no preconditions.
        unsafe { pthread_self() }
    }
    // WebAssembly (the web build) is single-threaded: one token.
    #[cfg(target_family = "wasm")]
    {
        1
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentThreadId() -> u32;
        }
        // SAFETY: GetCurrentThreadId has no preconditions. Thread IDs are never 0.
        unsafe { GetCurrentThreadId() as usize }
    }
}

struct CallbackGuard<'a>(&'a CallbackTracker);

impl<'a> CallbackGuard<'a> {
    fn enter(tracker: &'a CallbackTracker) -> Self {
        // CLAP never runs the same realtime callback of one instance on two threads at once,
        // and the core is called under its lock, so the outermost entry owns the thread
        // slot until the depth returns to zero.
        if tracker.depth.fetch_add(1, Ordering::AcqRel) == 0 {
            tracker
                .thread
                .store(current_thread_token(), Ordering::Release);
        }
        Self(tracker)
    }
}

impl Drop for CallbackGuard<'_> {
    fn drop(&mut self) {
        if self.0.depth.load(Ordering::Acquire) == 1 {
            self.0.thread.store(NO_THREAD, Ordering::Release);
        }
        self.0.depth.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Synchronization boundary between a CLAP instance and the Rust core.
///
/// The lifecycle lock (`core`) is separate from the capabilities host-facing callbacks
/// read. Parameter, state and port queries read `Arc`s frozen at plugin initialization
/// and never take the `core` lock: a wrapper that re-enters a query during `activate()`
/// would otherwise find the lock taken and be told "no parameters" or "state save
/// failed", which crashes nothing but can corrupt project data and routing.
///
/// The `core` lock is held while the core itself is called ([`CoreCall`]): by `init`
/// (across `host_extensions_ready`), `activate`, `deactivate`, `on_main_thread` and
/// `destroy`. It is not re-entrant. `activate` and `on_main_thread` only try it and
/// refuse, with a log, when the core is already being called (a host answering one of the
/// core's requests synchronously): waiting there can deadlock with a wrapper format whose
/// native object is still being constructed. `deactivate` and `destroy` wait for a call on
/// another thread, so the processors are reclaimed before the host releases the object.
/// Made from inside a call on their own thread, where the wait would never end, a
/// `deactivate` is put off until that call returns and a `destroy` is refused.
struct PluginInstanceState {
    plugin: clap_plugin,
    registration: &'static EntryRegistration,
    plugin_id: &'static str,
    clap_host_name: Option<String>,
    /// `quirks::answers_missing_input_note_port_with_output`, decided at creation:
    /// `note_ports.get` can run on the audio thread, where the host's name isn't read.
    answers_missing_input_note_port_with_output: bool,
    // Owns the plugin instance. Empty until `plugin.init`: CLAP forbids host extension
    // access before that callback.
    core: Mutex<Option<Box<dyn PluginInstance>>>,
    // Capability presence is frozen during `plugin.init`, before host callbacks may query
    // extensions. Coupling it to later runtime state would make extensions appear transient.
    runtime: OnceLock<PluginRuntime>,
    host_latency: HostLatencyProxy,
    host_tail: HostTailFactory,
    host_curve_display: HostCurveDisplayProxy,
    /// The host's log, and the forward that sends this instance's warnings there.
    host_log: Arc<HostLogProxy>,
    host_log_forward: nova_log::Forward,
    /// The fault generation last reported to the host's log.
    fault_reported: AtomicU32,
    // Host extension proxies are passed to plugin code before the plugin instance exists.
    // The gate keeps them inert until capability freeze completes. CLAP permits
    // `get_extension` during `plugin.init`; allowing plugin constructors to trigger host
    // extension callbacks earlier could make a re-entrant host cache half-initialized plugin
    // capabilities.
    host_gate: Arc<HostGate>,
    /// The host, for extensions called back from main-thread plugin callbacks (preset-load
    /// notifications).
    host_raw: *const clap_host,
    host_context: HostContext,
    /// The format the plugin is loaded as, resolved once at `plugin.init` (the first
    /// moment CLAP lets the wrapper be asked). See [`Self::loaded_format`].
    loaded_format: OnceLock<LoadedFormat>,
    /// Whether creation began a plugin-main-thread lifetime on the entry, which
    /// `plugin.destroy` then ends. False under the wrappers that drive the entry's
    /// main-thread hook themselves.
    attached_main_thread: bool,
    // Re-entry guard for GUI mutation callbacks. Fails immediately on re-entry to avoid
    // deadlock (GUI query callbacks do not go through this guard).
    gui_callback_busy: Mutex<()>,
    // Owner check for CLAP GUI [main-thread] callbacks. The adapter cannot identify the OS
    // UI thread portably, but it can reject lifecycle callbacks that move between host
    // threads within one GUI session.
    gui_lifecycle_thread: Mutex<Option<ThreadId>>,
    host_params: Arc<HostParamsProxy>,
    host_state: Arc<HostStateProxy>,
    host_audio_ports: Arc<HostAudioPortsProxy>,
    host_note_ports: Arc<HostNotePortsProxy>,
    host_lifecycle: Arc<HostLifecycleProxy>,
    host_gui: Arc<HostGuiProxy>,
    host_run_loop: Arc<HostRunLoopProxy>,
    // Only the AU wrapper reports a host identifier after creation; other formats drop it.
    #[cfg(target_os = "macos")]
    au_host_identifier: AuHostIdentifierWriter,
    // Sound even when a wrapper breaks the thread or lifecycle annotations: the RT path
    // never takes a lock, and only a callback that wins the atomic guard makes a `&mut`
    // to the active or inactive processor.
    inactive_processor: UnsafeCell<Option<Box<dyn InactiveProcessor>>>,
    processor: UnsafeCell<Option<Box<dyn ActiveProcessor>>>,
    processor_busy: AtomicBool,
    processor_active: AtomicBool,
    lifecycle_busy: AtomicBool,
    lifecycle_thread: Mutex<Option<ThreadId>>,
    /// The thread inside a call into the core, for as long as a [`CoreCall`] lives.
    core_calls: CallbackTracker,
    rt_process_depth: CallbackTracker,
    rt_flush_depth: CallbackTracker,
    rt_processor_contention: AtomicBool,
    /// Tripped when the processor panicked in `process`, `reset`, `stop_processing` or
    /// `params.flush`: every call into a processor goes through it. The instance then
    /// outputs silence and drops flushes until the next activation instead of running a
    /// DSP that unwound halfway through a call (and logging the same panic every block).
    processor_fault: FaultLatch,
    /// A `reset` that arrived while the processor was busy (a wrapper calling it outside
    /// the audio thread): the next `process` runs it first. Dropping it would leave old
    /// delay lines sounding after a transport jump.
    reset_pending: AtomicBool,
    /// A `stop_processing` that arrived while the processor was busy: the next `process`
    /// runs it first, or `deactivate` does if it comes before. Dropping it would leave the
    /// plugin never told the stream stopped.
    stop_pending: AtomicBool,
    /// Blocks refused for invalid audio buffers, for backing off the log.
    refused_blocks: AtomicU64,
    /// What the wrapper says of the next block's transport beyond CLAP's.
    transport_context: transport_context_extension::TransportContext,
    /// `latency.get` already said the plugin has no latency extension.
    missing_latency_warned: AtomicBool,
    /// An `on_main_thread` that arrived while the core was being called, and so could not
    /// be delivered: asked of the host again once that call returns.
    main_thread_callback_missed: AtomicBool,
    /// The thread that made a `deactivate` from inside its own lifecycle call or call into
    /// the core, or [`NO_THREAD`]: that thread runs it once the call has returned.
    deactivate_missed_by: AtomicUsize,
}

/// The core, locked for one call into it, with the calling thread on record.
struct CoreCall<'a> {
    /// Declared first, so dropped first: the thread leaves the record before the lock
    /// goes, and the next caller, once it has the lock, finds only itself there.
    _caller: CallbackGuard<'a>,
    core: MutexGuard<'a, Option<Box<dyn PluginInstance>>>,
}

impl std::ops::Deref for CoreCall<'_> {
    type Target = Option<Box<dyn PluginInstance>>;

    fn deref(&self) -> &Self::Target {
        &self.core
    }
}

impl std::ops::DerefMut for CoreCall<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.core
    }
}

/// What the plugin provides, frozen during `plugin.init`.
struct PluginRuntime {
    audio_ports: Option<Arc<dyn PluginAudioPortsExtension>>,
    configurable_audio_ports: Option<Arc<dyn PluginConfigurableAudioPortsExtension>>,
    note_ports: Option<Arc<dyn PluginNotePortsExtension>>,
    parameters: Arc<dyn PluginParamsQuery>,
    state: Option<Arc<dyn PluginStateExtension>>,
    gui: Option<Arc<dyn PluginGuiExtension>>,
    render: Option<Arc<dyn PluginRenderExtension>>,
    tail: Option<Arc<dyn PluginTailExtension>>,
    preset_load: Option<Arc<dyn PluginPresetLoadExtension>>,
    voice_info: Option<Arc<dyn nova_plugin_api::PluginVoiceInfoExtension>>,
    audio_ports_activation: Option<Arc<dyn nova_plugin_api::PluginAudioPortsActivationExtension>>,
    audio_ports_config: Option<Arc<dyn nova_plugin_api::PluginAudioPortsConfigExtension>>,
    param_indication: Option<Arc<dyn nova_plugin_api::PluginParamIndicationExtension>>,
    track_info: Option<Arc<dyn nova_plugin_api::PluginTrackInfoExtension>>,
    automation_state: Option<Arc<dyn nova_plugin_api::PluginAutomationStateExtension>>,
    remote_controls: Option<Arc<dyn nova_plugin_api::PluginRemoteControlsExtension>>,
    note_name: Option<Arc<dyn nova_plugin_api::PluginNoteNameExtension>>,
    context_menu: Option<Arc<dyn nova_plugin_api::PluginContextMenuExtension>>,
    surround: Option<Arc<dyn nova_plugin_api::PluginSurroundExtension>>,
    latency: Option<Arc<dyn PluginLatencyExtension>>,
    timer_support: Option<Arc<dyn nova_plugin_api::PluginTimerSupportExtension>>,
    posix_fd_support: Option<Arc<dyn nova_plugin_api::PluginPosixFdSupportExtension>>,
    midi_mapping: Option<Arc<dyn nova_plugin_api::PluginMidiMappingExtension>>,
    midi_learn: Option<Arc<dyn nova_plugin_api::PluginMidiLearnExtension>>,
    audio_workgroup: Option<Arc<dyn nova_plugin_api::PluginAudioWorkgroupExtension>>,
    /// Articulation key switches, named as notes.
    keyswitches: &'static [nova_plugin_api::Keyswitch],
    /// The response curves the plugin draws, for CLAP's mini-curve display.
    curves: Vec<&'static curve_display_extension::Curve>,
}

impl PluginRuntime {
    /// Asks the core for every capability once, and for the inactive processor that
    /// answers `params.flush` until activation, so `plugin.init` either freezes all of it
    /// or fails.
    fn freeze(
        core: &mut dyn PluginInstance,
    ) -> nova_plugin_api::PluginResult<(Self, Box<dyn InactiveProcessor>)> {
        let audio_ports = core.audio_ports();
        let configurable_audio_ports = core.configurable_audio_ports();
        let note_ports = core.note_ports();
        let parameters = core.params();
        let curves = curve_display_extension::drawn(parameters.as_ref());
        let inactive_processor = core.initialize_processor()?;
        let runtime = Self {
            audio_ports,
            configurable_audio_ports,
            note_ports,
            parameters,
            state: core.state(),
            gui: core.gui(),
            render: core.render(),
            preset_load: core.preset_load(),
            voice_info: core.voice_info(),
            audio_ports_activation: core.audio_ports_activation(),
            audio_ports_config: core.audio_ports_config(),
            param_indication: core.param_indication(),
            track_info: core.track_info(),
            automation_state: core.automation_state(),
            remote_controls: core.remote_controls(),
            note_name: core.note_name(),
            context_menu: core.context_menu(),
            surround: core.surround(),
            tail: core.tail(),
            latency: core.latency(),
            timer_support: core.timer_support(),
            posix_fd_support: core.posix_fd_support(),
            midi_mapping: core.midi_mapping(),
            midi_learn: core.midi_learn(),
            audio_workgroup: core.audio_workgroup(),
            keyswitches: core
                .keyswitches()
                .map_or(&[], |keyswitches| keyswitches.keyswitches()),
            curves,
        };
        Ok((runtime, inactive_processor))
    }
}

/// Which logger a callback's shared lookups use; the rule is in the module docs.
#[derive(Clone, Copy)]
enum Via {
    /// The callback can run on the audio thread.
    Realtime,
    /// The callback is `[main-thread]`.
    MainThread,
}

impl Via {
    fn warn(self, message: std::fmt::Arguments<'_>) {
        match self {
            Self::Realtime => nova_log::rtwarn!("{message}"),
            Self::MainThread => log::warn!("{message}"),
        }
    }

    fn debug(self, message: std::fmt::Arguments<'_>) {
        match self {
            Self::Realtime => nova_log::rtdebug!("{message}"),
            Self::MainThread => log::debug!("{message}"),
        }
    }
}

// SAFETY: the raw pointers it holds are the host's `clap_host` (only dereferenced under
// the CLAP thread rule of the host function called) and pointers into static registration
// storage. The processor slots are `UnsafeCell`s reached only by the holder of
// `processor_busy`, so moving the state to another thread moves no unsynchronised access.
unsafe impl Send for PluginInstanceState {}
// SAFETY: CLAP hands the same plugin pointer to callbacks on several threads. Every field
// they share is a lock, an atomic, an immutable value frozen at creation or init, or a
// processor slot guarded by `processor_busy`, so `&PluginInstanceState` never yields an
// unsynchronised write even when a host breaks CLAP's thread annotations.
unsafe impl Sync for PluginInstanceState {}

impl PluginInstanceState {
    fn new(
        registration: &'static EntryRegistration,
        descriptor_index: usize,
        host: *const clap_host,
        clap_host_name: Option<String>,
        host_context: HostContext,
        au_host_identifier: AuHostIdentifierWriter,
        attached_main_thread: bool,
    ) -> Option<Box<Self>> {
        #[cfg(not(target_os = "macos"))]
        drop(au_host_identifier);
        let host_gate = HostGate::new();
        // SAFETY: `host` is the one `factory_create_plugin` received (null only in unit
        // tests), which CLAP keeps valid until `plugin.destroy` returns.
        let host_ptr = unsafe { HostPtr::new(host) };
        let gate = || host_gate.clone();
        let host_log = Arc::new(HostLogProxy::new(host_ptr, gate()));
        let descriptor = registration.storage().descriptors.get(descriptor_index)?;

        Some(Box::new(Self {
            plugin: clap_plugin {
                desc: descriptor.clap_descriptor(),
                plugin_data: ptr::null_mut(),
                init: Some(plugin_init),
                destroy: Some(plugin_destroy),
                activate: Some(plugin_activate),
                deactivate: Some(plugin_deactivate),
                start_processing: Some(plugin_start_processing),
                stop_processing: Some(plugin_stop_processing),
                reset: Some(plugin_reset),
                process: Some(plugin_process),
                get_extension: Some(plugin_get_extension),
                on_main_thread: Some(plugin_on_main_thread),
            },
            registration,
            plugin_id: descriptor.descriptor().id,
            answers_missing_input_note_port_with_output:
                crate::quirks::answers_missing_input_note_port_with_output(
                    clap_host_name.as_deref(),
                    &host_context.host().process_name,
                ),
            clap_host_name,
            core: Mutex::new(None),
            runtime: OnceLock::new(),
            host_latency: HostLatencyProxy::new(host_ptr, gate()),
            host_tail: HostTailFactory::new(host_ptr, gate()),
            host_curve_display: HostCurveDisplayProxy::new(host_ptr, gate()),
            host_log_forward: host_log.forward(),
            host_log,
            fault_reported: AtomicU32::new(0),
            host_params: Arc::new(HostParamsProxy::new(host_ptr, gate())),
            host_state: Arc::new(HostStateProxy::new(host_ptr, gate())),
            host_audio_ports: Arc::new(HostAudioPortsProxy::new(host_ptr, gate())),
            host_note_ports: Arc::new(HostNotePortsProxy::new(host_ptr, gate())),
            host_lifecycle: Arc::new(HostLifecycleProxy::new(host_ptr, gate())),
            host_gui: Arc::new(HostGuiProxy::new(host_ptr, gate())),
            host_run_loop: Arc::new(HostRunLoopProxy::new(host_ptr, gate())),
            host_gate,
            host_raw: host,
            host_context,
            loaded_format: OnceLock::new(),
            attached_main_thread,
            gui_callback_busy: Mutex::new(()),
            gui_lifecycle_thread: Mutex::new(None),
            #[cfg(target_os = "macos")]
            au_host_identifier,
            inactive_processor: UnsafeCell::new(None),
            processor: UnsafeCell::new(None),
            processor_busy: AtomicBool::new(false),
            processor_active: AtomicBool::new(false),
            lifecycle_busy: AtomicBool::new(false),
            lifecycle_thread: Mutex::new(None),
            core_calls: CallbackTracker::new(),
            rt_process_depth: CallbackTracker::new(),
            rt_flush_depth: CallbackTracker::new(),
            rt_processor_contention: AtomicBool::new(false),
            processor_fault: FaultLatch::new(),
            reset_pending: AtomicBool::new(false),
            stop_pending: AtomicBool::new(false),
            refused_blocks: AtomicU64::new(0),
            transport_context: transport_context_extension::TransportContext::default(),
            missing_latency_warned: AtomicBool::new(false),
            main_thread_callback_missed: AtomicBool::new(false),
            deactivate_missed_by: AtomicUsize::new(NO_THREAD),
        }))
    }

    /// The plugin's descriptor, for what a wrapper writes of it (the MIDNAM file).
    fn descriptor(&self) -> Option<nova_plugin_api::PluginDescriptor> {
        let descriptors = &self.registration.storage().descriptors;
        descriptors
            .iter()
            .map(|descriptor| descriptor.descriptor())
            .find(|descriptor| descriptor.id == self.plugin_id)
    }

    /// Locks the core for a call into it, waiting for a call on another thread to end.
    fn call_core(&self) -> CoreCall<'_> {
        let core = self.core.lock();
        CoreCall {
            _caller: CallbackGuard::enter(&self.core_calls),
            core,
        }
    }

    /// [`call_core`](Self::call_core) unless the core is being called.
    fn try_call_core(&self) -> Option<CoreCall<'_>> {
        let core = self.core.try_lock()?;
        Some(CoreCall {
            _caller: CallbackGuard::enter(&self.core_calls),
            core,
        })
    }

    /// Puts a `deactivate` off until the call this thread is inside has returned.
    fn defer_deactivate(&self) {
        self.deactivate_missed_by
            .store(current_thread_token(), Ordering::Release);
    }

    /// Runs the `deactivate` this thread put off while it was inside another call. Called
    /// once that call has released the core and its lifecycle guard, from any thread that
    /// releases one: only the thread that put the call off takes it up, so it never runs
    /// on an audio thread whose `params.flush` held the lifecycle in between.
    fn run_missed_deactivate(&self) {
        let deferred_here = self
            .deactivate_missed_by
            .compare_exchange(
                current_thread_token(),
                NO_THREAD,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok();
        if deferred_here {
            plugin_callbacks::deactivate(self);
        }
    }

    /// Asks the host for the `on_main_thread` that [`plugin_on_main_thread`] had to refuse
    /// while the core was locked. Called with the core unlocked, after each call into it.
    fn request_missed_main_thread_callback(&self) {
        if self
            .main_thread_callback_missed
            .swap(false, Ordering::AcqRel)
        {
            nova_plugin_api::HostLifecycle::request_callback(self.host_lifecycle.as_ref());
        }
    }

    /// The host pointer the instance was created with.
    fn host_raw(&self) -> *const clap_host {
        self.host_raw
    }

    /// The format the plugin is loaded as: what the wrapper said at `plugin.init`, and
    /// until then what the host's name says. Every decision that depends on the format
    /// reads it here, so the adapter and the plugin never hold different answers.
    fn loaded_format(&self) -> LoadedFormat {
        self.loaded_format
            .get()
            .copied()
            .unwrap_or(self.host_context.plugin_format)
    }

    /// Gives the instance to the host and returns the `clap_plugin` that stands for it.
    /// [`Self::reclaim`] takes it back.
    fn into_host(self: Box<Self>) -> *const clap_plugin {
        let instance = Box::into_raw(self);
        // SAFETY: `instance` is the allocation just released from its box: valid, and
        // nothing else refers to it. Both pointers are made from `instance` itself, so
        // the stored `plugin_data` keeps the right to free the whole allocation.
        unsafe {
            (*instance).plugin.plugin_data = instance.cast();
            &raw const (*instance).plugin
        }
    }

    /// Takes back the instance [`Self::into_host`] gave away.
    ///
    /// # Safety
    ///
    /// `plugin` must be a pointer `into_host` returned, not yet reclaimed, with no
    /// reference to the instance still in use.
    unsafe fn reclaim(plugin: *const clap_plugin) -> Box<Self> {
        // SAFETY: guaranteed by the caller; `plugin_data` is the pointer `Box::into_raw`
        // returned in `into_host`.
        unsafe { Box::from_raw((*plugin).plugin_data.cast::<Self>()) }
    }

    /// The instance behind a `clap_plugin` pointer the adapter handed out.
    ///
    /// # Safety
    ///
    /// `plugin` must be null or a pointer [`Self::into_host`] returned that hasn't been
    /// reclaimed (`plugin.destroy` hasn't completed). Hosts pass that pointer to every
    /// plugin callback, so each `extern "C"` callback meets this by forwarding its own
    /// `plugin` argument.
    unsafe fn from_plugin<'a>(plugin: *const clap_plugin) -> Option<&'a Self> {
        // SAFETY: guaranteed by the caller; `plugin_data` points back at the boxed state
        // that owns the `clap_plugin`.
        unsafe {
            let data = plugin.as_ref()?.plugin_data;
            data.cast::<Self>().as_ref()
        }
    }

    /// The instance behind a callback's `plugin` argument and its frozen capabilities;
    /// `None`, logged under `callback`, for a null pointer or before `plugin.init` succeeded.
    ///
    /// # Safety
    ///
    /// As [`Self::from_plugin`].
    unsafe fn initialized<'a>(
        plugin: *const clap_plugin,
        callback: &str,
        via: Via,
    ) -> Option<(&'a Self, &'a PluginRuntime)> {
        // SAFETY: guaranteed by the caller.
        let Some(instance) = (unsafe { Self::from_plugin(plugin) }) else {
            via.warn(format_args!("{callback}: missing plugin instance"));
            return None;
        };
        let Some(runtime) = instance.runtime.get() else {
            via.warn(format_args!(
                "{callback}: plugin instance is not initialized"
            ));
            return None;
        };
        Some((instance, runtime))
    }

    /// [`Self::initialized`] narrowed to one optional capability, for the callbacks of the
    /// extension it backs. A host only holds that extension's vtable when the plugin
    /// provides the capability, so its absence here is a host error and is logged.
    ///
    /// # Safety
    ///
    /// As [`Self::from_plugin`].
    unsafe fn extension<'a, E: ?Sized + 'a>(
        plugin: *const clap_plugin,
        callback: &str,
        via: Via,
        select: impl FnOnce(&'a PluginRuntime) -> Option<&'a Arc<E>>,
    ) -> Option<(&'a Self, &'a E)> {
        // SAFETY: guaranteed by the caller.
        let (instance, runtime) = unsafe { Self::initialized(plugin, callback, via) }?;
        let Some(extension) = select(runtime) else {
            via.debug(format_args!(
                "{callback}: the plugin does not provide this extension"
            ));
            return None;
        };
        Some((instance, extension.as_ref()))
    }

    /// Runs `f` on a processor slot if no other callback holds `processor_busy`; otherwise
    /// records the contention and returns `None` without waiting (the RT path never blocks).
    fn try_with_slot<T: ?Sized, R>(
        &self,
        slot: &UnsafeCell<Option<Box<T>>>,
        f: impl FnOnce(&mut Option<Box<T>>) -> R,
    ) -> Option<R> {
        if self
            .processor_busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            self.rt_processor_contention.store(true, Ordering::Release);
            return None;
        }
        let _guard = ProcessorBusyGuard {
            instance: self,
            report_contention: true,
        };
        // SAFETY: winning `processor_busy` grants exclusive access to both processor slots
        // until the guard drops, so this is the only reference into `slot`.
        Some(f(unsafe { &mut *slot.get() }))
    }

    /// Like [`Self::try_with_slot`], but waits for `processor_busy`. Only for non-realtime
    /// lifecycle callbacks.
    fn with_slot_blocking<T: ?Sized, R>(
        &self,
        slot: &UnsafeCell<Option<Box<T>>>,
        f: impl FnOnce(&mut Option<Box<T>>) -> R,
    ) -> R {
        let mut wait = YieldWait::new("the processor, held by a block or flush");
        while self
            .processor_busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            wait.again();
        }
        let _guard = ProcessorBusyGuard {
            instance: self,
            report_contention: false,
        };
        // SAFETY: as in `try_with_slot`: the loop above won `processor_busy`.
        f(unsafe { &mut *slot.get() })
    }

    fn with_processor_mut<R>(
        &self,
        f: impl FnOnce(Option<&mut Box<dyn ActiveProcessor>>) -> R,
    ) -> Option<R> {
        self.try_with_slot(&self.processor, |slot| f(slot.as_mut()))
    }

    fn with_inactive_processor_mut<R>(
        &self,
        f: impl FnOnce(Option<&mut Box<dyn InactiveProcessor>>) -> R,
    ) -> Option<R> {
        self.try_with_slot(&self.inactive_processor, |slot| f(slot.as_mut()))
    }

    fn try_take_processor(&self) -> Option<Option<Box<dyn ActiveProcessor>>> {
        self.try_with_slot(&self.processor, |slot| {
            let processor = slot.take();
            if processor.is_some() {
                self.processor_active.store(false, Ordering::Release);
            }
            processor
        })
    }

    fn try_take_inactive_processor(&self) -> Option<Option<Box<dyn InactiveProcessor>>> {
        self.try_with_slot(&self.inactive_processor, Option::take)
    }

    fn put_processor_blocking(&self, processor: Box<dyn ActiveProcessor>) {
        // `activate` is not realtime, so it waits for the slot to be free.
        self.with_slot_blocking(&self.processor, |slot| {
            let old = slot.replace(processor);
            self.processor_active.store(true, Ordering::Release);
            drop(old);
        });
    }

    fn put_inactive_processor_blocking(&self, processor: Box<dyn InactiveProcessor>) {
        self.with_slot_blocking(&self.inactive_processor, |slot| {
            drop(slot.replace(processor))
        });
    }

    /// Until the scope drops, the warnings and errors this thread logs also go to the
    /// host's log: for main-thread calls that run the plugin's own code.
    fn forward_log(&self) -> nova_log::ForwardScope {
        nova_log::forward_warnings(self.host_log_forward.clone())
    }

    /// Runs a call into the processor through the fault latch. A panic also asks for a
    /// main-thread callback, where [`report_fault`](Self::report_fault) tells the host.
    /// `[thread-safe & realtime-safe]` but for the panic itself.
    fn run_processor<R>(&self, what: &str, call: impl FnOnce() -> R) -> Outcome<R> {
        let outcome = self.processor_fault.run(what, call);
        if matches!(outcome, Outcome::Panicked) {
            nova_plugin_api::HostLifecycle::request_callback(self.host_lifecycle.as_ref());
        }
        outcome
    }

    /// `[main-thread]` Tells the host's log of a processor panic it hasn't heard of. The
    /// panic's text goes with it in debug builds, as the editor's banner shows it.
    fn report_fault(&self) {
        let fault = self.processor_fault.fault();
        let generation = fault.generation();
        if !fault.is_tripped()
            || self.fault_reported.swap(generation, Ordering::AcqRel) == generation
        {
            return;
        }
        let detail = fault
            .message()
            .filter(|_| cfg!(debug_assertions))
            .map(|text| format!(" ({text})"))
            .unwrap_or_default();
        self.host_log.log(
            clap_sys::ext::log::CLAP_LOG_PLUGIN_MISBEHAVING,
            &format!(
                "{}: the audio processing panicked{detail}; the plugin outputs silence until \
                 it is restarted",
                self.plugin_id
            ),
        );
    }

    /// Whether an active processor exists. Reads the flag the processor slot keeps in
    /// step (set when a processor is stored, cleared when it's taken) instead of taking
    /// the slot: with the slot taken from the main thread, even briefly, a `process` call
    /// arriving in that window would output a silent block.
    fn is_processor_active(&self) -> bool {
        self.processor_active.load(Ordering::Acquire)
    }

    /// Whether the calling thread is inside `process` or `params.flush` of this instance.
    ///
    /// Other threads being inside those callbacks does not count: CLAP lets the host call
    /// main-thread functions such as `state.load` while the audio thread is processing.
    fn is_current_thread_in_realtime_callback(&self) -> bool {
        self.rt_process_depth.is_entered_by_current_thread()
            || self.rt_flush_depth.is_entered_by_current_thread()
    }

    fn take_processor_blocking(&self) -> Option<Box<dyn ActiveProcessor>> {
        let mut wait = YieldWait::new("the active processor, held by a block or flush");
        loop {
            if let Some(processor) = self.try_take_processor() {
                return processor;
            }
            // deactivate/destroy are non-realtime lifecycle callbacks. Waiting here means
            // even a wrapper that races lifecycle against audio never frees the instance
            // while process() holds a temporary ActiveProcessor borrow.
            wait.again();
        }
    }

    fn take_inactive_processor_blocking(&self) -> Option<Box<dyn InactiveProcessor>> {
        let mut wait = YieldWait::new("the inactive processor, held by a flush");
        loop {
            if let Some(processor) = self.try_take_inactive_processor() {
                return processor;
            }
            wait.again();
        }
    }

    fn try_enter_lifecycle(&self) -> Option<LifecycleGuard<'_>> {
        self.lifecycle_busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| {
                *self.lifecycle_thread.lock() = Some(std::thread::current().id());
                LifecycleGuard(self)
            })
    }

    /// The lifecycle guard for `deactivate` and `destroy`, which can afford to wait for a
    /// lifecycle call on another thread: returning early would leave an out-of-order
    /// wrapper callback holding stale adapter state. `None` when the calling thread is
    /// itself inside a lifecycle call or a call into the core, where the wait would never
    /// end.
    fn enter_lifecycle_for_teardown(&self) -> Option<LifecycleGuard<'_>> {
        if self.core_calls.is_entered_by_current_thread() {
            return None;
        }
        self.enter_lifecycle_blocking_or_reject_reentry()
    }

    fn enter_lifecycle_blocking_or_reject_reentry(&self) -> Option<LifecycleGuard<'_>> {
        let current = std::thread::current().id();
        let mut wait = YieldWait::new("a lifecycle call on another thread");
        loop {
            if let Some(guard) = self.try_enter_lifecycle() {
                return Some(guard);
            }
            if matches!(*self.lifecycle_thread.lock(), Some(owner) if owner == current) {
                return None;
            }
            wait.again();
        }
    }

    fn enter_gui_lifecycle_thread(&self, callback_name: &'static str) -> bool {
        let current = std::thread::current().id();
        let mut owner = self.gui_lifecycle_thread.lock();
        match *owner {
            Some(expected) if expected != current => {
                log::error!(
                    "rejecting CLAP GUI main-thread callback from a different thread: callback={callback_name} expected={expected:?} current={current:?}"
                );
                false
            }
            Some(_) => true,
            None => {
                *owner = Some(current);
                true
            }
        }
    }

    fn clear_gui_lifecycle_thread(&self) {
        *self.gui_lifecycle_thread.lock() = None;
    }
}

/// Clears `processor_busy` on drop, logging contention seen while it was held when
/// `report_contention` is set.
struct ProcessorBusyGuard<'a> {
    instance: &'a PluginInstanceState,
    report_contention: bool,
}

impl Drop for ProcessorBusyGuard<'_> {
    fn drop(&mut self) {
        let instance = self.instance;
        instance.processor_busy.store(false, Ordering::Release);
        // A load first: the swap's read-modify-write only after contention.
        if self.report_contention
            && instance.rt_processor_contention.load(Ordering::Relaxed)
            && instance
                .rt_processor_contention
                .swap(false, Ordering::AcqRel)
        {
            nova_log::rtdebug!(
                "processor: the contended call finished (process depth {}, flush depth {})",
                instance.rt_process_depth.depth(),
                instance.rt_flush_depth.depth()
            );
        }
    }
}

struct LifecycleGuard<'a>(&'a PluginInstanceState);

impl Drop for LifecycleGuard<'_> {
    fn drop(&mut self) {
        *self.0.lifecycle_thread.lock() = None;
        self.0.lifecycle_busy.store(false, Ordering::Release);
        // The lifecycle is free again: a `deactivate` the host made from inside this call
        // can run.
        self.0.run_missed_deactivate();
    }
}

#[cfg(test)]
mod tests;
