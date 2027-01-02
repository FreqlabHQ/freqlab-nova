//! The one mock host and the general-purpose test plugin the adapter's tests share.
//!
//! Nothing here is process-global: a [`RecordingHost`] records into itself, reached through
//! `clap_host.host_data`, and each [`plugin`] call leaks its own entry with its own
//! [`PluginLog`], so tests run in parallel without seeing each other.

use std::any::Any;
use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

use clap_sys::ext::audio_ports::{
    CLAP_AUDIO_PORTS_RESCAN_NAMES, CLAP_EXT_AUDIO_PORTS, clap_host_audio_ports,
};
use clap_sys::ext::latency::{CLAP_EXT_LATENCY, clap_host_latency};
use clap_sys::ext::note_ports::{
    CLAP_EXT_NOTE_PORTS, CLAP_NOTE_DIALECT_CLAP, clap_host_note_ports,
};
use clap_sys::ext::params::{CLAP_EXT_PARAMS, clap_host_params};
use clap_sys::ext::posix_fd_support::{CLAP_EXT_POSIX_FD_SUPPORT, clap_host_posix_fd_support};
use clap_sys::ext::preset_load::{CLAP_EXT_PRESET_LOAD, clap_host_preset_load};
use clap_sys::ext::timer_support::{CLAP_EXT_TIMER_SUPPORT, clap_host_timer_support};
use clap_sys::factory::preset_discovery::clap_preset_discovery_location_kind;
use clap_sys::host::clap_host;
use clap_sys::plugin::clap_plugin;
use clap_sys::version::CLAP_VERSION;
use nova_host_context::{HostContext, LoadedFormat};
use parking_lot::Mutex;

use super::{PluginInstanceState, plugin_destroy, plugin_get_extension, plugin_init};
use crate::clap_wrapper_h::{CLAP_WRAPPER_HOST_INFORMATION, WrapperHostInformation};
use crate::entry::EntryRegistration;
use nova_plugin_api::{
    ActivateContext, ActivateNotifications, ActivateResult, ActiveProcessor, HostAudioPorts,
    HostLifecycle, HostNotePorts, InactiveProcessor, LogConfig, NoteDialects, ParamFlushContext,
    PluginDescriptor, PluginEntry, PluginFactory, PluginGuiExtension, PluginInstance,
    PluginInstanceContext, PluginLatencyExtension, PluginNotePortsExtension, PluginParamsQuery,
    PluginPresetLoadExtension, PluginResult, PluginStateExtension, ProcessContext, ProcessStatus,
};

mod extensions;
mod host_drafts;
mod params;

use extensions::TestExtensions;
pub(super) use extensions::{KEYSWITCHES, NineOneSixOutput};
pub(super) use host_drafts::GAIN_RESPONSE_AXES;
pub(super) use params::{Metered, NoParams, TwoParams};

/// A CLAP host that records what the adapter asks of it.
#[derive(Default)]
pub(super) struct RecordingHost {
    /// `get_extension` calls, not counting the adapter's own query for clap-wrapper's
    /// host information at init (the counts are about the proxies the plugin holds).
    pub(super) get_extension: AtomicU32,
    pub(super) request_restart: AtomicU32,
    pub(super) request_process: AtomicU32,
    pub(super) request_callback: AtomicU32,
    pub(super) latency_changed: AtomicU32,
    pub(super) audio_ports_is_rescan_flag_supported: AtomicU32,
    pub(super) audio_ports_rescan: AtomicU32,
    pub(super) note_ports_supported_dialects: AtomicU32,
    pub(super) note_ports_rescan: AtomicU32,
    next_timer_id: Mutex<u32>,
    /// Registered timers as `(id, period_ms)`.
    pub(super) timers: Mutex<Vec<(u32, u32)>>,
    /// Registered fds as `(fd, flags)`.
    pub(super) fds: Mutex<Vec<(i32, u32)>>,
    /// The preset-load extension's reports, one line each.
    pub(super) preset_reports: Mutex<Vec<String>>,
    /// When set, `request_callback` answers at once by calling this plugin's
    /// `on_main_thread`, as a host with no deferral does.
    pub(super) answers_callback_requests_on: AtomicPtr<clap_plugin>,
    /// When set, `request_restart` answers at once by deactivating this plugin, as a host
    /// that restarts inline does.
    pub(super) deactivates_on_restart_request: AtomicPtr<clap_plugin>,
    /// When set, `request_restart` answers at once by destroying this plugin.
    pub(super) destroys_on_restart_request: AtomicPtr<clap_plugin>,
    pub(super) params_rescan: AtomicU32,
    /// `set_dynamic(true)` calls of the mini-curve display.
    pub(super) curves_set_dynamic: AtomicU32,
    /// What the plugin logged through the host: severity and message.
    pub(super) log: Mutex<Vec<(i32, String)>>,
    /// When set, `params.rescan` answers from inside the call by activating this plugin,
    /// as a host that restarts a plugin on a values rescan does; the results land in
    /// `activated_from_rescan`.
    pub(super) activates_on_params_rescan: AtomicPtr<clap_plugin>,
    pub(super) activated_from_rescan: Mutex<Vec<bool>>,
    /// The wrapper flavor the host reports through clap-wrapper's host information;
    /// `None` for a host that is no wrapper.
    wrapper_flavor: Option<&'static CStr>,
}

