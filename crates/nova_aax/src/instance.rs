//! One plug-in instance as the data model, the GUI and the algorithm share it: the core
//! instance and its capabilities, the parameter table, the channel routing of the stem
//! configuration the host chose, the processing state, and what the main thread still
//! has to tell the host.
//!
//! Locks: `core` on the main thread only; `proc` on the audio thread only with `try_lock`
//! (the main thread takes it to flush parameters while nothing processes). Plug-in edits
//! reach the main thread through `edits`, host changes reach the audio thread through
//! `to_audio`; both are lock-free rings.
//!
//! An instance is activated when the host creates it and stays active until it is
//! destroyed: AAX has no call that deactivates a plug-in. A processor that panics is
//! silent from then on (`fault`): nothing calls it again, on either thread. So is one whose
//! block panicked anywhere else in the algorithm, since the processing state may be
//! half-written. The plug-in's restart request (its editor's Reload, a latency change) is
//! the backend's own: it deactivates the processor and activates a new one underneath the
//! host ([`Instance::restart`]), which also clears the fault.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use nova_format_runtime::{
    FaultLatch, MAX_BLOCK_EVENTS, MAX_OPEN_GESTURES, MAX_SYSEX_BYTES, OpenGestures, Outcome,
};
use nova_host_context::HostContext;
use nova_plugin_api::{
    AaxDescriptor, ActivateContext, ActiveProcessor, AudioPortConfigRequest, AudioPortType,
    AudioPortsRescanFlags, EventBuffer, EventLists, GuiSize, HostAudioPorts, HostGui,
    HostLifecycle, HostNotePorts, HostParams, HostRunLoop, HostState, InputEvent, InputEventQueue,
    InputEvents, LoadedFormat, NotePortsRescanFlags, OutputEvent, OutputEvents, ParamClearFlags,
    ParamFlushContext, ParamInfo, ParamRescanFlags, ParamValueEvent, PluginAudioPortsExtension,
    PluginConfigurableAudioPortsExtension, PluginDescriptor, PluginError, PluginGuiExtension,
    PluginInstance, PluginInstanceContext, PluginLatencyExtension, PluginParamIndicationExtension,
    PluginParamsQuery, PluginRenderExtension, PluginRenderMode, PluginResult, PluginStateExtension,
    PluginTrackInfoExtension, ProcessMode, SampleFormat, TrackInfo,
};
use nova_sync::SpscRing;
use parking_lot::{Mutex, ReentrantMutex};

mod editor;
mod state;

use crate::bypass::{Bypass, DryDelay};
use crate::entry::AaxEntry;
use crate::host::{Automation, Controller};
use crate::params::{Param, ParamTable};
pub(crate) use crate::routing::{Routing, Sink, Source, stem_channels};
use crate::sys::{AAX_IACFTransportVtbl, AAX_eAudioBufferLength_Max};
use editor::EditorSlot;
pub(crate) use state::HostChanges;

/// Host changes queued for the audio thread, and plug-in edits for the main thread.
const RING_CAPACITY: usize = 4096;

/// The longest block an AAX host renders (AAX's largest Native buffer length).
pub(crate) const MAX_FRAMES: u32 = 1 << AAX_eAudioBufferLength_Max;

/// The capabilities the plug-in returned when the instance was created; frozen.
pub(crate) struct Caps {
    pub(crate) params: Arc<dyn PluginParamsQuery>,
    pub(crate) audio_ports: Option<Arc<dyn PluginAudioPortsExtension>>,
    configurable_audio_ports: Option<Arc<dyn PluginConfigurableAudioPortsExtension>>,
    pub(crate) state: Option<Arc<dyn PluginStateExtension>>,
    pub(crate) gui: Option<Arc<dyn PluginGuiExtension>>,
    pub(crate) latency: Option<Arc<dyn PluginLatencyExtension>>,
    render: Option<Arc<dyn PluginRenderExtension>>,
    track_info: Option<Arc<dyn PluginTrackInfoExtension>>,
    pub(crate) param_indication: Option<Arc<dyn PluginParamIndicationExtension>>,
}

impl Caps {
    fn of(core: &dyn PluginInstance) -> Self {
        Self {
            params: core.params(),
            audio_ports: core.audio_ports(),
            configurable_audio_ports: core.configurable_audio_ports(),
            state: core.state(),
            gui: core.gui(),
            latency: core.latency(),
            render: core.render(),
            track_info: core.track_info(),
            param_indication: core.param_indication(),
        }
    }

