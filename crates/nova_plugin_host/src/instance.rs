//! A hosted plugin instance: the main-thread half.

use std::ffi::{CStr, CString, c_char, c_void};
use std::marker::PhantomData;
use std::path::Path;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use clap_sys::ext::audio_ports::{
    CLAP_EXT_AUDIO_PORTS, clap_audio_port_info, clap_plugin_audio_ports,
};
use clap_sys::ext::latency::{CLAP_EXT_LATENCY, clap_plugin_latency};
use clap_sys::ext::note_ports::{CLAP_EXT_NOTE_PORTS, clap_note_port_info, clap_plugin_note_ports};
use clap_sys::ext::params::{CLAP_EXT_PARAMS, clap_param_info, clap_plugin_params};
use clap_sys::ext::render::{
    CLAP_EXT_RENDER, CLAP_RENDER_OFFLINE, CLAP_RENDER_REALTIME, clap_plugin_render,
};
use clap_sys::ext::state::{CLAP_EXT_STATE, clap_plugin_state};
use clap_sys::ext::tail::{CLAP_EXT_TAIL, clap_plugin_tail};
use clap_sys::ext::thread_pool::CLAP_EXT_THREAD_POOL;
use clap_sys::ext::timer_support::{CLAP_EXT_TIMER_SUPPORT, clap_plugin_timer_support};
use clap_sys::plugin::clap_plugin;
use clap_sys::stream::{clap_istream, clap_ostream};
use nova_graph::EventBuffer;
use nova_sync::SpscRing;

use crate::error::{HostError, accepted};
use crate::events::{InputList, OutputSink, ParamOut, RawEvent, param_event};
use crate::host::{HostBox, HostInfo, HostRequest, HostShared, flag};
use crate::io::Precision;
use crate::library::{ClapDescriptor, ClapLibrary};
use crate::limits::{self, MAX_PORTS};
use crate::params::ParamInfo;
use crate::processor::{ClapProcessor, ProcessorSetup};
use crate::quirks::ParamCookies;
use crate::strings::{fixed_text, text};

/// Main-thread parameter changes queued for the audio thread, and plugin-side changes
/// queued back.
pub(crate) const PARAM_QUEUE: usize = 1024;

/// Parameters read from a plugin at most (a garbage count would loop for hours).
const MAX_PARAMS: u32 = 1 << 20;
/// Entries of other lists (port configurations, remote-control pages, note names) read at
/// most.
pub(crate) const MAX_LISTED: u32 = 1 << 16;

/// The plugin pointer and everything it points into, shared by the instance and its
/// processor; destroying the plugin waits for both.
pub(crate) struct PluginHandle {
    pub(crate) plugin: *const clap_plugin,
    pub(crate) shared: Box<HostShared>,
    _host: Box<HostBox>,
    /// The library the plugin came from, kept loaded while it lives; preset discovery
    /// reads it too.
    pub(crate) library: ClapLibrary,
    pub(crate) active: AtomicBool,
    pub(crate) processing: AtomicBool,
    /// The processor was dropped off the main thread: deactivating (a main-thread call)
    /// is left to the instance ([`settle`](Self::settle)).
    deactivation_owed: AtomicBool,
}

// SAFETY: the plugin is only called as CLAP's threading rules allow: main-thread calls from
// the !Send instance on the thread that created it, audio-thread calls from the processor
// (one at a time, `&mut self`), which leaves deactivation to the instance when it is
// dropped on another thread ([`PluginHandle::release_processor`]).
unsafe impl Send for PluginHandle {}
// SAFETY: as above; shared state is atomics.
unsafe impl Sync for PluginHandle {}

impl PluginHandle {
    pub(crate) fn extension<T>(&self, id: &CStr) -> Option<&T> {
        // SAFETY: a live plugin; get_extension is callable from any thread.
        let get = unsafe { (*self.plugin).get_extension }?;
        // SAFETY: `get_extension` is callable from any thread; the ID is a NUL-terminated string
        // that outlives the call.
        let pointer = unsafe { get(self.plugin, id.as_ptr()) } as *const T;
        // SAFETY: the plugin returns a static extension struct of the type the ID names.
        unsafe { pointer.as_ref() }
    }

    /// The processor is going. On the main thread the plugin is stopped and deactivated
    /// at once. On any other, only stopped (an audio-thread call the dropping thread
    /// stands in for): the instance deactivates it the next time it is used.
    pub(crate) fn release_processor(&self) {
        if self.shared.is_main_thread() {
            self.stop_and_deactivate();
        } else {
            self.stop();
            self.deactivation_owed.store(true, Ordering::Release);
        }
    }

    /// Main thread: deactivates a plugin whose processor was dropped on another thread.
    pub(crate) fn settle(&self) {
        if self.deactivation_owed.swap(false, Ordering::AcqRel) {
            self.stop_and_deactivate();
        }
    }