impl RecordingHost {
    /// A clap-wrapper build of `flavor`, which says so through its host information.
    pub(super) fn wrapper(flavor: &'static CStr) -> Self {
        Self {
            wrapper_flavor: Some(flavor),
            ..Self::default()
        }
    }

    /// The `clap_host` to create plugins with. It points back at `self`, which must stay
    /// where it is for as long as the plugins live.
    pub(super) fn clap_host(&self) -> clap_host {
        clap_host {
            clap_version: CLAP_VERSION,
            host_data: ptr::from_ref(self).cast_mut().cast(),
            name: c"Test Host".as_ptr(),
            vendor: c"Test Vendor".as_ptr(),
            url: c"https://example.invalid".as_ptr(),
            version: c"0.0.0".as_ptr(),
            get_extension: Some(host_get_extension),
            request_restart: Some(host_request_restart),
            request_process: Some(host_request_process),
            request_callback: Some(host_request_callback),
        }
    }

    pub(super) fn count(counter: &AtomicU32) -> u32 {
        counter.load(Ordering::Relaxed)
    }
}

/// # Safety
///
/// `host` must be a `clap_host` made by [`RecordingHost::clap_host`] whose recorder is
/// alive.
unsafe fn recorder<'a>(host: *const clap_host) -> &'a RecordingHost {
    // SAFETY: `host_data` is the recorder that made the host (caller).
    unsafe { &*(*host).host_data.cast::<RecordingHost>() }
}

unsafe extern "C" fn host_get_extension(
    host: *const clap_host,
    id: *const c_char,
) -> *const c_void {
    // SAFETY: the adapter passes NUL-terminated extension IDs.
    let id = unsafe { CStr::from_ptr(id) };
    if id == CLAP_WRAPPER_HOST_INFORMATION {
        // SAFETY: the adapter passes back the host it was created with.
        return match unsafe { recorder(host) }.wrapper_flavor {
            Some(_) => (&raw const WRAPPER_HOST_INFORMATION).cast(),
            None => ptr::null(),
        };
    }
    // SAFETY: the adapter passes back the host it was created with.
    unsafe { recorder(host) }
        .get_extension
        .fetch_add(1, Ordering::Relaxed);
    if id == CLAP_EXT_LATENCY {
        (&raw const HOST_LATENCY).cast()
    } else if id == CLAP_EXT_AUDIO_PORTS {
        (&raw const HOST_AUDIO_PORTS).cast()
    } else if id == CLAP_EXT_NOTE_PORTS {
        (&raw const HOST_NOTE_PORTS).cast()
    } else if id == CLAP_EXT_TIMER_SUPPORT {
        (&raw const HOST_TIMER_SUPPORT).cast()
    } else if id == CLAP_EXT_POSIX_FD_SUPPORT {
        (&raw const HOST_POSIX_FD_SUPPORT).cast()
    } else if id == CLAP_EXT_PRESET_LOAD {
        (&raw const HOST_PRESET_LOAD).cast()
    } else if id == CLAP_EXT_PARAMS {
        (&raw const HOST_PARAMS).cast()
    } else if id == clap_sys::ext::log::CLAP_EXT_LOG {
        (&raw const host_drafts::HOST_LOG).cast()
    } else if id == crate::clap_draft::CLAP_EXT_MINI_CURVE_DISPLAY {
        (&raw const host_drafts::HOST_CURVE_DISPLAY).cast()
    } else {
        ptr::null()
    }
}