    fn port_channels(&self, is_input: bool) -> Vec<u32> {
        self.audio_ports.as_ref().map_or_else(Vec::new, |ports| {
            (0..ports.audio_port_count(is_input))
                .filter_map(|index| ports.audio_port_info(index, is_input))
                .map(|info| info.channel_count)
                .collect()
        })
    }
}

/// An edit the plug-in made (its editor, or the DSP), on its way to the host.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Edit {
    Begin(u32),
    Value(u32, f64),
    End(u32),
}

impl Edit {
    /// The core's ID of the parameter edited.
    fn param_id(self) -> u32 {
        match self {
            Self::Begin(id) | Self::Value(id, _) | Self::End(id) => id,
        }
    }
}

/// A value the host set, on its way to the plug-in: the core's ID and plain value.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Change {
    pub(crate) param_id: u32,
    pub(crate) value: f64,
}

/// The processing side; the audio thread only ever `try_lock`s it.
pub(crate) struct Proc {
    pub(crate) active: Option<Box<dyn ActiveProcessor>>,
    pub(crate) queue: InputEventQueue,
    pub(crate) output: EventBuffer,
    /// The plug-in's gestures the host has heard begin ([`queue_edits`]).
    pub(crate) gestures: OpenGestures,
    /// Per port, per channel: the plug-in's input audio (AAX inputs are copied here, so
    /// no input aliases an output) and the outputs AAX has no channel for.
    pub(crate) input_buffers: Vec<Vec<Vec<f32>>>,
    pub(crate) output_scratch: Vec<Vec<Vec<f32>>>,
    /// Channel pointers per port, rebuilt each block.
    pub(crate) input_pointers: Vec<Vec<*mut f32>>,
    pub(crate) output_pointers: Vec<Vec<*mut f32>>,
    /// The backend's bypass, when the plug-in has no bypass parameter of its own.
    pub(crate) bypass: Option<Bypass>,
}

// SAFETY: the raw channel pointers are the only fields that aren't `Send`. They point
// into this struct's own buffers or the host's for one block and are rewritten before
// each use, and the struct is only ever reached through its mutex.
unsafe impl Send for Proc {}

/// The host side of the plug-in's `Host*` proxies.
pub(crate) struct HostProxy {
    instance: Mutex<Weak<Instance>>,
    pub(crate) flush: AtomicBool,
    pub(crate) callback: AtomicBool,
    pub(crate) restart: AtomicBool,
}

impl HostProxy {
    fn instance(&self) -> Option<Arc<Instance>> {
        self.instance.lock().upgrade()
    }
}

impl HostParams for HostProxy {
    fn request_flush(&self) {
        self.flush.store(true, Ordering::Release);
    }

    fn rescan(&self, flags: ParamRescanFlags) {
        // AAX has no way to add or remove parameters while an instance lives; values reach
        // the host through the automation delegate as they change.
        log::debug!("aax: parameter rescan {flags:?} isn't supported");
    }

    fn clear(&self, _param_id: u32, _flags: ParamClearFlags) {}
}

impl HostState for HostProxy {
    fn mark_dirty(&self) {
        if let Some(instance) = self.instance() {
            instance.state_changed();
        }
    }
}

impl HostAudioPorts for HostProxy {
    fn is_rescan_flag_supported(&self, _flag: AudioPortsRescanFlags) -> bool {
        false
    }
}

impl HostNotePorts for HostProxy {
    fn rescan(&self, _flags: NotePortsRescanFlags) {}
}

impl HostLifecycle for HostProxy {
    fn request_restart(&self) {
        self.restart.store(true, Ordering::Release);
    }

    fn request_process(&self) {}

    fn request_callback(&self) {
        self.callback.store(true, Ordering::Release);
    }
}

impl HostGui for HostProxy {
    fn request_resize(&self, size: GuiSize) -> PluginResult<()> {
        let view = self
            .instance()
            .and_then(|instance| instance.gui_view())
            .ok_or(PluginError::InvalidState)?;
        if view.request_resize(size) {
            Ok(())
        } else {
            Err(PluginError::Message("the host refused the size".into()))
        }
    }

    fn takes_param_control_clicks(&self) -> bool {
        self.instance()
            .and_then(|instance| instance.gui_view())
            .is_some()
    }

    fn param_control_click(&self, param_id: u32, secondary: bool) -> bool {
        let Some(instance) = self.instance() else {
            return false;
        };
        let Some(param) = instance.params.by_core_id(param_id) else {
            return false;
        };
        instance
            .gui_view()
            .is_some_and(|view| view.parameter_click(&param.aax_id, secondary))
    }

