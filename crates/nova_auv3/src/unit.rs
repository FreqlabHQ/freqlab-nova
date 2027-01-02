//! One AUv3 instance: the engine both AU backends run (`nova_au_common::engine`) behind an
//! `AUAudioUnit` subclass, the buses and presets hosts read, and what the main thread still
//! has to tell the host.
//!
//! Locks, in the order they may be taken:
//! - `host`, re-entrant: every non-realtime call from the host (they arrive on whichever
//!   thread the host or the extension's XPC connection uses) holds it for its whole length,
//!   so the core sees host calls one at a time, as its main thread. Its `RefCell` is borrowed
//!   only for short sections that never call out.
//! - the engine's (`core`, `proc`, `pending`), as its module says. The host's blocks the
//!   render calls are render state under `proc`: a render and a deallocation never see them
//!   together.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};

use nova_au_common::elements::Buses;
use nova_au_common::engine::{
    Activation, ActivationError, Announce, Created, Engine, HostProxy, Kernel, MAX_FRAMES_LIMIT,
    UnitHost, activate_from_host, deactivate_from_host,
};
use nova_au_common::entry::AuEntry;
use nova_au_common::pending::Pending;
use nova_au_common::spin::SpinLock;
use nova_plugin_api::{GuiSize, LoadedFormat, ParamRescanFlags, PluginResult};
use objc2::runtime::AnyObject;
use parking_lot::{Mutex, ReentrantMutex};

use crate::render::HostBlocks;
use crate::sys::*;

/// What hosts set and read outside the render. Borrowed under `host`.
pub(crate) struct HostSide {
    pub(crate) buses: Buses,
    /// The present preset: a factory preset's number (0 and up), a user preset's (below
    /// 0), or none.
    pub(crate) preset: Option<(isize, String)>,
    pub(crate) context_name: Option<String>,
    pub(crate) offline: bool,
    /// Inside a bus set change the unit makes: the plugin's port rescans are what the unit
    /// reads anyway.
    pub(crate) scanning_ports: bool,
}

/// Requests only AUv3 has, raised from any thread and served by the main thread's tick,
/// beside the engine's.
#[derive(Default)]
pub(crate) struct Requests {
    pub(crate) latency_changed: AtomicBool,
    /// The plugin loaded a preset itself: `currentPreset` observers hear.
    pub(crate) preset_changed: AtomicBool,
    /// The plugin's values were read again (a state or preset load): `allParameterValues`
    /// observers hear.
    pub(crate) values_changed: AtomicBool,
}

/// Keeps an Objective-C object alive (the unit a view controller made, for as long as the
/// controller holds it).
pub(crate) struct KeepAlive {
    _object: objc2::rc::Retained<AnyObject>,
}

impl KeepAlive {
    pub(crate) fn new(object: objc2::rc::Retained<AnyObject>) -> Self {
        Self { _object: object }
    }
}

/// The unit's input and output bus arrays.
pub(crate) struct ObjcPair(
    pub(crate) objc2::rc::Retained<objc2_audio_toolbox::AUAudioUnitBusArray>,
    pub(crate) objc2::rc::Retained<objc2_audio_toolbox::AUAudioUnitBusArray>,
);

/// The internal render block the base class calls.
pub(crate) struct RenderBlock(pub(crate) block2::RcBlock<InternalRender>);

// SAFETY: the object is never messaged through this type: it is only retained here and
// released when the holder drops, and Objective-C retain counts are atomic.
unsafe impl Send for KeepAlive {}
// SAFETY: as above; a shared reference gives no access to the object.
unsafe impl Sync for KeepAlive {}
// SAFETY: `AUAudioUnitBusArray` is documented as safe to read from any thread, and the
// unit only hands the arrays' pointers to hosts, which retain what they use.
unsafe impl Send for ObjcPair {}
// SAFETY: as above.
unsafe impl Sync for ObjcPair {}
// SAFETY: the block captures only the unit's address (a `usize`) and is made to be
// called from the host's render thread, whichever that is.
unsafe impl Send for RenderBlock {}
// SAFETY: as above; AudioToolbox calls one render at a time per unit.
unsafe impl Sync for RenderBlock {}

/// AUv3 buses are Float32 (`buses::make`).
const DOUBLE: bool = false;
/// Bytes per sample of the buses' format.
pub(crate) const SAMPLE_BYTES: u32 = if DOUBLE { 8 } else { 4 };

pub(crate) struct Unit {
    pub(crate) engine: Engine<HostBlocks>,
    pub(crate) description: AudioComponentDescription,
    pub(crate) host: ReentrantMutex<RefCell<HostSide>>,
    pub(crate) requests: Requests,
    /// Render resources are allocated: renders may run.
    pub(crate) allocated: AtomicBool,
    pub(crate) max_frames: AtomicU32,
    /// The events hosts pass with a render, when the render can't hand them to the
    /// engine's queue: the plugin isn't running, or another thread is inside the queue.
    /// Only renders take the lock, one at a time, so it is never waited for.
    pub(crate) render_events: SpinLock<Pending>,
    /// The `AUAudioUnit`, unretained: it owns the unit, which it clears as it deallocates.
    pub(crate) object: AtomicPtr<AnyObject>,
    pub(crate) editor_open: AtomicBool,
    /// The view controller holding the editor, while one does.
    pub(crate) view: Mutex<Option<std::sync::Weak<crate::view::ViewLink>>>,
    pub(crate) bus_arrays: std::sync::OnceLock<ObjcPair>,
    pub(crate) render_block: std::sync::OnceLock<RenderBlock>,
    /// The block hosts call with their audio workgroup (`renderContextObserver`).
    pub(crate) render_context_observer: Option<nova_au_common::workgroup::Observer>,
}