static WRAPPER_HOST_INFORMATION: WrapperHostInformation = WrapperHostInformation {
    get_wrapper_flavor: Some(host_wrapper_flavor),
    get_underlying_host_name: None,
};

unsafe extern "C" fn host_wrapper_flavor(host: *const clap_host) -> *const c_char {
    // SAFETY: the adapter passes back the host it was created with.
    unsafe { recorder(host) }
        .wrapper_flavor
        .map_or(ptr::null(), CStr::as_ptr)
}

unsafe extern "C" fn host_request_restart(host: *const clap_host) {
    // SAFETY: the adapter passes back the host it was created with.
    let recorder = unsafe { recorder(host) };
    recorder.request_restart.fetch_add(1, Ordering::Relaxed);
    let plugin = recorder
        .deactivates_on_restart_request
        .load(Ordering::Relaxed);
    if !plugin.is_null() {
        // SAFETY: the test stored a live plugin of this host.
        unsafe { super::plugin_deactivate(plugin) };
    }
    let plugin = recorder.destroys_on_restart_request.load(Ordering::Relaxed);
    if !plugin.is_null() {
        // SAFETY: the test stored a live plugin of this host.
        unsafe { super::plugin_destroy(plugin) };
    }
}

unsafe extern "C" fn host_request_process(host: *const clap_host) {
    // SAFETY: the adapter passes back the host it was created with.
    unsafe { recorder(host) }
        .request_process
        .fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn host_request_callback(host: *const clap_host) {
    // SAFETY: the adapter passes back the host it was created with.
    let recorder = unsafe { recorder(host) };
    recorder.request_callback.fetch_add(1, Ordering::Relaxed);
    let plugin = recorder
        .answers_callback_requests_on
        .load(Ordering::Relaxed);
    if !plugin.is_null() {
        // SAFETY: the test stored a live plugin of this host.
        unsafe { super::plugin_on_main_thread(plugin) };
    }
}

static HOST_LATENCY: clap_host_latency = clap_host_latency {
    changed: Some(host_latency_changed),
};

unsafe extern "C" fn host_latency_changed(host: *const clap_host) {
    // SAFETY: the adapter passes back the host it was created with.
    unsafe { recorder(host) }
        .latency_changed
        .fetch_add(1, Ordering::Relaxed);
}

static HOST_PARAMS: clap_host_params = clap_host_params {
    rescan: Some(host_params_rescan),
    clear: None,
    request_flush: None,
};

unsafe extern "C" fn host_params_rescan(host: *const clap_host, _flags: u32) {
    // SAFETY: the adapter passes back the host it was created with.
    let recorder = unsafe { recorder(host) };
    recorder.params_rescan.fetch_add(1, Ordering::Relaxed);
    let plugin = recorder.activates_on_params_rescan.load(Ordering::Relaxed);
    if !plugin.is_null() {
        // SAFETY: the test stored a live plugin of this host.
        let activated = unsafe { super::plugin_activate(plugin, 48_000.0, 1, 512) };
        recorder.activated_from_rescan.lock().push(activated);
    }
}

static HOST_AUDIO_PORTS: clap_host_audio_ports = clap_host_audio_ports {
    is_rescan_flag_supported: Some(host_audio_ports_is_rescan_flag_supported),
    rescan: Some(host_audio_ports_rescan),
};

unsafe extern "C" fn host_audio_ports_is_rescan_flag_supported(
    host: *const clap_host,
    flag: u32,
) -> bool {
    // SAFETY: the adapter passes back the host it was created with.
    unsafe { recorder(host) }
        .audio_ports_is_rescan_flag_supported
        .fetch_add(1, Ordering::Relaxed);
    flag == CLAP_AUDIO_PORTS_RESCAN_NAMES
}

unsafe extern "C" fn host_audio_ports_rescan(host: *const clap_host, _flags: u32) {
    // SAFETY: the adapter passes back the host it was created with.
    unsafe { recorder(host) }
        .audio_ports_rescan
        .fetch_add(1, Ordering::Relaxed);
}

static HOST_NOTE_PORTS: clap_host_note_ports = clap_host_note_ports {
    supported_dialects: Some(host_note_ports_supported_dialects),
    rescan: Some(host_note_ports_rescan),
};

unsafe extern "C" fn host_note_ports_supported_dialects(host: *const clap_host) -> u32 {
    // SAFETY: the adapter passes back the host it was created with.
    unsafe { recorder(host) }
        .note_ports_supported_dialects
        .fetch_add(1, Ordering::Relaxed);
    CLAP_NOTE_DIALECT_CLAP
}

unsafe extern "C" fn host_note_ports_rescan(host: *const clap_host, _flags: u32) {
    // SAFETY: the adapter passes back the host it was created with.
    unsafe { recorder(host) }
        .note_ports_rescan
        .fetch_add(1, Ordering::Relaxed);
}

static HOST_TIMER_SUPPORT: clap_host_timer_support = clap_host_timer_support {
    register_timer: Some(host_register_timer),
    unregister_timer: Some(host_unregister_timer),
};

unsafe extern "C" fn host_register_timer(
    host: *const clap_host,
    period_ms: u32,
    timer_id: *mut u32,
) -> bool {
    // SAFETY: the adapter passes back the host it was created with.
    let recorder = unsafe { recorder(host) };
    let mut next = recorder.next_timer_id.lock();
    *next += 1;
    // SAFETY: the adapter passes a `clap_id` to fill.
    unsafe { *timer_id = *next };
    recorder.timers.lock().push((*next, period_ms));
    true
}

unsafe extern "C" fn host_unregister_timer(host: *const clap_host, timer_id: u32) -> bool {
    // SAFETY: the adapter passes back the host it was created with.
    let mut timers = unsafe { recorder(host) }.timers.lock();
    let before = timers.len();
    timers.retain(|(id, _)| *id != timer_id);
    timers.len() < before
}

static HOST_POSIX_FD_SUPPORT: clap_host_posix_fd_support = clap_host_posix_fd_support {
    register_fd: Some(host_register_fd),
    modify_fd: Some(host_modify_fd),
    unregister_fd: Some(host_unregister_fd),
};

unsafe extern "C" fn host_register_fd(host: *const clap_host, fd: i32, flags: u32) -> bool {
    // SAFETY: the adapter passes back the host it was created with.
    unsafe { recorder(host) }.fds.lock().push((fd, flags));
    true
}

unsafe extern "C" fn host_modify_fd(host: *const clap_host, fd: i32, flags: u32) -> bool {
    // SAFETY: the adapter passes back the host it was created with.
    let mut fds = unsafe { recorder(host) }.fds.lock();
    let Some(entry) = fds.iter_mut().find(|(registered, _)| *registered == fd) else {
        return false;
    };
    entry.1 = flags;
    true
}

unsafe extern "C" fn host_unregister_fd(host: *const clap_host, fd: i32) -> bool {
    // SAFETY: the adapter passes back the host it was created with.
    let mut fds = unsafe { recorder(host) }.fds.lock();
    let before = fds.len();
    fds.retain(|(registered, _)| *registered != fd);
    fds.len() < before
}

static HOST_PRESET_LOAD: clap_host_preset_load = clap_host_preset_load {
    on_error: Some(host_preset_on_error),
    loaded: Some(host_preset_loaded),
};

/// # Safety
///
/// `text` must be null or NUL-terminated.
unsafe fn optional_text(text: *const c_char) -> Option<String> {
    (!text.is_null()).then(|| {
        // SAFETY: non-null and NUL-terminated per the caller.
        unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned()
    })
}

unsafe extern "C" fn host_preset_on_error(
    host: *const clap_host,
    _location_kind: clap_preset_discovery_location_kind,
    location: *const c_char,
    load_key: *const c_char,
    _os_error: i32,
    _message: *const c_char,
) {
    // SAFETY: the adapter passes back its host, and strings that are null or
    // NUL-terminated.
    unsafe {
        recorder(host).preset_reports.lock().push(format!(
            "error {:?} {:?}",
            optional_text(location),
            optional_text(load_key)
        ));
    }
}

unsafe extern "C" fn host_preset_loaded(
    host: *const clap_host,
    _location_kind: clap_preset_discovery_location_kind,
    location: *const c_char,
    load_key: *const c_char,
) {
    // SAFETY: as `host_preset_on_error`.
    unsafe {
        recorder(host).preset_reports.lock().push(format!(
            "loaded {:?} {:?}",
            optional_text(location),
            optional_text(load_key)
        ));
    }
}

/// An instance in the host's hands: the `clap_plugin` `factory_create_plugin` returns,
/// reading as the state behind it. Dropping it frees an instance the test never destroyed.
pub(super) struct Hosted(*const clap_plugin);

impl Hosted {
    pub(super) fn new(instance: Box<PluginInstanceState>) -> Self {
        Self(instance.into_host())
    }

    /// The `clap_plugin` the host passes to every callback.
    pub(super) fn plugin(&self) -> *const clap_plugin {
        self.0
    }
}

impl std::ops::Deref for Hosted {
    type Target = PluginInstanceState;

    fn deref(&self) -> &PluginInstanceState {
        // SAFETY: `into_host` returned the pointer and it is reclaimed only by `drop` or
        // `destroy`, both of which end this handle.
        unsafe { PluginInstanceState::from_plugin(self.0) }.expect("a hosted instance")
    }
}

impl Drop for Hosted {
    fn drop(&mut self) {
        // SAFETY: the pointer `into_host` returned, reclaimed once: `destroy` forgets the
        // handle instead of dropping it.
        drop(unsafe { PluginInstanceState::reclaim(self.0) });
    }
}

/// An instance of the registration's first plugin as `factory_create_plugin` makes it,
/// not yet initialised. A null `host` stands for a host the test never calls.
pub(super) fn create(registration: &'static EntryRegistration, host: *const clap_host) -> Hosted {
    create_named(registration, host, None)
}

/// [`create`] for a host that gave `clap_host_name` as its `clap_host.name`.
pub(super) fn create_named(
    registration: &'static EntryRegistration,
    host: *const clap_host,
    clap_host_name: Option<&str>,
) -> Hosted {
    let (context, writer) = HostContext::detect_current(clap_host_name);
    Hosted::new(
        PluginInstanceState::new(
            registration,
            0,
            host,
            clap_host_name.map(str::to_string),
            context,
            writer,
            false,
        )
        .expect("test plugin instance"),
    )
}

/// [`create`], then `plugin.init`.
pub(super) fn create_initialized(
    registration: &'static EntryRegistration,
    host: *const clap_host,
) -> Hosted {
    let instance = create(registration, host);
    // SAFETY: the instance's own `clap_plugin`.
    assert!(unsafe { plugin_init(instance.plugin()) });
    instance
}

/// The vtable `plugin.get_extension` answers `id` with, as `T`.
pub(super) fn extension<T>(instance: &Hosted, id: &CStr) -> Option<&'static T> {
    // SAFETY: the instance's own `clap_plugin` and a NUL-terminated ID.
    let pointer = unsafe { plugin_get_extension(instance.plugin(), id.as_ptr()) };
    // SAFETY: the adapter answers each ID with the static vtable of that extension, which
    // the test names as `T`.
    unsafe { pointer.cast::<T>().as_ref() }
}