    fn track_info(&self) -> Option<TrackInfo> {
        let instance = self.instance()?;
        let name = instance.track_name.lock().clone()?;
        Some(TrackInfo {
            name: Some(name),
            ..TrackInfo::default()
        })
    }
}

impl HostRunLoop for HostProxy {}

pub(crate) struct Instance {
    pub(crate) descriptor: PluginDescriptor,
    pub(crate) aax: AaxDescriptor,
    core: ReentrantMutex<RefCell<Option<Box<dyn PluginInstance>>>>,
    pub(crate) caps: Caps,
    pub(crate) params: ParamTable,
    /// The parameter of each AAX meter, in `aax.meters` order.
    meter_params: Vec<Option<ParamInfo>>,
    pub(crate) routing: Routing,
    pub(crate) proc: Mutex<Proc>,
    pub(crate) host: Arc<HostProxy>,
    pub(crate) to_audio: HostChanges,
    pub(crate) edits: SpscRing<Edit>,
    pub(crate) controller: Controller,
    pub(crate) automation: Option<Automation>,
    /// Read by the algorithm each block.
    pub(crate) transport: Option<crate::com::HostPtr<AAX_IACFTransportVtbl>>,
    pub(crate) sample_rate: f64,
    /// Tripped when a block or a parameter flush panics; the processor is never called
    /// again.
    pub(crate) fault: FaultLatch,
    /// The compare light: changes since the host last saved (`GetNumberOfChanges`).
    pub(crate) changes: AtomicI32,
    /// Counts every change that can alter the saved state, so a state saved at one
    /// revision is known to be current while the revision stands.
    state_revision: AtomicU64,
    pub(crate) latency: AtomicU32,
    /// Blocks the algorithm was called for, processed or not, so the main thread knows
    /// when nothing processes.
    pub(crate) blocks: AtomicU64,
    blocks_at_idle: AtomicU64,
    /// The latest state saved and the revision it was saved at.
    saved: Mutex<Option<(u64, Arc<[u8]>)>>,
    /// The state whose size `GetChunkSize` last told the host, which `GetChunk` copies.
    reported_chunk: Mutex<Option<Arc<[u8]>>>,
    pub(crate) track_name: Mutex<Option<String>>,
    /// The host is recording, as its last transport notification said.
    pub(crate) recording: AtomicBool,
    editor: Mutex<EditorSlot>,
    entry: &'static AaxEntry,
}

/// Why an instance couldn't be created.
#[derive(Debug)]
pub(crate) enum CreateError {
    NoController,
    NoSampleRate,
    UnknownEffect(String),
    NoInstance,
    Plugin(PluginError),
    /// The plug-in refused the stem configuration's layout.
    Layout,
}

impl std::fmt::Display for CreateError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoController => formatter.write_str("the host gave no controller"),
            Self::NoSampleRate => formatter.write_str("the host gave no sample rate"),
            Self::UnknownEffect(id) => write!(formatter, "no AAX plug-in has the effect ID {id:?}"),
            Self::NoInstance => formatter.write_str("the plug-in factory created no instance"),
            Self::Plugin(error) => write!(formatter, "the plug-in failed: {error}"),
            Self::Layout => {
                formatter.write_str("the plug-in refused the stem configuration's layout")
            }
        }
    }
}

impl Instance {
    /// Creates and activates the instance the host's controller describes. `[main-thread]`
    ///
    /// # Safety
    ///
    /// `controller_unknown` is null or the host's live controller.
    pub(crate) unsafe fn create(
        entry: &'static AaxEntry,
        controller_unknown: *mut std::ffi::c_void,
    ) -> Result<Arc<Self>, CreateError> {
        // SAFETY: the caller's guarantee.
        let controller =
            unsafe { Controller::new(controller_unknown) }.ok_or(CreateError::NoController)?;
        // Activating at a rate the host never named would run every filter and delay
        // at the wrong one.
        let sample_rate = controller.sample_rate().ok_or(CreateError::NoSampleRate)?;
        let effect_id = controller.effect_id().unwrap_or_default();
        let (descriptor, aax) = entry
            .find(&effect_id)
            .ok_or_else(|| CreateError::UnknownEffect(effect_id.clone()))?;
        let host_name = controller.host_name();
        let (host_context, _) = HostContext::detect_native(LoadedFormat::Aax, host_name.as_deref());
        let host = Arc::new(HostProxy {
            instance: Mutex::new(Weak::new()),
            flush: AtomicBool::new(false),
            callback: AtomicBool::new(false),
            restart: AtomicBool::new(false),
        });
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
            format: LoadedFormat::Aax,
            processor_fault: fault.fault(),
        };
        entry.retain_instance();
        let created = entry
            .plugin_factory()
            .and_then(|factory| factory.create_plugin(descriptor.id, context));
        let Some(mut core) = created else {
            entry.release_instance();
            return Err(CreateError::NoInstance);
        };
        let release = |mut core: Box<dyn PluginInstance>, error: CreateError| {
            core.destroy();
            drop(core);
            entry.release_instance();
            Err(error)
        };
        let caps = Caps::of(core.as_ref());