// SAFETY: what isn't `Sync` by itself is the `AUAudioUnit` pointer in an atomic, read only
// through `object()`, and CoreFoundation strings inside `host`, which are immutable
// objects with atomic retain counts; everything mutable is behind `host`, the engine's
// locks or an atomic.
unsafe impl Sync for Unit {}
// SAFETY: as above: nothing in the unit is bound to the thread that made it.
unsafe impl Send for Unit {}

impl Announce for Unit {
    /// Key-value observers are told from the main thread's tick.
    fn latency_changed(&self) {
        self.requests.latency_changed.store(true, Ordering::Release);
    }
}

impl UnitHost for Unit {
    type Render = HostBlocks;

    fn engine(&self) -> &Engine<HostBlocks> {
        &self.engine
    }

    fn activate(self: &Arc<Self>) -> Result<(), ActivationError> {
        Unit::activate(self)
    }

    fn with_host_lock_if_free<T>(&self, call: impl FnOnce() -> T) -> Option<T> {
        let _host = self.host.try_lock()?;
        Some(call())
    }

    fn params_rescanned(self: &Arc<Self>, flags: ParamRescanFlags) {
        self.engine
            .requests
            .param_rescan
            .fetch_or(flags.bits(), Ordering::AcqRel);
    }

    fn preset_loaded(&self, load_key: &str) {
        self.plugin_loaded_preset(load_key);
    }

    fn port_rescan_supported(&self, flag: nova_plugin_api::AudioPortsRescanFlags) -> bool {
        self.port_rescan_allowed(flag)
    }

    fn ports_rescanned(self: &Arc<Self>, flags: nova_plugin_api::AudioPortsRescanFlags) {
        self.plugin_rescanned_ports(flags);
    }

    fn resize_requested(self: &Arc<Self>, size: GuiSize) -> PluginResult<()> {
        crate::view::request_resize(self, size)
    }

    fn track_name(&self) -> Option<String> {
        // `contextName` is all an AUv3 learns about its track.
        self.with_host(|host| host.context_name.clone())
    }
}

impl Unit {
    /// Creates the plugin instance for an `AUAudioUnit` being initialised.
    pub(crate) fn create(
        entry: &'static AuEntry,
        plugin_index: usize,
        description: AudioComponentDescription,
    ) -> Option<Arc<Self>> {
        let proxy = Arc::new(HostProxy::<Self>::new());
        let Created {
            engine, descriptor, ..
        } = Engine::create(
            "auv3",
            entry,
            plugin_index,
            &description,
            LoadedFormat::Auv3,
            &proxy,
            HostBlocks::default(),
        )?;
        log::info!(
            "auv3: created {} as {}/{}/{}",
            descriptor.id,
            nova_au_common::sys::four_cc(description.componentType),
            nova_au_common::sys::four_cc(description.componentSubType),
            nova_au_common::sys::four_cc(description.componentManufacturer),
        );
        let render_context_observer = engine
            .caps
            .audio_workgroup
            .clone()
            .map(nova_au_common::workgroup::Observer::new);
        let buses = Buses::new(&engine.sources);
        let unit = Arc::new(Self {
            engine,
            description,
            host: ReentrantMutex::new(RefCell::new(HostSide {
                buses,
                preset: None,
                context_name: None,
                offline: false,
                scanning_ports: false,
            })),
            requests: Requests::default(),
            allocated: AtomicBool::new(false),
            max_frames: AtomicU32::new(0),
            render_events: SpinLock::new(Pending::new()),
            object: AtomicPtr::new(std::ptr::null_mut()),
            editor_open: AtomicBool::new(false),
            view: Mutex::new(None),
            bus_arrays: std::sync::OnceLock::new(),
            render_block: std::sync::OnceLock::new(),
            render_context_observer,
        });
        proxy.bind(Arc::downgrade(&unit));
        unit.engine.with_core(|core| core.host_extensions_ready());
        crate::idle::register(&unit);
        Some(unit)
    }

    pub(crate) fn with_host<R>(&self, call: impl FnOnce(&mut HostSide) -> R) -> R {
        let host = self.host.lock();
        let mut side = host.borrow_mut();
        call(&mut side)
    }