/// `plugin.destroy`, which takes the instance back from the "host".
pub(super) fn destroy(instance: Hosted) {
    let plugin = instance.plugin();
    std::mem::forget(instance);
    // SAFETY: the hosted instance's `clap_plugin`, destroyed once: the handle that would
    // have freed it was forgotten.
    unsafe { plugin_destroy(plugin) };
}

pub(super) const PLUGIN_ID: &str = "dev.nova.test";

const DESCRIPTOR: PluginDescriptor = PluginDescriptor {
    id: PLUGIN_ID,
    name: "Nova Test",
    vendor: "Nova",
    url: "https://example.invalid",
    manual_url: "",
    support_url: "",
    version: "0.0.0",
    description: "",
    features: &[],
    auv2: None,
    vst3: None,
    lv2: None,
    aax: None,
};

/// What the general test plugin does and offers.
#[derive(Clone, Copy, Default)]
pub(super) struct Behaviour {
    pub(super) latency_changed_at_activate: bool,
    pub(super) requests_lifecycle_at_activate: bool,
    pub(super) requests_lifecycle_at_create: bool,
    pub(super) requests_ports_at_activate: bool,
    pub(super) requests_ports_at_create: bool,
    /// Asks the host for a main-thread callback from `host_extensions_ready`.
    pub(super) requests_callback_when_ready: bool,
    pub(super) without_latency: bool,
    pub(super) with_gui: bool,
    pub(super) with_state: bool,
    pub(super) with_preset_load: bool,
    /// The active processor panics in `stop_processing`.
    pub(super) panics_in_stop_processing: bool,
    /// Has the parameters of [`TwoParams`] instead of none.
    pub(super) with_params: bool,
    /// Has the meter and curves of [`Metered`] instead (and no parameters).
    pub(super) metered: bool,
    /// Has [`KEYSWITCHES`] and no note names.
    pub(super) with_keyswitches: bool,
    /// Logs [`MAIN_THREAD_WARNING`] from `on_main_thread`.
    pub(super) warns_on_main_thread: bool,
    /// Has one note input port that maps this many MIDI channels.
    pub(super) note_input_channels: Option<u8>,
    /// Has one note output port.
    pub(super) with_note_output: bool,
    /// `deactivate` fails, consuming the processor.
    pub(super) fails_deactivate: bool,
    /// Has one audio port, a 9.1.6 output ([`NineOneSixOutput`]).
    pub(super) nine_one_six_output: bool,
}