    /// Stops processing (if started) and deactivates (if active).
    pub(crate) fn stop_and_deactivate(&self) {
        self.stop();
        if self.active.swap(false, Ordering::AcqRel)
            // SAFETY: `plugin` stays valid until `destroy`, which only `Drop` calls.
            && let Some(deactivate) = unsafe { (*self.plugin).deactivate }
        {
            // SAFETY: the plugin was active.
            unsafe { deactivate(self.plugin) };
        }
    }

    fn stop(&self) {
        if self.processing.swap(false, Ordering::AcqRel)
            // SAFETY: `plugin` stays valid until `destroy`, which only `Drop` calls.
            && let Some(stop) = unsafe { (*self.plugin).stop_processing }
        {
            // SAFETY: processing was started and not stopped; the audio thread is done
            // with the plugin, and this thread stands in for it.
            crate::quirks::as_the_audio_thread(|| unsafe { stop(self.plugin) });
        }
    }
}

impl Drop for PluginHandle {
    fn drop(&mut self) {
        if !self.shared.is_main_thread() {
            // The instance went first and the processor was dropped elsewhere: nothing is
            // left on the main thread to hand the plugin to.
            log::warn!(
                target: "nova_plugin_host::threads",
                "a plugin is deactivated and destroyed off the main thread: drop its \
                 processor before its instance, or on the main thread"
            );
        }
        self.stop_and_deactivate();
        // SAFETY: the last user is gone; destroy is the final call.
        if let Some(destroy) = unsafe { (*self.plugin).destroy } {
            // SAFETY: the handle is being dropped, so neither the instance nor a processor can call
            // the plugin again; it was stopped and deactivated above.
            unsafe { destroy(self.plugin) };
        }
    }
}

/// A port of the plugin's audio I/O.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioPortInfo {
    /// The port's stable ID.
    pub id: u32,
    /// Display name.
    pub name: String,
    /// Channel count.
    pub channels: u32,
    /// `CLAP_AUDIO_PORT_*` flags.
    pub flags: u32,
    /// `"mono"`, `"stereo"`, `"surround"`, `"ambisonic"`, or empty.
    pub port_type: String,
    /// Whether this is the main port on its side (`CLAP_AUDIO_PORT_IS_MAIN`).
    pub is_main: bool,
}

/// A note port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotePortInfo {
    /// The port's stable ID.
    pub id: u32,
    /// Display name.
    pub name: String,
    /// `CLAP_NOTE_DIALECT_*` flags.
    pub supported_dialects: u32,
    /// The one `CLAP_NOTE_DIALECT_*` flag the plugin would rather use.
    pub preferred_dialect: u32,
}

/// How long a hosted plugin keeps sounding after its input stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Tail {
    /// Silent as soon as the input is.
    None,
    /// Silent this many samples after the input is.
    Samples(u32),
    /// Never silent on its own.
    Infinite,
}

impl Tail {
    /// The tail as CLAP's `tail.get` reports it: in samples, `INT32_MAX` for an infinite
    /// one (for passing a hosted plugin's tail on to the outer host).
    pub fn clap_frames(self) -> u32 {
        match self {
            Self::None => 0,
            Self::Samples(samples) => samples,
            Self::Infinite => i32::MAX as u32,
        }
    }
}

/// A CLAP plugin loaded into this process.
///
/// It lives on the thread that created it, which is its main thread (`!Send`): every
/// method here is a main-thread call. [`activate`](Self::activate) returns the
/// [`ClapProcessor`] for the audio thread, which is also a graph node; dropping the
/// processor (or passing it to [`deactivate`](Self::deactivate)) deactivates the plugin.
/// Call [`poll`](Self::poll) regularly (from a timer, ~30-60 Hz) to run the plugin's
/// main-thread callbacks and timers and to hear what it asked for.
pub struct ClapInstance {
    pub(crate) handle: Arc<PluginHandle>,
    descriptor: ClapDescriptor,
    pub(crate) params_in: Arc<SpscRing<(u32, f64)>>,
    pub(crate) params_out: Arc<SpscRing<ParamOut>>,
    pub(crate) gui: Option<crate::gui::GuiState>,
    activation: Option<(f64, u32, u32)>,
    precision: Precision,
    timers_due: Vec<u32>,
    /// Plugin-side events from a main-thread flush.
    flush_events: EventBuffer,
    stall_timeout: std::time::Duration,
    _main_thread: PhantomData<*const ()>,
}