        // The plug-in's main ports take the stem configuration's layouts.
        let (stem_in, stem_out) = controller.stem_formats();
        // SAFETY: the descriptor's function has no preconditions: it returns the length
        // of a static table.
        let stems = unsafe { (aax.get_num_stem_configs)() };
        let stem_index = (0..stems).find(|&index| {
            // SAFETY: the descriptor's table has a static entry for every index below
            // the count just read.
            let config = unsafe { &*(aax.get_stem_config)(index) };
            config.format_in == stem_in && config.format_out == stem_out
        });
        if let Some(configurable) = &caps.configurable_audio_ports {
            let requests = main_port_requests(&caps, aax.sidechain_port, stem_in, stem_out);
            if !requests.is_empty()
                && configurable
                    .apply_audio_port_configuration(&requests)
                    .is_err()
            {
                return release(core, CreateError::Layout);
            }
        }
        let audiosuite = controller.is_audiosuite();
        let map = |is_input| {
            stem_index.and_then(|index| {
                // SAFETY: `index` is a stem configuration of the descriptor's table,
                // found above.
                let pointer = unsafe { (aax.get_stem_channel_map)(index, is_input) };
                let channels = stem_channels(if is_input { stem_in } else { stem_out });
                // SAFETY: a map that isn't null is a static array of one byte per
                // channel of that stem (the descriptor's contract).
                (!pointer.is_null())
                    .then(|| unsafe { std::slice::from_raw_parts(pointer, channels as usize) })
            })
        };
        // The host's output array has channels for the aux stems it accepted when this
        // stem configuration's component was described, and for no others.
        let accepted_aux = stem_index.map_or(0, |index| entry.accepted_aux(descriptor.id, index));
        let aux_widths: Vec<u32> = aax
            .aux_outputs
            .iter()
            .take(crate::quirks::aux_stems_in_use(audiosuite, accepted_aux))
            .map(|aux| stem_channels(aux.format))
            .collect();
        let routing = Routing::new(
            &caps.port_channels(true),
            &caps.port_channels(false),
            (stem_in, stem_out),
            (map(true), map(false)),
            aax.sidechain_port,
            &aux_widths,
        );