/// What one [`plugin`]'s instances were asked to do.
#[derive(Default)]
pub(super) struct PluginLog {
    pub(super) created: AtomicU32,
    pub(super) on_main_thread: AtomicU32,
    pub(super) destroyed: AtomicU32,
    pub(super) stop_processing: AtomicU32,
    /// The format each plugin was constructed with: `PluginInstanceContext::format`, then
    /// its host context's.
    pub(super) formats: Mutex<Vec<(LoadedFormat, LoadedFormat)>>,
    /// Calls with arguments, one line each.
    pub(super) calls: Mutex<Vec<String>>,
}

impl PluginLog {
    fn call(&self, line: String) {
        self.calls.lock().push(line);
    }

    pub(super) fn calls(&self) -> Vec<String> {
        self.calls.lock().clone()
    }
}

/// A registration for the test plugin with `behaviour`, kept for the life of the test
/// process as registrations are, and the log of its instances.
pub(super) fn plugin(behaviour: Behaviour) -> (&'static EntryRegistration, Arc<PluginLog>) {
    let log = Arc::new(PluginLog::default());
    let entry: &'static TestEntry = Box::leak(Box::new(TestEntry {
        behaviour,
        log: log.clone(),
    }));
    (Box::leak(Box::new(EntryRegistration::new(entry))), log)
}