impl ClapInstance {
    /// Creates and initialises plugin `plugin_id` from a loaded library.
    ///
    /// # Errors
    ///
    /// - [`HostError::Scan`] if the library's factory or descriptors can't be read.
    /// - [`HostError::UnknownPlugin`] if the library has no plugin with this ID.
    /// - [`HostError::InvalidArgument`] if the ID contains a NUL.
    /// - [`HostError::CreateFailed`] if the factory can't create it.
    /// - [`HostError::InitFailed`] if `plugin.init` fails.
    pub fn new(library: &ClapLibrary, plugin_id: &str, info: &HostInfo) -> Result<Self, HostError> {
        let descriptor = library
            .descriptors()?
            .into_iter()
            .find(|descriptor| descriptor.id == plugin_id)
            .ok_or_else(|| HostError::UnknownPlugin(plugin_id.into()))?;
        let factory = library.factory()?;
        let create = factory
            .create_plugin
            .ok_or_else(|| HostError::CreateFailed(plugin_id.into()))?;
        let shared = Box::new(HostShared::new());
        let host = HostBox::new(info, &*shared);
        let id = CString::new(plugin_id)
            .map_err(|_| HostError::InvalidArgument("plugin ID contains NUL".into()))?;
        // SAFETY: a valid factory and host; the host box outlives the plugin (both in the
        // handle, destroyed plugin first).
        let plugin = unsafe { create(factory, &host.clap, id.as_ptr()) };
        if plugin.is_null() {
            return Err(HostError::CreateFailed(plugin_id.into()));
        }
        shared
            .plugin
            .store(plugin as *mut clap_plugin, Ordering::Release);
        let handle = Arc::new(PluginHandle {
            plugin,
            shared,
            _host: host,
            library: library.clone(),
            active: AtomicBool::new(false),
            processing: AtomicBool::new(false),
            deactivation_owed: AtomicBool::new(false),
        });
        // SAFETY: a freshly created plugin; init is the first call.
        let initialised = unsafe { (*plugin).init }.is_some_and(|init| unsafe { init(plugin) });
        if !initialised {
            // Dropping the handle destroys the plugin, as CLAP asks after a failed init.
            return Err(HostError::InitFailed);
        }
        Ok(Self {
            handle,
            descriptor,
            params_in: Arc::new(SpscRing::new(PARAM_QUEUE)),
            params_out: Arc::new(SpscRing::new(PARAM_QUEUE)),
            gui: None,
            activation: None,
            precision: Precision::F32,
            timers_due: Vec::new(),
            flush_events: EventBuffer::default(),
            stall_timeout: crate::fault::DEFAULT_STALL_TIMEOUT,
            _main_thread: PhantomData,
        })
    }

    /// Loads the file and creates `plugin_id` from it.
    ///
    /// # Errors
    ///
    /// [`HostError::Scan`] if [`ClapLibrary::load`] fails; otherwise as [`new`](Self::new).
    pub fn load(path: &Path, plugin_id: &str, info: &HostInfo) -> Result<Self, HostError> {
        Self::new(&ClapLibrary::load(path)?, plugin_id, info)
    }

    /// The plugin's descriptor.
    pub fn descriptor(&self) -> &ClapDescriptor {
        &self.descriptor
    }

    pub(crate) fn extension<T>(&self, id: &CStr) -> Option<&T> {
        self.assert_main_thread();
        self.handle.extension(id)
    }

    /// Every main-thread call into the plugin goes through here or
    /// [`extension`](Self::extension).
    pub(crate) fn plugin(&self) -> *const clap_plugin {
        self.assert_main_thread();
        self.handle.plugin
    }

    /// The host's half of CLAP's thread rules, in debug builds: instance calls are
    /// `[main-thread]`, which the `!Send` type guarantees except from inside a node's
    /// `process` running on the main thread (an application calling the instance from
    /// its audio callback).
    fn assert_main_thread(&self) {
        debug_assert!(
            crate::threads::obeys(&self.handle.shared, crate::threads::ThreadRule::Main),
            "a main-thread call into {} from the audio thread",
            self.descriptor.name
        );
    }

    /// Whether the plugin is active: a [`ClapProcessor`] from
    /// [`activate`](Self::activate) is alive.
    pub fn is_active(&self) -> bool {
        self.handle.settle();
        self.handle.active.load(Ordering::Acquire)
    }

    /// The note dialects this host offers (`CLAP_NOTE_DIALECT_*`; CLAP, MIDI and MIDI 2.0
    /// by default). Plugins ask at activation.
    pub fn set_note_dialects(&self, dialects: u32) {
        self.handle
            .shared
            .dialects
            .store(dialects, Ordering::Relaxed);
    }