    /// Holds the host lock for a host call.
    pub(crate) fn enter(&self) -> parking_lot::ReentrantMutexGuard<'_, RefCell<HostSide>> {
        self.host.lock()
    }

    pub(crate) fn object(&self) -> Option<&AnyObject> {
        // SAFETY: the pointer is null or the `AUAudioUnit` that owns this unit: its
        // `dealloc` closes the unit (`close` nulls the pointer) before the object's memory
        // goes, and callers use the reference only within a host call, which doesn't
        // outlive the object.
        unsafe { self.object.load(Ordering::Acquire).as_ref() }
    }

    /// The `AUAudioUnit`, retained, for the tick: its change notifications run the host's
    /// observers, and one that released the host's last reference would free the object
    /// under the tick. `[host lock]`: a dealloc on another thread closes the unit first,
    /// which waits for the lock, so the object's memory outlives a reference taken and
    /// released under it (the runtime ignores both on an object already deallocating).
    pub(crate) fn retained_object(&self) -> Option<objc2::rc::Retained<AnyObject>> {
        // SAFETY: null or the object, whose memory is alive while the caller holds the
        // host lock (above).
        unsafe { objc2::rc::Retained::retain(self.object.load(Ordering::Acquire)) }
    }

    /// The sample rate of the first output bus (of the first input for a unit without
    /// outputs).
    pub(crate) fn sample_rate(&self) -> f64 {
        self.with_host(|host| {
            host.buses
                .outputs
                .first()
                .or(host.buses.inputs.first())
                .map_or(nova_au_common::elements::DEFAULT_SAMPLE_RATE, |bus| {
                    bus.format.mSampleRate
                })
        })
    }

    /// `allocateRenderResourcesAndReturnError:` after the base class allocated its own,
    /// with the host's blocks copied for the render.
    pub(crate) fn allocate(self: &Arc<Self>, max_frames: u32, blocks: HostBlocks) -> OSStatus {
        let mut host = self.enter();
        if self.allocated.load(Ordering::Acquire) {
            return NO_ERR;
        }
        // No frames can't be rendered, and the buses' buffers are sized by the count.
        if max_frames == 0 || max_frames > MAX_FRAMES_LIMIT {
            return kAudioUnitErr_InvalidPropertyValue;
        }
        let mut buses = self.with_host(|host| std::mem::take(&mut host.buses));
        let applied = buses.apply_formats(&self.engine.sources);
        self.with_host(|host| host.buses = buses);
        if !applied {
            return kAudioUnitErr_FormatNotSupported;
        }
        self.max_frames.store(max_frames, Ordering::Release);
        // The old blocks are dropped (released) outside the processor lock.
        let old = std::mem::replace(&mut self.engine.lock_proc().render, blocks);
        drop(old);
        if !activate_from_host(self, &mut host) {
            return kAudioUnitErr_FailedInitialization;
        }
        self.allocated.store(true, Ordering::Release);
        NO_ERR
    }

    /// Activates the plugin for the buses' formats. `[host lock]`
    fn activate(self: &Arc<Self>) -> Result<(), ActivationError> {
        let max_frames = self.max_frames.load(Ordering::Acquire);
        let sample_rate = self.sample_rate();
        let offline = self.with_host(|host| host.offline);
        self.engine.activate(
            &Activation {
                sample_rate,
                min_frames: 1,
                max_frames,
                offline,
                double: DOUBLE,
            },
            || {
                self.with_host(|host| {
                    Kernel::new(&self.engine, &host.buses, max_frames, sample_rate, DOUBLE)
                })
            },
            self.as_ref(),
        )
    }

    /// `deallocateRenderResources`, before the base class releases its own. The editor
    /// stays (`quirks`' module notes).
    pub(crate) fn deallocate(self: &Arc<Self>) {
        let mut host = self.enter();
        if self.allocated.swap(false, Ordering::AcqRel) {
            deactivate_from_host(self, &mut host);
        }
        // No render holds the blocks now; they are released outside the processor lock.
        let blocks = std::mem::take(&mut self.engine.lock_proc().render);
        drop(blocks);
    }

    /// Restarts the plugin underneath allocated render resources (its `request_restart`).
    /// `[main-thread, host lock]`
    pub(crate) fn restart(self: &Arc<Self>) {
        self.engine.restart(
            self.allocated.load(Ordering::Acquire),
            || {
                self.activate()
                    .inspect_err(|error| self.engine.log_activation_failure(error))
                    .is_ok()
            },
            self.as_ref(),
        );
    }

    /// `setRenderingOffline:`: taken at the next allocation, or now through the plugin's
    /// render mode.
    pub(crate) fn set_offline(&self, offline: bool) {
        let _host = self.enter();
        self.with_host(|host| host.offline = offline);
        self.engine.apply_render_mode(offline);
    }

    /// The `AUAudioUnit` is going: the editor first (on the main thread), then the plugin.
    pub(crate) fn close(self: &Arc<Self>) {
        crate::view::close_editor(self);
        // Before the host lock is taken for the rest: `deallocate` must hold it only once,
        // to release it if the plugin is deactivated on the main thread.
        self.deallocate();
        let _host = self.enter();
        self.engine.mark_destroyed();
        self.object.store(std::ptr::null_mut(), Ordering::Release);
        crate::idle::unregister(self.engine.token);
        self.engine.teardown();
    }
}

impl Drop for Unit {
    fn drop(&mut self) {
        self.engine.teardown();
    }
}