        let inactive = match core.initialize_processor() {
            Ok(inactive) => inactive,
            Err(error) => return release(core, CreateError::Plugin(error)),
        };
        let activated = core.activate(activate_context(sample_rate), inactive);
        let active = match activated {
            Ok(result) => result.processor,
            Err(error) => return release(core, CreateError::Plugin(error)),
        };
        let meters: Vec<u32> = aax.meters.iter().map(|meter| meter.param_id).collect();
        let params = ParamTable::build(caps.params.as_ref(), &meters);
        let meter_params = meters
            .iter()
            .map(|&id| caps.params.get_info_by_id(id))
            .collect();
        let bypass = params.bypass().core_id.is_none().then(|| {
            Bypass::new(
                routing.outputs.first().map_or(0, Vec::len),
                MAX_FRAMES as usize,
                sample_rate,
                0,
                false,
            )
        });
        let proc = Proc::new(&routing, active, bypass);
        let automation = controller.automation();
        let transport = controller.transport();
        let instance = Arc::new(Self {
            descriptor,
            aax,
            core: ReentrantMutex::new(RefCell::new(Some(core))),
            caps,
            params,
            meter_params,
            routing,
            proc: Mutex::new(proc),
            host,
            to_audio: HostChanges::new(),
            edits: SpscRing::new(RING_CAPACITY),
            controller,
            automation,
            transport,
            sample_rate,
            fault,
            changes: AtomicI32::new(0),
            state_revision: AtomicU64::new(0),
            latency: AtomicU32::new(0),
            blocks: AtomicU64::new(0),
            blocks_at_idle: AtomicU64::new(0),
            saved: Mutex::new(None),
            reported_chunk: Mutex::new(None),
            track_name: Mutex::new(None),
            recording: AtomicBool::new(false),
            editor: Mutex::new(EditorSlot::default()),
            entry,
        });
        *instance.host.instance.lock() = Arc::downgrade(&instance);
        if let Some(automation) = &instance.automation {
            for param in instance
                .params
                .iter()
                .filter(|param| param.is_automatable())
            {
                automation.register(&param.aax_id);
            }
        }
        instance.report_latency();
        instance.with_core(|core| core.host_extensions_ready());
        log::info!(
            "aax: created {} ({} parameters, {} in / {} out, audiosuite {})",
            instance.descriptor.id,
            instance.params.len(),
            instance.routing.aax_inputs,
            instance.routing.aax_outputs,
            audiosuite
        );
        Ok(instance)
    }

    /// Runs `call` on the core instance, unless it is already in use further up this
    /// thread's stack.
    pub(crate) fn with_core<R>(
        &self,
        call: impl FnOnce(&mut dyn PluginInstance) -> R,
    ) -> Option<R> {
        let guard = self.core.lock();
        let mut slot = guard.try_borrow_mut().ok()?;
        slot.as_mut().map(|core| call(core.as_mut()))
    }

    /// Deactivates and destroys the core instance. `[main-thread]`
    pub(crate) fn destroy(&self) {
        // A host may tear the data model down before the GUI: the editor goes first,
        // while the core it belongs to still lives.
        self.close_editor();
        if let Some(automation) = &self.automation {
            for param in self.params.iter().filter(|param| param.is_automatable()) {
                automation.unregister(&param.aax_id);
            }
        }
        // The host has stopped the algorithm by now; should a block still be in flight,
        // this thread doesn't park beside it.
        let active = nova_format_runtime::lock_beside_render(&self.proc)
            .active
            .take();
        let core = self.core.lock().borrow_mut().take();
        if let Some(mut core) = core {
            if let Some(active) = active {
                match core.deactivate(active) {
                    Ok(inactive) => drop(inactive),
                    Err(error) => log::warn!("aax: deactivation failed: {error}"),
                }
            }
            core.destroy();
            drop(core);
            self.entry.release_instance();
        }
    }

    pub(crate) fn report_latency(&self) {
        let latency = self
            .caps
            .latency
            .as_ref()
            .map_or(0, |latency| latency.latency_frames());
        self.latency.store(latency, Ordering::Release);
        self.delay_bypass_by(latency as usize);
        if !self.controller.set_latency(latency) {
            log::debug!("aax: the host refused a latency of {latency} samples");
        }
    }

    /// Gives the backend's bypass a delay line of `latency` samples, built here and freed
    /// here, outside the processing lock. `[main-thread]`
    fn delay_bypass_by(&self, latency: usize) {
        if self.params.bypass().core_id.is_some() {
            return;
        }
        let channels = self.routing.outputs.first().map_or(0, Vec::len);
        let delay = DryDelay::new(channels, latency);
        let old = nova_format_runtime::lock_beside_render(&self.proc)
            .bypass
            .as_mut()
            .map(|bypass| bypass.replace_delay(delay));
        drop(old);
    }

    pub(crate) fn meter_info(&self, index: usize) -> Option<&ParamInfo> {
        self.meter_params.get(index)?.as_ref()
    }

    /// A value the host set (`UpdateParameterNormalizedValue`): stored, queued for the
    /// plug-in, and posted back to the host as the current value. `[main-thread]`
    pub(crate) fn update_from_host(&self, param: &Param, normalized: f64) {
        let normalized = normalized.clamp(0.0, 1.0);
        let changed = param.normalized() != normalized;
        param.store(normalized);
        // A processor that panicked takes no more values; nothing would drain them.
        if let Some(param_id) = param.core_id
            && !self.fault.is_tripped()
        {
            let change = Change {
                param_id,
                value: param.to_plain(normalized),
            };
            if !self.to_audio.push(change) {
                log::warn!("aax: parameter queue full; a change from the host was dropped");
            }
        }
        if changed {
            self.state_changed();
        }
        if let Some(automation) = &self.automation {
            automation.post_current(&param.aax_id, normalized);
        }
    }

    /// Counts a change to what a state save would hold: for the compare light, and so a
    /// state saved earlier is no longer taken for the current one.
    fn state_changed(&self) {
        self.changes.fetch_add(1, Ordering::AcqRel);
        self.state_revision.fetch_add(1, Ordering::AcqRel);
    }

    /// A value set through the data model (`SetParameterNormalizedValue`): with an
    /// automation delegate, a request the host answers with an update (touch, request,
    /// release, as the AAX Library's parameters do); without one, an update.
    pub(crate) fn request_value(&self, param: &Param, normalized: f64) {
        let normalized = normalized.clamp(0.0, 1.0);
        match &self.automation {
            Some(automation) => {
                automation.touch(&param.aax_id);
                automation.request_value(&param.aax_id, normalized);
                automation.release(&param.aax_id);
            }
            None => self.update_from_host(param, normalized),
        }
    }

    /// Whether the backend bypasses the main bus: the plug-in has no bypass parameter of
    /// its own and the host's master bypass is on. The algorithm reads it each block.
    pub(crate) fn backend_bypassed(&self) -> bool {
        let bypass = self.params.bypass();
        bypass.core_id.is_none() && bypass.normalized() >= 0.5
    }

    /// The main thread's periodic work (the data model's `TimerWakeup`): plug-in edits to
    /// the host, parameter flushes while nothing processes, the plug-in's main-thread
    /// callback, latency changes. `[main-thread]`
    pub(crate) fn idle(&self) {
        let blocks = self.blocks.load(Ordering::Acquire);
        let idle_since_last = self.blocks_at_idle.swap(blocks, Ordering::AcqRel) == blocks;
        let flush = self.host.flush.swap(false, Ordering::AcqRel);
        if flush || (idle_since_last && !self.to_audio.is_empty()) {
            self.flush_params();
        }
        self.forward_edits();
        if self.host.callback.swap(false, Ordering::AcqRel) {
            self.with_core(|core| core.on_main_thread());
        }
        if self.host.restart.swap(false, Ordering::AcqRel) {
            self.restart();
            let latency = self
                .caps
                .latency
                .as_ref()
                .map_or(0, |latency| latency.latency_frames());
            if latency != self.latency.load(Ordering::Acquire) {
                self.report_latency();
            }
        }
    }

    /// The plug-in's restart: AAX gives a plug-in no way to have the host rebuild it, so
    /// the backend deactivates the processor and activates a new one at the same rate
    /// underneath the host. Blocks in between find no processor and are silent; the
    /// transport needn't run. A processor that panicked is rebuilt this way, and its fault
    /// cleared. `[main-thread]`
    pub(crate) fn restart(&self) {
        let label = "aax";
        let restarted = self.with_core(|core| {
            let active = {
                // A block in flight finishes first; the ones after it find no processor.
                let mut proc = nova_format_runtime::lock_beside_render(&self.proc);
                // The host heard these gestures begin; their processor won't end them.
                proc.gestures.end_all(|id| self.edits.push(Edit::End(id)));
                proc.active.take()
            };
            let inactive = match active.map(|active| core.deactivate(active)) {
                Some(Ok(inactive)) => inactive,
                Some(Err(error)) => {
                    log::warn!("{label}: restart: deactivation failed: {error}");
                    core.initialize_processor()?
                }
                None => core.initialize_processor()?,
            };
            core.activate(activate_context(self.sample_rate), inactive)
        });
        match restarted {
            Some(Ok(result)) => {
                self.fault.rearm();
                nova_format_runtime::lock_beside_render(&self.proc).active = Some(result.processor);
                log::info!("{label}: the plug-in restarted");
            }
            // Left without a processor: blocks stay silent until the next restart.
            Some(Err(error)) => {
                log::warn!("{label}: restart: the plug-in did not activate again: {error}");
            }
            // The core is in use further up this thread's stack: the next tick restarts.
            None => self.host.restart.store(true, Ordering::Release),
        }
    }

    /// Flushes parameters from the main thread. Only for when nothing processes: a block
    /// that arrives while this holds the processing state is silent.
    fn flush_params(&self) {
        let Some(mut proc) = self.proc.try_lock() else {
            return;
        };
        let flushed = self
            .fault
            .run("aax parameter flush", || self.flush_queued(&mut proc));
        if let Outcome::Ran(Err(error)) = flushed {
            log::warn!("aax: flushing parameters failed: {error}");
        }
    }

    /// Hands the queued host changes to the processor outside a block and queues its
    /// edits for the main thread. The caller holds the fault latch around it.
    /// `[realtime-safe]`
    pub(crate) fn flush_queued(&self, proc: &mut Proc) -> PluginResult<()> {
        let mut block = proc.queue.begin();
        let taken = self.to_audio.drain(|change| {
            block.push(param_event(change));
        });
        proc.output.clear();
        let Some(active) = proc.active.as_mut() else {
            self.to_audio.taken(taken);
            return Ok(());
        };
        let flushed = active.flush_params(ParamFlushContext::new(EventLists {
            input: InputEvents::from_slice(block.events()),
            output: OutputEvents::from_buffer(&mut proc.output),
        }));
        self.to_audio.taken(taken);
        queue_edits(&self.edits, &mut proc.gestures, &proc.output);
        flushed
    }

    /// Whether the algorithm has run since the last timer tick.
    fn is_processing(&self) -> bool {
        self.blocks.load(Ordering::Acquire) != self.blocks_at_idle.load(Ordering::Acquire)
    }

    /// The plug-in's edits, through the automation handshake. `[main-thread]`
    pub(crate) fn forward_edits(&self) {
        while let Some(edit) = self.edits.pop() {
            let Some(param) = self.params.by_core_id(edit.param_id()) else {
                continue;
            };
            match (&self.automation, edit) {
                (Some(automation), Edit::Begin(_)) => {
                    automation.touch(&param.aax_id);
                }
                (Some(automation), Edit::End(_)) => {
                    automation.release(&param.aax_id);
                }
                (Some(automation), Edit::Value(_, value)) => {
                    automation.request_value(&param.aax_id, param.to_normalized(value));
                }
                (None, Edit::Value(_, value)) => {
                    // No host to own the value: it is the plug-in's.
                    param.store(param.to_normalized(value));
                    self.state_changed();
                }
                (None, _) => {}
            }
        }
    }

    /// Offline bounces and AudioSuite passes (the host's offline notifications).
    pub(crate) fn set_offline(&self, offline: bool) {
        if let Some(render) = &self.caps.render {
            let mode = if offline {
                PluginRenderMode::Offline
            } else {
                PluginRenderMode::Realtime
            };
            if let Err(error) = render.set_render_mode(mode) {
                log::debug!("aax: the plug-in kept its render mode: {error}");
            }
        }
    }

    pub(crate) fn set_track_name(&self, name: String) {
        *self.track_name.lock() = Some(name);
        if let Some(track_info) = &self.caps.track_info {
            track_info.changed();
        }
    }

    /// The text of a parameter value, or `None` when the plug-in has none.
    pub(crate) fn value_text(&self, param: &Param, normalized: f64) -> Option<String> {
        match param.core_id {
            Some(id) => self
                .caps
                .params
                .value_to_text(id, param.to_plain(normalized))
                .ok(),
            None => Some(if normalized >= 0.5 { "on" } else { "off" }.to_string()),
        }
    }

    pub(crate) fn text_value(&self, param: &Param, text: &str) -> Option<f64> {
        match param.core_id {
            Some(id) => self
                .caps
                .params
                .text_to_value(id, text)
                .ok()
                .filter(|value| value.is_finite())
                .map(|value| param.to_normalized(value)),
            None => match text.trim().to_ascii_lowercase().as_str() {
                "on" | "1" | "true" => Some(1.0),
                "off" | "0" | "false" => Some(0.0),
                _ => None,
            },
        }
    }
}