    /// Activates the plugin for `sample_rate` and blocks of `min_block..=max_block`, and
    /// returns its audio-thread half. Allocates the processor's buffers here, not on the
    /// audio thread.
    ///
    /// # Errors
    ///
    /// - [`HostError::Active`] if it is already active.
    /// - [`HostError::InvalidArgument`] for a sample rate or `max_block` out of range.
    /// - [`HostError::Misbehaved`] if its audio ports or its latency are out of bounds
    ///   (it is deactivated again for a bad latency).
    /// - [`HostError::Refused`] if it has no `activate` or refuses it.
    pub fn activate(
        &mut self,
        sample_rate: f64,
        min_block: u32,
        max_block: u32,
    ) -> Result<ClapProcessor, HostError> {
        if self.is_active() {
            return Err(HostError::Active);
        }
        limits::check_format(sample_rate, max_block)?;
        let inputs = self.checked_channels(true)?;
        let outputs = self.checked_channels(false)?;
        let activate =
            // SAFETY: reads a field of the plugin's vtable on the main thread; the plugin lives
            // until this instance drops.
            unsafe { (*self.plugin()).activate }.ok_or(HostError::Refused("activate"))?;
        // On the main thread, so a request never waits for the pool to start.
        #[cfg(any(unix, windows))]
        crate::thread_pool::start_for(
            self.extension(CLAP_EXT_THREAD_POOL),
            f64::from(max_block) / sample_rate,
        );
        // latency.changed is allowed only while this runs.
        let activating = crate::threads::Activating::enter();
        // SAFETY: inactive, on the main thread.
        let activated = unsafe {
            activate(
                self.plugin(),
                sample_rate,
                min_block.min(max_block),
                max_block,
            )
        };
        drop(activating);
        if !activated {
            return Err(HostError::Refused("activate"));
        }
        self.handle.active.store(true, Ordering::Release);
        self.activation = Some((sample_rate, min_block, max_block));
        let latency = limits::check_latency(self.query_latency().unwrap_or(0), sample_rate)
            .inspect_err(|_| self.handle.stop_and_deactivate())?;
        self.handle.shared.faults.reset_overrun();
        // Changes made while inactive were flushed already; anything queued for an old
        // processor is stale.
        while self.params_in.pop().is_some() {}
        let mut processor = ClapProcessor::new(
            self.handle.clone(),
            self.params_in.clone(),
            self.params_out.clone(),
            ProcessorSetup {
                inputs,
                outputs,
                sample_rate,
                max_block: max_block as usize,
                latency,
                precision: self.precision,
            },
        );
        processor.name = self.descriptor.name.clone();
        processor.cookies = self.cookies();
        processor.set_tail_extension(
            self.extension::<clap_plugin_tail>(CLAP_EXT_TAIL)
                .map(|tail| tail as *const clap_plugin_tail),
        );
        Ok(processor)
    }

    /// Deactivates the plugin, taking back its processor (stopped first if it was
    /// processing). Dropping the processor does the same.
    ///
    /// # Errors
    ///
    /// [`HostError::ForeignProcessor`] if the processor belongs to another instance (it
    /// is dropped all the same, deactivating that one).
    pub fn deactivate(&mut self, processor: ClapProcessor) -> Result<(), HostError> {
        if !Arc::ptr_eq(&processor.handle, &self.handle) {
            return Err(HostError::ForeignProcessor);
        }
        drop(processor);
        Ok(())
    }

    /// Whether every audio port takes 64-bit buffers (`CLAP_AUDIO_PORT_SUPPORTS_64BITS`).
    pub fn supports_double_precision(&self) -> bool {
        use clap_sys::ext::audio_ports::CLAP_AUDIO_PORT_SUPPORTS_64BITS;
        let ports: Vec<AudioPortInfo> = self
            .audio_ports(true)
            .into_iter()
            .chain(self.audio_ports(false))
            .collect();
        !ports.is_empty()
            && ports
                .iter()
                .all(|port| port.flags & CLAP_AUDIO_PORT_SUPPORTS_64BITS != 0)
    }

    /// Whether some port would rather have 64-bit buffers (`CLAP_AUDIO_PORT_PREFERS_64BITS`).
    pub fn prefers_double_precision(&self) -> bool {
        use clap_sys::ext::audio_ports::CLAP_AUDIO_PORT_PREFERS_64BITS;
        self.audio_ports(true)
            .into_iter()
            .chain(self.audio_ports(false))
            .any(|port| port.flags & CLAP_AUDIO_PORT_PREFERS_64BITS != 0)
    }

    /// The buffers the next activation hands the plugin.
    /// `F64` needs [`supports_double_precision`](Self::supports_double_precision).
    ///
    /// # Errors
    ///
    /// [`HostError::Active`] if the plugin is active; [`HostError::Unsupported`] for `F64`
    /// when not every port takes 64-bit buffers.
    pub fn set_precision(&mut self, precision: Precision) -> Result<(), HostError> {
        if self.is_active() {
            return Err(HostError::Active);
        }
        if precision == Precision::F64 && !self.supports_double_precision() {
            return Err(HostError::Unsupported("64-bit audio ports"));
        }
        self.precision = precision;
        Ok(())
    }

    /// The buffer precision the next activation uses ([`Precision::F32`] by default).
    pub fn precision(&self) -> Precision {
        self.precision
    }

    /// The `(sample_rate, min_block, max_block)` of the current activation.
    pub fn activation(&self) -> Option<(f64, u32, u32)> {
        self.is_active().then_some(self.activation).flatten()
    }