struct TestEntry {
    behaviour: Behaviour,
    log: Arc<PluginLog>,
}

impl PluginEntry for TestEntry {
    fn log_config(&'static self) -> Option<&'static LogConfig> {
        None
    }

    fn plugin_factory(&self) -> Option<&dyn PluginFactory> {
        Some(self)
    }
}

impl PluginFactory for TestEntry {
    fn plugin_count(&self) -> u32 {
        1
    }

    fn plugin_descriptor(&self, index: u32) -> Option<PluginDescriptor> {
        (index == 0).then_some(DESCRIPTOR)
    }

    fn create_plugin(
        &self,
        plugin_id: &str,
        context: PluginInstanceContext,
    ) -> Option<Box<dyn PluginInstance>> {
        self.log.created.fetch_add(1, Ordering::Relaxed);
        self.log
            .formats
            .lock()
            .push((context.format, context.host_context.plugin_format));
        if self.behaviour.requests_lifecycle_at_create {
            context.host_lifecycle.request_restart();
            context.host_lifecycle.request_process();
            context.host_lifecycle.request_callback();
        }
        if self.behaviour.requests_ports_at_create {
            // The proxies are inert until `plugin.init` has frozen the capabilities.
            assert!(
                !context
                    .host_audio_ports
                    .is_rescan_flag_supported(nova_plugin_api::AudioPortsRescanFlags::NAMES)
            );
            context
                .host_audio_ports
                .rescan(nova_plugin_api::AudioPortsRescanFlags::NAMES);
            assert_eq!(
                context.host_note_ports.supported_dialects(),
                NoteDialects::default()
            );
            context
                .host_note_ports
                .rescan(nova_plugin_api::NotePortsRescanFlags::NAMES);
        }
        (plugin_id == PLUGIN_ID).then(|| {
            Box::new(TestPlugin {
                behaviour: self.behaviour,
                extensions: Arc::new(TestExtensions(
                    self.log.clone(),
                    context.host_params.clone(),
                    context.host_state.clone(),
                )),
                log: self.log.clone(),
                host_lifecycle: context.host_lifecycle,
                host_audio_ports: context.host_audio_ports,
                host_note_ports: context.host_note_ports,
            }) as Box<dyn PluginInstance>
        })
    }
}

struct TestPlugin {
    behaviour: Behaviour,
    extensions: Arc<TestExtensions>,
    log: Arc<PluginLog>,
    host_lifecycle: Arc<dyn HostLifecycle>,
    host_audio_ports: Arc<dyn HostAudioPorts>,
    host_note_ports: Arc<dyn HostNotePorts>,
}

impl PluginInstance for TestPlugin {
    fn initialize_processor(&mut self) -> PluginResult<Box<dyn InactiveProcessor>> {
        Ok(Box::new(TestProcessor))
    }