impl Proc {
    fn new(routing: &Routing, active: Box<dyn ActiveProcessor>, bypass: Option<Bypass>) -> Self {
        let frames = MAX_FRAMES as usize;
        let input_buffers: Vec<Vec<Vec<f32>>> = routing
            .inputs
            .iter()
            .map(|port| vec![vec![0.0; frames]; port.len()])
            .collect();
        let output_scratch: Vec<Vec<Vec<f32>>> = routing
            .outputs
            .iter()
            .map(|port| vec![vec![0.0; frames]; port.len()])
            .collect();
        Self {
            active: Some(active),
            queue: InputEventQueue::with_capacity(MAX_BLOCK_EVENTS),
            output: EventBuffer::with_capacity(MAX_BLOCK_EVENTS, MAX_SYSEX_BYTES),
            gestures: OpenGestures::with_capacity(MAX_OPEN_GESTURES),
            input_pointers: routing
                .inputs
                .iter()
                .map(|port| vec![std::ptr::null_mut(); port.len()])
                .collect(),
            output_pointers: routing
                .outputs
                .iter()
                .map(|port| vec![std::ptr::null_mut(); port.len()])
                .collect(),
            input_buffers,
            output_scratch,
            bypass,
        }
    }
}

/// What the processor is activated with: the host's rate, and every block length AAX makes.
fn activate_context(sample_rate: f64) -> ActivateContext {
    ActivateContext {
        sample_rate,
        min_frames_count: 1,
        max_frames_count: MAX_FRAMES,
        process_mode: Some(ProcessMode::Realtime),
        sample_format: Some(SampleFormat::F32),
        host_tail: None,
    }
}