    /// The channel count of every audio port on one side, refusing a plugin whose ports
    /// can't be trusted: the processor hands it exactly one buffer per counted port, so a
    /// port it can't describe, or absurd counts, would make it read past what it's given.
    fn checked_channels(&self, input: bool) -> Result<Vec<u32>, HostError> {
        use crate::Misbehavior;
        let Some(ports) = self.extension::<clap_plugin_audio_ports>(CLAP_EXT_AUDIO_PORTS) else {
            return Ok(Vec::new());
        };
        let (Some(count), Some(get)) = (ports.count, ports.get) else {
            return Ok(Vec::new());
        };
        // SAFETY: main thread, inactive.
        let count = limits::check_port_count(input, unsafe { count(self.plugin(), input) })?;
        let channels = (0..count)
            .map(|index| {
                // SAFETY: zeroed is a valid (null-pointer) port info for the plugin to fill.
                let mut info: clap_audio_port_info = unsafe { std::mem::zeroed() };
                // SAFETY: main thread, a live plugin; `info` is a local the plugin fills during the
                // call.
                if !unsafe { get(self.plugin(), index, input, &mut info) } {
                    return Err(HostError::Misbehaved(Misbehavior::PortInfo {
                        input,
                        index,
                    }));
                }
                Ok(info.channel_count)
            })
            .collect::<Result<Vec<u32>, HostError>>()?;
        limits::check_ports(input, &channels)?;
        Ok(channels)
    }

    /// The plugin's audio ports on one side, main first (at most [`MAX_PORTS`]; ports it
    /// can't describe are left out).
    pub fn audio_ports(&self, input: bool) -> Vec<AudioPortInfo> {
        let Some(ports) = self.extension::<clap_plugin_audio_ports>(CLAP_EXT_AUDIO_PORTS) else {
            return Vec::new();
        };
        let (Some(count), Some(get)) = (ports.count, ports.get) else {
            return Vec::new();
        };
        // SAFETY: main thread, a live plugin; `audio_ports.count` takes no pointers.
        let count = unsafe { count(self.plugin(), input) }.min(MAX_PORTS);
        (0..count)
            .filter_map(|index| {
                // SAFETY: zeroed is a valid (null-pointer) port info for the plugin to fill.
                let mut info: clap_audio_port_info = unsafe { std::mem::zeroed() };
                // SAFETY: main thread, a live plugin; `info` is a local the plugin fills during the
                // call.
                unsafe { get(self.plugin(), index, input, &mut info) }.then(|| AudioPortInfo {
                    id: info.id,
                    name: fixed_text(&info.name),
                    channels: info.channel_count,
                    flags: info.flags,
                    port_type: text(info.port_type),
                    is_main: info.flags & clap_sys::ext::audio_ports::CLAP_AUDIO_PORT_IS_MAIN != 0,
                })
            })
            .collect()
    }

    /// The plugin's note ports on one side.
    pub fn note_ports(&self, input: bool) -> Vec<NotePortInfo> {
        let Some(ports) = self.extension::<clap_plugin_note_ports>(CLAP_EXT_NOTE_PORTS) else {
            return Vec::new();
        };
        let (Some(count), Some(get)) = (ports.count, ports.get) else {
            return Vec::new();
        };
        // SAFETY: main thread, a live plugin; `note_ports.count` takes no pointers.
        let count = unsafe { count(self.plugin(), input) }.min(MAX_PORTS);
        (0..count)
            .filter_map(|index| {
                // SAFETY: plain data for the plugin to fill.
                let mut info: clap_note_port_info = unsafe { std::mem::zeroed() };
                // SAFETY: main thread, a live plugin; `info` is a local the plugin fills during the
                // call.
                unsafe { get(self.plugin(), index, input, &mut info) }.then(|| NotePortInfo {
                    id: info.id,
                    name: fixed_text(&info.name),
                    supported_dialects: info.supported_dialects,
                    preferred_dialect: info.preferred_dialect,
                })
            })
            .collect()
    }

    /// The latency the plugin reports now (CLAP allows asking while active), in samples.
    pub fn query_latency(&self) -> Option<u32> {
        if !self.is_active() {
            return None;
        }
        let latency = self.extension::<clap_plugin_latency>(CLAP_EXT_LATENCY)?;
        // SAFETY: main thread, and active (checked above), which is when `latency.get` may be
        // called.
        Some(unsafe { (latency.get?)(self.plugin()) })
    }

    /// The plugin's tail: [`Tail::None`] without the tail extension (CLAP's "no tail");
    /// `None` only if the extension has no `get`.
    pub fn tail(&self) -> Option<Tail> {
        let Some(tail) = self.extension::<clap_plugin_tail>(CLAP_EXT_TAIL) else {
            return Some(Tail::None);
        };
        // SAFETY: `tail.get` is allowed on the main thread and takes only the live plugin.
        let samples = unsafe { (tail.get?)(self.plugin()) };
        Some(match samples {
            0 => Tail::None,
            samples if samples >= i32::MAX as u32 => Tail::Infinite,
            samples => Tail::Samples(samples),
        })
    }

    /// Tells the plugin whether it renders offline (faster or slower than real time),
    /// where it may use more expensive algorithms. Returns whether it accepted.
    pub fn set_offline(&self, offline: bool) -> bool {
        let Some(render) = self.extension::<clap_plugin_render>(CLAP_EXT_RENDER) else {
            return false;
        };
        let mode = if offline {
            CLAP_RENDER_OFFLINE
        } else {
            CLAP_RENDER_REALTIME
        };
        render
            .set
            // SAFETY: main thread, a live plugin; `render.set` takes the mode by value.
            .is_some_and(|set| unsafe { set(self.plugin(), mode) })
    }