    fn activate(
        &mut self,
        _context: ActivateContext,
        _processor: Box<dyn InactiveProcessor>,
    ) -> PluginResult<ActivateResult> {
        if self.behaviour.requests_lifecycle_at_activate {
            self.host_lifecycle.request_restart();
            self.host_lifecycle.request_process();
            self.host_lifecycle.request_callback();
        }
        if self.behaviour.requests_ports_at_activate {
            assert!(
                self.host_audio_ports
                    .is_rescan_flag_supported(nova_plugin_api::AudioPortsRescanFlags::NAMES)
            );
            self.host_audio_ports
                .rescan(nova_plugin_api::AudioPortsRescanFlags::NAMES);
            assert_eq!(
                self.host_note_ports.supported_dialects(),
                NoteDialects::NOTE
            );
            self.host_note_ports
                .rescan(nova_plugin_api::NotePortsRescanFlags::NAMES);
        }
        Ok(ActivateResult {
            processor: Box::new(StoppableProcessor {
                panics: self.behaviour.panics_in_stop_processing,
                log: self.log.clone(),
            }),
            notifications: ActivateNotifications {
                latency_changed: self.behaviour.latency_changed_at_activate,
            },
        })
    }

    fn deactivate(
        &mut self,
        _processor: Box<dyn ActiveProcessor>,
    ) -> PluginResult<Box<dyn InactiveProcessor>> {
        if self.behaviour.fails_deactivate {
            return Err(nova_plugin_api::PluginError::Message(
                "deactivate failed".into(),
            ));
        }
        Ok(Box::new(TestProcessor))
    }

    fn host_extensions_ready(&mut self) {
        if self.behaviour.requests_callback_when_ready {
            self.host_lifecycle.request_callback();
        }
    }

    fn destroy(&mut self) {
        self.log.destroyed.fetch_add(1, Ordering::Relaxed);
    }

    fn on_main_thread(&mut self) {
        self.log.on_main_thread.fetch_add(1, Ordering::Relaxed);
        if self.behaviour.warns_on_main_thread {
            // What Nova's logger does with a warning it writes.
            nova_log::forward(
                &log::Record::builder()
                    .level(log::Level::Warn)
                    .args(format_args!("{MAIN_THREAD_WARNING}"))
                    .build(),
            );
        }
    }

    fn params(&self) -> Arc<dyn PluginParamsQuery> {
        if self.behaviour.metered {
            Arc::new(Metered)
        } else if self.behaviour.with_params {
            Arc::new(TwoParams)
        } else {
            Arc::new(NoParams)
        }
    }

    fn note_ports(&self) -> Option<Arc<dyn PluginNotePortsExtension>> {
        let ports = TestNotePorts {
            input_channels: self.behaviour.note_input_channels,
            output: self.behaviour.with_note_output,
        };
        (ports.input_channels.is_some() || ports.output)
            .then(|| Arc::new(ports) as Arc<dyn PluginNotePortsExtension>)
    }

    fn latency(&self) -> Option<Arc<dyn PluginLatencyExtension>> {
        (!self.behaviour.without_latency)
            .then(|| self.extensions.clone() as Arc<dyn PluginLatencyExtension>)
    }

    fn gui(&self) -> Option<Arc<dyn PluginGuiExtension>> {
        self.behaviour
            .with_gui
            .then(|| self.extensions.clone() as Arc<dyn PluginGuiExtension>)
    }