/// A host change as the plug-in takes it: at the start of the block.
pub(crate) fn param_event(change: Change) -> InputEvent<'static> {
    InputEvent::ParamValue(ParamValueEvent {
        time: 0,
        param_id: change.param_id,
        value: change.value,
        note_id: -1,
        port_index: -1,
        channel: -1,
        key: -1,
    })
}

/// Queues the plug-in's parameter edits among a block's or a flush's output events for
/// the main thread, after any gesture ends that an earlier call still owes the host.
///
/// The ring can be full. `gestures` keeps each gesture's two ends paired then (a begin
/// that doesn't fit takes its end with it; an end that doesn't fit is sent with a later
/// call), so the host's touch on a control is always released. A value that doesn't fit
/// is lost; the next one carries the parameter's value again. `[realtime-safe]`
pub(crate) fn queue_edits(
    edits: &SpscRing<Edit>,
    gestures: &mut OpenGestures,
    output: &EventBuffer,
) {
    gestures.retry_owed_ends(|id| edits.push(Edit::End(id)));
    for event in output.iter() {
        match event {
            OutputEvent::ParamGestureBegin(event) => {
                gestures.begin(event.param_id, || edits.push(Edit::Begin(event.param_id)));
            }
            OutputEvent::ParamGestureEnd(event) => {
                gestures.end(event.param_id, || edits.push(Edit::End(event.param_id)));
            }
            OutputEvent::ParamValue(event) => {
                edits.push(Edit::Value(event.param_id, event.value));
            }
            _ => {}
        }
    }
}