    fn params_ext(&self) -> Option<&clap_plugin_params> {
        self.extension::<clap_plugin_params>(CLAP_EXT_PARAMS)
    }

    /// Every parameter the plugin declares, in its order.
    pub fn params(&self) -> Vec<ParamInfo> {
        self.raw_param_infos()
            .map(|info| ParamInfo::from_clap(&info))
            .collect()
    }

    /// Every parameter's cookie, for the events the host sends it.
    fn cookies(&self) -> ParamCookies {
        ParamCookies::new(
            self.raw_param_infos()
                .map(|info| (info.id, info.cookie as usize))
                .collect(),
        )
    }

    /// The plugin's own info for each parameter it declares, in its order.
    fn raw_param_infos(&self) -> impl Iterator<Item = clap_param_info> + '_ {
        let calls = self
            .params_ext()
            .and_then(|params| Some((params.count?, params.get_info?)));
        let count = match calls {
            // SAFETY: main thread, a live plugin; `params.count` takes no pointers.
            Some((count, _)) => unsafe { count(self.plugin()) }.min(MAX_PARAMS),
            None => 0,
        };
        (0..count).filter_map(move |index| {
            let (_, get_info) = calls?;
            // SAFETY: plain data for the plugin to fill.
            let mut info: clap_param_info = unsafe { std::mem::zeroed() };
            // SAFETY: main thread, a live plugin; `info` is a local the plugin fills during the
            // call.
            unsafe { get_info(self.plugin(), index, &mut info) }.then_some(info)
        })
    }

    /// One parameter's info by ID.
    pub fn param(&self, id: u32) -> Option<ParamInfo> {
        self.params().into_iter().find(|param| param.id == id)
    }

    /// A parameter's current value.
    pub fn param_value(&self, id: u32) -> Option<f64> {
        let params = self.params_ext()?;
        let mut value = 0.0;
        // SAFETY: main thread, a live plugin; `value` is a local the plugin writes during the call.
        unsafe { (params.get_value?)(self.plugin(), id, &mut value) }.then_some(value)
    }

    /// A value as the plugin displays it (`"-6.0 dB"`).
    pub fn param_to_text(&self, id: u32, value: f64) -> Option<String> {
        let params = self.params_ext()?;
        let mut buffer = [0 as c_char; 256];
        // SAFETY: main thread, a live plugin; the plugin writes at most `buffer.len()` bytes into
        // `buffer`, and the last byte is zeroed below in case it didn't terminate the text.
        let ok = unsafe {
            (params.value_to_text?)(
                self.plugin(),
                id,
                value,
                buffer.as_mut_ptr(),
                buffer.len() as u32,
            )
        };
        buffer[buffer.len() - 1] = 0;
        ok.then(|| fixed_text(&buffer))
    }

    /// The value for text a user typed, parsed by the plugin.
    pub fn text_to_param(&self, id: u32, text: &str) -> Option<f64> {
        let params = self.params_ext()?;
        let text = CString::new(text).ok()?;
        let mut value = 0.0;
        // SAFETY: main thread, a live plugin; `text` is NUL-terminated and, like `value`, outlives
        // the call.
        unsafe { (params.text_to_value?)(self.plugin(), id, text.as_ptr(), &mut value) }
            .then_some(value)
    }

    /// Sets a parameter. While active it reaches the plugin at the start of the
    /// processor's next block (lock-free); while inactive it is flushed now.
    ///
    /// # Errors
    ///
    /// - [`HostError::InvalidArgument`] for a non-finite value.
    /// - [`HostError::Refused`] while active, if the change queue is full.
    /// - [`HostError::Unsupported`] while inactive, if the plugin lacks `clap.params` or
    ///   `params.flush`.
    pub fn set_param(&mut self, id: u32, value: f64) -> Result<(), HostError> {
        if !value.is_finite() {
            return Err(HostError::InvalidArgument(format!(
                "{value} for parameter {id}"
            )));
        }
        if self.is_active() {
            accepted(
                self.params_in.push((id, value)),
                "queueing the parameter change (queue full)",
            )
        } else {
            self.flush(&[param_event(0, id, value)])
        }
    }

    /// `params.flush` with these events (inactive plugins only; active ones flush in
    /// `process`). Values the plugin sends back are reported by the next `poll`.
    fn flush(&mut self, events: &[RawEvent]) -> Result<(), HostError> {
        let params = self
            .params_ext()
            .ok_or(HostError::Unsupported("clap.params"))?;
        let flush = params.flush.ok_or(HostError::Unsupported("params.flush"))?;
        let mut events = events.to_vec();
        let cookies = self.cookies();
        events.iter_mut().for_each(|event| cookies.fill(event));
        let input = InputList::new(&events);
        let input_raw = input.raw();
        self.flush_events.clear();
        let mut sink = OutputSink {
            events: &mut self.flush_events,
            params: &self.params_out,
            offset: 0,
            frames: 1,
        };
        let output = sink.raw();
        // SAFETY: inactive, main thread; both lists outlive the call.
        unsafe { flush(self.plugin(), &input_raw, &output) };
        Ok(())
    }

    /// Whether the plugin saves and restores state (`clap.state`).
    pub fn has_state(&self) -> bool {
        self.extension::<clap_plugin_state>(CLAP_EXT_STATE)
            .is_some()
    }

    /// Saves the plugin's state.
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] if the plugin lacks `clap.state` or `state.save`;
    /// [`HostError::Refused`] if the save fails.
    pub fn save_state(&self) -> Result<Vec<u8>, HostError> {
        let state = self
            .extension::<clap_plugin_state>(CLAP_EXT_STATE)
            .ok_or(HostError::Unsupported("clap.state"))?;
        let save = state.save.ok_or(HostError::Unsupported("state.save"))?;
        // SAFETY: main thread, a live plugin; the stream outlives the call.
        save_to_bytes(|stream| unsafe { save(self.plugin(), stream) })
            .ok_or(HostError::Refused("state.save"))
    }

    /// Restores state saved by [`save_state`](Self::save_state) (by this plugin, possibly
    /// another version of it).
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] if the plugin lacks `clap.state` or `state.load`;
    /// [`HostError::Refused`] if it refuses the bytes.
    pub fn load_state(&mut self, bytes: &[u8]) -> Result<(), HostError> {
        let state = self
            .extension::<clap_plugin_state>(CLAP_EXT_STATE)
            .ok_or(HostError::Unsupported("clap.state"))?;
        let load = state.load.ok_or(HostError::Unsupported("state.load"))?;
        accepted(
            // SAFETY: main thread, a live plugin; the stream outlives the call.
            load_from_bytes(bytes, |stream| unsafe { load(self.plugin(), stream) }),
            "state.load",
        )
    }

    /// Runs the plugin's main-thread work and returns what it asked for since the last
    /// call: `on_main_thread` if it requested a callback, due timers, a parameter flush
    /// it requested while inactive, and every notification (restart, latency, rescans,
    /// state dirty, editor requests, parameter changes from its own editor).
    pub fn poll(&mut self) -> Vec<HostRequest> {
        self.handle.settle();
        let shared = &self.handle.shared;
        shared.audio_log.drain();
        if shared.take(flag::CALLBACK) != 0
            // SAFETY: reads a field of the plugin's vtable on the main thread; the plugin lives
            // until this instance drops.
            && let Some(on_main_thread) = unsafe { (*self.plugin()).on_main_thread }
        {
            // SAFETY: main thread, as requested.
            unsafe { on_main_thread(self.plugin()) };
        }
        self.timers_due.clear();
        shared.due_timers(Instant::now(), &mut self.timers_due);
        #[cfg(unix)]
        self.service_fds();
        if !self.timers_due.is_empty()
            && let Some(on_timer) = self
                .extension::<clap_plugin_timer_support>(CLAP_EXT_TIMER_SUPPORT)
                .and_then(|timers| timers.on_timer)
        {
            for id in &self.timers_due {
                // SAFETY: main thread; a timer the plugin registered.
                unsafe { on_timer(self.plugin(), *id) };
            }
        }
        let shared = &self.handle.shared;
        // PROCESS is the processor's (it wakes a sleeping plugin).
        let flags = shared.take(!(flag::CALLBACK | flag::PROCESS));
        if flags & flag::FLUSH != 0 && !self.is_active() {
            // A plugin without params.flush asked for nothing this host can do.
            let _ = self.flush(&[]);
        }
        let shared = &self.handle.shared;
        let mut requests = Vec::new();
        let mut when = |bit: u32, request: HostRequest| {
            if flags & bit != 0 {
                requests.push(request);
            }
        };
        when(flag::RESTART, HostRequest::Restart);
        when(flag::LATENCY, HostRequest::LatencyChanged);
        when(flag::TAIL, HostRequest::TailChanged);
        when(flag::DIRTY, HostRequest::StateDirty);
        when(flag::GUI_HINTS, HostRequest::GuiResizeHintsChanged);
        when(flag::GUI_SHOW, HostRequest::GuiShow);
        when(flag::GUI_HIDE, HostRequest::GuiHide);
        when(flag::PORTS_CONFIG, HostRequest::AudioPortsConfigRescan);
        when(flag::SURROUND, HostRequest::SurroundChanged);
        when(flag::AMBISONIC, HostRequest::AmbisonicChanged);
        when(flag::REMOTE_CONTROLS, HostRequest::RemoteControlsChanged);
        when(flag::NOTE_NAMES, HostRequest::NoteNamesChanged);
        when(flag::VOICE_INFO, HostRequest::VoiceInfoChanged);
        if flags & flag::GUI_RESIZE != 0 {
            let size = shared.gui_size.load(Ordering::Acquire);
            requests.push(HostRequest::GuiResize {
                width: (size >> 32) as u32,
                height: size as u32,
            });
        }
        let gui_lost = flags & flag::GUI_CLOSED != 0 && flags & flag::GUI_DESTROYED != 0;
        if flags & flag::GUI_CLOSED != 0 {
            requests.push(HostRequest::GuiClosed {
                destroyed: gui_lost,
            });
        }
        for (rescan, make) in [
            (
                &shared.params_rescan,
                HostRequest::ParamsRescan as fn(u32) -> HostRequest,
            ),
            (&shared.audio_ports_rescan, HostRequest::AudioPortsRescan),
            (&shared.note_ports_rescan, HostRequest::NotePortsRescan),
        ] {
            let bits = rescan.swap(0, Ordering::AcqRel);
            if bits != 0 {
                requests.push(make(bits));
            }
        }
        requests.append(
            &mut shared
                .requests
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()),
        );
        while let Some(change) = self.params_out.pop() {
            requests.push(match change {
                ParamOut::Value { id, value } => HostRequest::ParamChanged { id, value },
                ParamOut::Gesture { id, begin } => HostRequest::ParamGesture { id, begin },
            });
        }
        shared
            .faults
            .report(&self.descriptor.name, self.stall_timeout, &mut requests);
        shared.violations.log_new(&self.descriptor.name);
        if gui_lost {
            // CLAP: the host acknowledges a GUI the plugin lost by destroying it.
            self.destroy_gui();
        }
        requests
    }

    /// How long one `process` call may run before [`poll`](Self::poll) reports
    /// [`PluginFault::ProcessStalled`](crate::PluginFault::ProcessStalled) (1 s by
    /// default).
    pub fn set_stall_timeout(&mut self, timeout: std::time::Duration) {
        self.stall_timeout = timeout;
    }

    /// The callbacks this plugin made from a thread CLAP doesn't allow, with counts (debug
    /// builds count them and `poll` logs them; release builds always return none).
    pub fn thread_violations(&self) -> Vec<crate::ThreadViolation> {
        self.handle.shared.violations.list()
    }

    /// When the next plugin timer is due (for a host loop deciding when to poll).
    pub fn next_timer_due(&self) -> Option<Instant> {
        self.handle.shared.next_timer_due()
    }
}