    fn state(&self) -> Option<Arc<dyn PluginStateExtension>> {
        self.behaviour
            .with_state
            .then(|| self.extensions.clone() as Arc<dyn PluginStateExtension>)
    }

    fn preset_load(&self) -> Option<Arc<dyn PluginPresetLoadExtension>> {
        self.behaviour
            .with_preset_load
            .then(|| self.extensions.clone() as Arc<dyn PluginPresetLoadExtension>)
    }

    fn automation_state(&self) -> Option<Arc<dyn nova_plugin_api::PluginAutomationStateExtension>> {
        Some(self.extensions.clone())
    }

    fn param_indication(&self) -> Option<Arc<dyn nova_plugin_api::PluginParamIndicationExtension>> {
        Some(self.extensions.clone())
    }

    fn audio_ports(&self) -> Option<Arc<dyn nova_plugin_api::PluginAudioPortsExtension>> {
        self.behaviour
            .nine_one_six_output
            .then(|| Arc::new(NineOneSixOutput) as _)
    }

    fn surround(&self) -> Option<Arc<dyn nova_plugin_api::PluginSurroundExtension>> {
        self.behaviour
            .nine_one_six_output
            .then(|| Arc::new(NineOneSixOutput) as _)
    }

    fn keyswitches(&self) -> Option<Arc<dyn nova_plugin_api::PluginKeyswitchExtension>> {
        self.behaviour
            .with_keyswitches
            .then(|| self.extensions.clone() as Arc<dyn nova_plugin_api::PluginKeyswitchExtension>)
    }
}

/// The general test plugin's note ports: at most one each way.
struct TestNotePorts {
    input_channels: Option<u8>,
    output: bool,
}

impl TestNotePorts {
    pub(super) const INPUT_ID: u32 = 10;
    pub(super) const OUTPUT_ID: u32 = 20;
}

impl PluginNotePortsExtension for TestNotePorts {
    fn note_port_count(&self, is_input: bool) -> u32 {
        u32::from(if is_input {
            self.input_channels.is_some()
        } else {
            self.output
        })
    }

    fn note_port_info(&self, index: u32, is_input: bool) -> Option<nova_plugin_api::NotePortInfo> {
        if index != 0 {
            return None;
        }
        let port = |id, midi_channels| nova_plugin_api::NotePortInfo {
            id,
            supported_dialects: NoteDialects::MIDI,
            preferred_dialect: NoteDialects::MIDI,
            name: String::new(),
            midi_channels,
        };
        if is_input {
            self.input_channels
                .map(|channels| port(Self::INPUT_ID, channels))
        } else {
            self.output.then(|| port(Self::OUTPUT_ID, 1))
        }
    }
}

/// What `Behaviour::warns_on_main_thread` logs.
pub(super) const MAIN_THREAD_WARNING: &str = "test plugin: a warning from the main thread";

/// The ID of the general test plugin's note output port.
pub(super) const NOTE_OUTPUT_ID: u32 = TestNotePorts::OUTPUT_ID;

/// A processor, active or not, that does nothing.
pub(super) struct TestProcessor;

impl InactiveProcessor for TestProcessor {
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
        self
    }

    fn flush_params(&mut self, _context: ParamFlushContext<'_>) -> PluginResult<()> {
        Ok(())
    }
}

impl ActiveProcessor for TestProcessor {
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
        self
    }

    fn process(&mut self, _context: ProcessContext<'_>) -> PluginResult<ProcessStatus> {
        Ok(ProcessStatus::Continue)
    }

    fn flush_params(&mut self, _context: ParamFlushContext<'_>) -> PluginResult<()> {
        Ok(())
    }
}

/// The general test plugin's active processor: counts `stop_processing` and panics there
/// on request.
struct StoppableProcessor {
    panics: bool,
    log: Arc<PluginLog>,
}

impl ActiveProcessor for StoppableProcessor {
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
        self
    }

    fn stop_processing(&mut self) {
        self.log.stop_processing.fetch_add(1, Ordering::Relaxed);
        assert!(
            !self.panics,
            "test plugin: stop_processing panicked on request"
        );
    }

    fn process(&mut self, _context: ProcessContext<'_>) -> PluginResult<ProcessStatus> {
        Ok(ProcessStatus::Continue)
    }

    fn flush_params(&mut self, _context: ParamFlushContext<'_>) -> PluginResult<()> {
        Ok(())
    }
}