/// Requests for the plug-in's main ports in the stem formats: the channel count, and for a
/// surround stem the speakers of the Nova layout it is, so a plugin with two layouts of one
/// count (5.1 and 6.0) gets the one the stem names.
fn main_port_requests(
    caps: &Caps,
    sidechain_port: Option<u32>,
    stem_in: u32,
    stem_out: u32,
) -> Vec<AudioPortConfigRequest> {
    let Some(ports) = &caps.audio_ports else {
        return Vec::new();
    };
    let main = |is_input: bool| -> Option<u32> {
        (0..ports.audio_port_count(is_input))
            .find(|&index| !(is_input && sidechain_port == Some(index)))
    };
    let request = |is_input: bool, port_index: u32, stem: u32| {
        let channel_count = stem_channels(stem);
        AudioPortConfigRequest {
            is_input,
            port_index,
            channel_count,
            port_type: match channel_count {
                1 => AudioPortType::Mono,
                2 => AudioPortType::Stereo,
                _ if is_ambisonic(stem) => AudioPortType::Ambisonic,
                _ => AudioPortType::Surround,
            },
            speakers: stem_speakers(stem),
            ambisonic: None,
        }
    };
    let mut requests = Vec::new();
    if stem_channels(stem_in) > 0
        && let Some(index) = main(true)
    {
        requests.push(request(true, index, stem_in));
    }
    if let Some(index) = main(false) {
        requests.push(request(false, index, stem_out));
    }
    requests
}

/// The speakers of the surround layout a stem format is; empty for mono, stereo and
/// ambisonics.
fn stem_speakers(stem: u32) -> nova_plugin_api::layout::SpeakerMask {
    use nova_manifest::layouts::{LayoutKindSpec, layout};
    let positions = nova_manifest::aax::aax_stem_layout(stem)
        .and_then(layout)
        .and_then(|spec| match spec.kind {
            LayoutKindSpec::Surround(positions) => Some(positions),
            _ => None,
        });
    positions.map_or_else(
        nova_plugin_api::layout::SpeakerMask::empty,
        nova_plugin_api::layout::SpeakerMask::from_positions,
    )
}

fn is_ambisonic(stem: u32) -> bool {
    use crate::sys::{
        AAX_eStemFormat_Ambi_1_ACN, AAX_eStemFormat_Ambi_2_ACN, AAX_eStemFormat_Ambi_3_ACN,
        AAX_eStemFormat_Ambi_4_ACN, AAX_eStemFormat_Ambi_5_ACN, AAX_eStemFormat_Ambi_6_ACN,
        AAX_eStemFormat_Ambi_7_ACN,
    };
    [
        AAX_eStemFormat_Ambi_1_ACN,
        AAX_eStemFormat_Ambi_2_ACN,
        AAX_eStemFormat_Ambi_3_ACN,
        AAX_eStemFormat_Ambi_4_ACN,
        AAX_eStemFormat_Ambi_5_ACN,
        AAX_eStemFormat_Ambi_6_ACN,
        AAX_eStemFormat_Ambi_7_ACN,
    ]
    .contains(&stem)
}