impl std::fmt::Debug for ClapInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClapInstance")
            .field("id", &self.descriptor.id)
            .field("name", &self.descriptor.name)
            .field("active", &self.handle.active.load(Ordering::Acquire))
            .field("activation", &self.activation)
            .field("precision", &self.precision)
            .field("gui_created", &self.gui.is_some())
            .finish_non_exhaustive()
    }
}

impl Drop for ClapInstance {
    fn drop(&mut self) {
        if self.gui.is_some() {
            self.destroy_gui();
        }
    }
}

/// Runs `save` with a stream into a new buffer: the bytes written, if it succeeds.
pub(crate) fn save_to_bytes(save: impl FnOnce(&clap_ostream) -> bool) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let stream = clap_ostream {
        ctx: &mut bytes as *mut Vec<u8> as *mut c_void,
        write: Some(write_stream),
    };
    save(&stream).then_some(bytes)
}

/// Runs `load` with a stream reading `bytes`: whether it succeeds.
pub(crate) fn load_from_bytes(bytes: &[u8], load: impl FnOnce(&clap_istream) -> bool) -> bool {
    let mut cursor = ReadCursor { bytes, position: 0 };
    let stream = clap_istream {
        ctx: &mut cursor as *mut ReadCursor<'_> as *mut c_void,
        read: Some(read_stream),
    };
    load(&stream)
}

unsafe extern "C" fn write_stream(
    stream: *const clap_ostream,
    buffer: *const c_void,
    size: u64,
) -> i64 {
    // SAFETY: ctx is the Vec save_to_bytes made, alive during the call.
    let bytes = unsafe { &mut *((*stream).ctx as *mut Vec<u8>) };
    if buffer.is_null() || size > isize::MAX as u64 {
        return -1;
    }
    // SAFETY: the plugin passes `size` readable bytes.
    bytes.extend_from_slice(unsafe {
        std::slice::from_raw_parts(buffer as *const u8, size as usize)
    });
    size as i64
}

struct ReadCursor<'a> {
    bytes: &'a [u8],
    position: usize,
}

unsafe extern "C" fn read_stream(
    stream: *const clap_istream,
    buffer: *mut c_void,
    size: u64,
) -> i64 {
    // SAFETY: ctx is the cursor load_from_bytes made, alive during the call.
    let cursor = unsafe { &mut *((*stream).ctx as *mut ReadCursor<'_>) };
    if buffer.is_null() {
        return -1;
    }
    let count = (size.min(usize::MAX as u64) as usize).min(cursor.bytes.len() - cursor.position);
    // SAFETY: the plugin's buffer holds `size` bytes; count <= size.
    unsafe {
        ptr::copy_nonoverlapping(
            cursor.bytes[cursor.position..].as_ptr(),
            buffer as *mut u8,
            count,
        )
    };
    cursor.position += count;
    count as i64
}
