//! Hosting VST3 plugins, through a C++ shim over the vendored VST3 SDK's hosting helpers
//! (`vst3/shim.cpp`, feature `vst3`).
//!
//! [`Vst3Module`] loads a `.vst3` bundle and lists its audio-module classes;
//! [`Vst3Instance`] creates one (component and edit controller). Parameter values are
//! normalised (0..1), as VST3 has them. [`activate`](Vst3Instance::activate) returns a
//! [`Vst3Processor`], a graph node that processes without allocating.

mod ffi;

use clap_sys::ext::params::{CLAP_PARAM_RESCAN_INFO, CLAP_PARAM_RESCAN_VALUES};
use std::ffi::{CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use nova_graph::{
    Event, EventBuffer, EventKind, Expression, Node, NodeLayout, NoteTarget, ProcessContext,
    Transport, block_chunks,
};
use nova_sync::SpscRing;
use raw_window_handle::RawWindowHandle;

use crate::description::{PluginDescription, PluginFormat, PortSummary, modified_time};
use crate::error::{HostError, ScanError, accepted};
use crate::fault::{DEFAULT_STALL_TIMEOUT, FaultState};
use crate::host::HostRequest;
use crate::instance::Tail;
use crate::io::{Block, Pointers, Precision, Scratch};
use crate::limits::{self, MAX_PORTS};
use crate::params::ParamInfo;
use crate::strings::{exact_utf16_field, fixed_text, fixed_utf16, utf16_field};
use crate::threads::MainThread;
use ffi::*;

mod buses;
mod menu;
mod module;
mod processor;
mod units;

pub use buses::Vst3Bus;
pub use menu::Vst3ContextMenu;
use module::parse_cid;
pub use module::{Vst3ClassInfo, Vst3Module, scan_bundle, unload_modules};
pub use processor::Vst3Processor;
pub use units::{Vst3ProgramList, Vst3Unit};

/// The plugin object, shared by an instance and its processor.
struct Plugin {
    raw: *mut NovaVst3Plugin,
    active: AtomicBool,
    /// What the processor caught the plugin doing, for the instance to report.
    faults: FaultState,
    main_thread: MainThread,
    /// The processor was dropped off the main thread: deactivating (a main-thread call)
    /// is left to the instance ([`settle`](Self::settle)).
    deactivation_owed: AtomicBool,
}

// SAFETY: main-thread calls come from the !Send instance, audio-thread calls from the
// processor (one thread at a time), as VST3 hosts call a plugin; a processor dropped on
// another thread leaves deactivation to the instance ([`Plugin::release_processor`]).
unsafe impl Send for Plugin {}
// SAFETY: as above.
unsafe impl Sync for Plugin {}

impl Plugin {
    /// The processor is going: deactivates now on the main thread, else at the
    /// instance's next use.
    fn release_processor(&self) {
        if self.main_thread.is_current() {
            self.deactivate();
        } else {
            self.deactivation_owed.store(true, Ordering::Release);
        }
    }

    /// Main thread: deactivates a plugin whose processor was dropped on another thread.
    fn settle(&self) {
        if self.deactivation_owed.swap(false, Ordering::AcqRel) {
            self.deactivate();
        }
    }

    fn deactivate(&self) {
        if self.active.swap(false, Ordering::AcqRel) {
            // SAFETY: active; the audio thread is done with it.
            unsafe { nova_vst3_deactivate(self.raw) };
        }
    }
}

impl Drop for Plugin {
    fn drop(&mut self) {
        if !self.main_thread.is_current() {
            // The instance went first and the processor was dropped elsewhere: nothing is
            // left on the main thread to hand the plugin to.
            log::warn!(
                target: "nova_plugin_host::threads",
                "a VST3 plugin is deactivated and destroyed off the main thread: drop its \
                 processor before its instance, or on the main thread"
            );
        }
        self.deactivate();
        // SAFETY: the last user.
        unsafe { nova_vst3_destroy(self.raw) };
    }
}

const QUEUE: usize = 1024;

/// IMidiMapping's controller number for channel pressure (`kAfterTouch`).
pub const CHANNEL_PRESSURE: u8 = 128;
/// IMidiMapping's controller number for pitch bend (`kPitchBend`).
pub const PITCH_BEND: u8 = 129;
/// IMidiMapping's controller number for program changes (`kCtrlProgramChange`, VST3 SDK
/// 3.6.12 on).
pub const PROGRAM_CHANGE: u8 = 130;
/// Event input buses whose MIDI the processor maps (more are rare; their MIDI is dropped).
const MAPPED_BUSES: usize = 4;
/// MIDI channels of an event bus: a row of the processor's maps each.
const MIDI_CHANNELS: usize = 16;
/// CC 0..=127, channel pressure and pitch bend.
const CONTROLLERS: usize = 130;
const NO_PARAM: u32 = u32::MAX;
const OUT_EVENTS: usize = 1024;

/// The row of the processor's maps for a MIDI channel of an event bus.
fn midi_row(bus: usize, channel: u8) -> usize {
    bus * MIDI_CHANNELS + usize::from(channel)
}

/// A hosted VST3 plugin (main-thread half).
pub struct Vst3Instance {
    plugin: Arc<Plugin>,
    info: Vst3ClassInfo,
    params_in: Arc<SpscRing<(u32, f64)>>,
    params_out: Arc<SpscRing<(u32, f64)>>,
    /// Each parameter's latest value set while inactive, for the next activation.
    params_while_inactive: std::collections::BTreeMap<u32, f64>,
    precision: Precision,
    /// The process mode of the next activation: offline or realtime.
    offline: bool,
    view_open: bool,
    /// The context menu the plugin popped up: target and position.
    menu_popup: Option<(crate::ContextMenuTarget, i32, i32)>,
    /// The host's own menu items, as last set (they lead every menu the plugin pops up).
    host_menu: Vec<crate::MenuItem>,
    _main_thread: std::marker::PhantomData<*const ()>,
}

impl Vst3Instance {
    /// Creates a class of a loaded module.
    ///
    /// # Errors
    ///
    /// [`HostError::CreateFailed`] if the class can't be created or initialised (the
    /// message says why).
    pub fn new(module: &Vst3Module, class: &Vst3ClassInfo) -> Result<Self, HostError> {
        let mut error = [0 as c_char; 512];
        // SAFETY: a loaded module and a class ID of 16 bytes.
        let raw = unsafe {
            nova_vst3_create(
                module.raw(),
                class.cid.as_ptr(),
                error.as_mut_ptr(),
                error.len() as i32,
            )
        };
        if raw.is_null() {
            return Err(HostError::CreateFailed(format!(
                "{}: {}",
                class.name,
                fixed_text(&error)
            )));
        }
        Ok(Self {
            plugin: Arc::new(Plugin {
                raw,
                active: AtomicBool::new(false),
                faults: FaultState::new(),
                main_thread: MainThread::here(),
                deactivation_owed: AtomicBool::new(false),
            }),
            info: class.clone(),
            params_in: Arc::new(SpscRing::new(QUEUE)),
            params_out: Arc::new(SpscRing::new(QUEUE)),
            params_while_inactive: std::collections::BTreeMap::new(),
            precision: Precision::F32,
            view_open: false,
            menu_popup: None,
            host_menu: Vec::new(),
            offline: false,
            _main_thread: std::marker::PhantomData,
        })
    }

    /// Loads a bundle and creates the class with this ID (the first, without one).
    ///
    /// # Errors
    ///
    /// - [`HostError::Scan`] if [`Vst3Module::load`] fails.
    /// - [`HostError::UnknownPlugin`] if the ID isn't 32 hex digits, or no class has it
    ///   (or, without an ID, the bundle has no class).
    /// - [`HostError::CreateFailed`] as [`new`](Self::new).
    pub fn load(path: &Path, class_id: Option<&str>) -> Result<Self, HostError> {
        let module = Vst3Module::load(path)?;
        let classes = module.classes();
        let class = match class_id {
            Some(id) => {
                let cid = parse_cid(id).ok_or_else(|| HostError::UnknownPlugin(id.into()))?;
                classes.iter().find(|class| class.cid == cid)
            }
            None => classes.first(),
        }
        .ok_or_else(|| HostError::UnknownPlugin(class_id.unwrap_or("").into()))?;
        Self::new(&module, class)
    }

    fn raw(&self) -> *mut NovaVst3Plugin {
        self.plugin.raw
    }

    /// The class this instance was created from.
    pub fn info(&self) -> &Vst3ClassInfo {
        &self.info
    }

    /// Whether the plugin is active: a [`Vst3Processor`] from
    /// [`activate`](Self::activate) is alive.
    pub fn is_active(&self) -> bool {
        self.plugin.settle();
        self.plugin.active.load(Ordering::Acquire)
    }

    /// Parameters, from the edit controller. Values are normalised (0..1); `module` is the
    /// parameter's unit path ("Parent/Child", empty for the root unit).
    pub fn params(&self) -> Vec<ParamInfo> {
        use clap_sys::ext::params::{
            CLAP_PARAM_IS_AUTOMATABLE, CLAP_PARAM_IS_BYPASS, CLAP_PARAM_IS_ENUM,
            CLAP_PARAM_IS_HIDDEN, CLAP_PARAM_IS_PERIODIC, CLAP_PARAM_IS_READONLY,
            CLAP_PARAM_IS_STEPPED,
        };
        let units = self.unit_paths();
        // SAFETY: a live plugin.
        let count = unsafe { nova_vst3_param_count(self.raw()) };
        (0..count)
            .filter_map(|index| {
                // SAFETY: plain data for the shim to fill.
                let mut info: NovaVst3ParamInfo = unsafe { std::mem::zeroed() };
                // SAFETY: a live plugin on the main thread; `info` is a local the shim fills during
                // the call.
                if !unsafe { nova_vst3_param_info(self.raw(), index, &mut info) } {
                    return None;
                }
                let mut flags = 0;
                for (vst3, clap) in [
                    (PARAM_CAN_AUTOMATE, CLAP_PARAM_IS_AUTOMATABLE),
                    (PARAM_IS_READ_ONLY, CLAP_PARAM_IS_READONLY),
                    (PARAM_IS_WRAP_AROUND, CLAP_PARAM_IS_PERIODIC),
                    (PARAM_IS_LIST, CLAP_PARAM_IS_ENUM),
                    (PARAM_IS_HIDDEN, CLAP_PARAM_IS_HIDDEN),
                    (PARAM_IS_BYPASS, CLAP_PARAM_IS_BYPASS),
                ] {
                    if info.flags & vst3 != 0 {
                        flags |= clap;
                    }
                }
                if info.step_count > 0 {
                    flags |= CLAP_PARAM_IS_STEPPED;
                }
                Some(ParamInfo {
                    id: info.id,
                    name: fixed_utf16(&info.title),
                    module: units
                        .iter()
                        .find(|(unit, _)| *unit == info.unit_id)
                        .map(|(_, path)| path.clone())
                        .unwrap_or_default(),
                    min: 0.0,
                    max: 1.0,
                    default: info.default_normalized,
                    flags,
                })
            })
            .collect()
    }

    /// A parameter's normalised value, from the controller.
    pub fn param_value(&self, id: u32) -> f64 {
        // SAFETY: a live plugin.
        unsafe { nova_vst3_param_get(self.raw(), id) }
    }

    /// Sets a parameter (normalised): on the controller now, and on the processor at the
    /// start of its next block (lock-free).
    ///
    /// # Errors
    ///
    /// [`HostError::InvalidArgument`] for a non-finite value; [`HostError::Refused`]
    /// while active, if the change queue is full (the controller has the value all the
    /// same).
    pub fn set_param(&mut self, id: u32, normalized: f64) -> Result<(), HostError> {
        if !normalized.is_finite() {
            return Err(HostError::InvalidArgument(format!(
                "{normalized} for parameter {id}"
            )));
        }
        let value = normalized.clamp(0.0, 1.0);
        // The controller's answer isn't checked: the processor gets the value either way,
        // as it would from automation.
        // SAFETY: a live plugin, main thread.
        unsafe { nova_vst3_param_set(self.raw(), id, value) };
        self.send_to_processor(id, value)
    }

    /// Queues a parameter value for the processor's next block. While inactive there is
    /// no processor to drain a queue, so each parameter's latest value is kept and
    /// handed to the next activation instead.
    fn send_to_processor(&mut self, id: u32, value: f64) -> Result<(), HostError> {
        if self.is_active() {
            accepted(
                self.params_in.push((id, value)),
                "queueing the parameter change (queue full)",
            )
        } else {
            self.params_while_inactive.insert(id, value);
            Ok(())
        }
    }

    /// The plugin's text for a normalised value; `None` if it gives none.
    pub fn param_to_text(&self, id: u32, normalized: f64) -> Option<String> {
        let mut text: ffi::Text = [0; 128];
        // SAFETY: a live plugin on the main thread; `text` is a local the shim fills
        // during the call.
        unsafe { nova_vst3_param_to_text(self.raw(), id, normalized, &mut text) }
            .then(|| fixed_utf16(&text))
    }

    /// The value `text` names, or `None` when the plugin can't read it (or it is longer
    /// than the 127 UTF-16 units VST3 passes).
    pub fn text_to_param(&self, id: u32, text: &str) -> Option<f64> {
        let text: ffi::Text = exact_utf16_field(text)?;
        let mut value = 0.0;
        // SAFETY: a live plugin on the main thread; `text` and `value` are locals that
        // outlive the call.
        unsafe { nova_vst3_param_from_text(self.raw(), id, &text, &mut value) }.then_some(value)
    }

    /// A normalised value in the parameter's own units.
    pub fn param_to_plain(&self, id: u32, normalized: f64) -> f64 {
        // SAFETY: a live plugin.
        unsafe { nova_vst3_param_to_plain(self.raw(), id, normalized) }
    }

    /// A value in the parameter's own units, normalised (0..1).
    pub fn param_to_normalized(&self, id: u32, plain: f64) -> f64 {
        // SAFETY: a live plugin.
        unsafe { nova_vst3_param_to_normalized(self.raw(), id, plain) }
    }

    /// Component and controller state in one blob (`NVS3`, then each part with its
    /// length).
    ///
    /// # Errors
    ///
    /// [`HostError::Refused`] if the component refuses `getState` (a controller that
    /// refuses saves an empty part).
    pub fn save_state(&self) -> Result<Vec<u8>, HostError> {
        unsafe extern "C" fn write(context: *mut c_void, data: *const c_void, size: i64) {
            // SAFETY: the context is the Vec below; the shim passes `size` bytes.
            let bytes = unsafe { &mut *(context as *mut Vec<u8>) };
            if !data.is_null() && size > 0 {
                // SAFETY: the shim passes `size` readable bytes at `data` (non-null and positive
                // checked above).
                bytes.extend_from_slice(unsafe {
                    std::slice::from_raw_parts(data as *const u8, size as usize)
                });
            }
        }
        let mut component = Vec::new();
        let mut controller = Vec::new();
        // SAFETY: valid callback and context.
        if !unsafe {
            nova_vst3_save_component(
                self.raw(),
                write,
                &mut component as *mut Vec<u8> as *mut c_void,
            )
        } {
            return Err(HostError::Refused("IComponent::getState"));
        }
        // SAFETY: a live plugin on the main thread; `write` gets the context passed here, the
        // `controller` Vec, which outlives the call.
        unsafe {
            nova_vst3_save_controller(
                self.raw(),
                write,
                &mut controller as *mut Vec<u8> as *mut c_void,
            )
        };
        let mut state = b"NVS3".to_vec();
        for part in [&component, &controller] {
            state.extend_from_slice(&(part.len() as u64).to_le_bytes());
            state.extend_from_slice(part);
        }
        Ok(state)
    }

    /// Restores state saved by [`save_state`](Self::save_state).
    ///
    /// # Errors
    ///
    /// [`HostError::State`] if the bytes aren't such a state; [`HostError::Refused`] if
    /// the plugin refuses them.
    pub fn load_state(&mut self, bytes: &[u8]) -> Result<(), HostError> {
        let bad = || HostError::State("not a Nova VST3 state".into());
        let rest = bytes.strip_prefix(b"NVS3").ok_or_else(bad)?;
        let mut parts = Vec::new();
        let mut rest = rest;
        for _ in 0..2 {
            let length = rest.get(..8).ok_or_else(bad)?;
            let length = u64::from_le_bytes(length.try_into().map_err(|_| bad())?) as usize;
            let part = rest
                .get(8..8usize.checked_add(length).ok_or_else(bad)?)
                .ok_or_else(bad)?;
            parts.push(part);
            rest = &rest[8 + length..];
        }
        // SAFETY: both slices live through the call.
        let ok = unsafe {
            nova_vst3_load(
                self.raw(),
                parts[0].as_ptr(),
                parts[0].len() as i64,
                parts[1].as_ptr(),
                parts[1].len() as i64,
            )
        };
        accepted(ok, "IComponent::setState")
    }

    /// Loads a `.vstpreset` file's bytes through the VST 3 SDK's `PresetFile::loadPreset`:
    /// refused unless the file is this class's, then the component state goes to the
    /// component and the controller, and a `Cont` chunk to the controller.
    ///
    /// # Errors
    ///
    /// [`HostError::Refused`] if the file isn't a preset of this class or the plugin
    /// refuses it.
    pub fn load_preset_file(&mut self, bytes: &[u8]) -> Result<(), HostError> {
        // SAFETY: a live plugin; the class ID and the bytes live through the call.
        let ok = unsafe {
            nova_vst3_load_preset(
                self.raw(),
                self.info.cid.as_ptr(),
                bytes.as_ptr(),
                bytes.len() as i64,
            )
        };
        accepted(ok, "PresetFile::loadPreset")
    }

    /// The root unit's programs (factory presets, as Nova's VST3 builds list them).
    pub fn programs(&self) -> Vec<String> {
        let mut list = 0;
        // SAFETY: a live plugin.
        let count = unsafe { nova_vst3_program_count(self.raw(), &mut list) };
        self.program_names(list, count)
    }

    /// Selects a root-unit program through its program-change parameter (the parameter
    /// VST3 gives the list's ID). The plugin may load it on its main thread, so keep the
    /// main loop running.
    ///
    /// # Errors
    ///
    /// - [`HostError::InvalidArgument`] if `index` is past the last program.
    /// - [`HostError::Unsupported`] if the list has no program-change parameter.
    /// - As [`set_param`](Self::set_param) for that parameter.
    pub fn select_program(&mut self, index: usize) -> Result<(), HostError> {
        let mut list = 0;
        // SAFETY: a live plugin.
        let count = unsafe { nova_vst3_program_count(self.raw(), &mut list) }.max(0) as usize;
        if index >= count {
            return Err(HostError::InvalidArgument(format!("no program {index}")));
        }
        self.set_program_param(list, index)
    }

    /// Whether the processor takes 64-bit buffers.
    pub fn supports_double_precision(&self) -> bool {
        // SAFETY: a live plugin.
        unsafe { nova_vst3_supports_double(self.raw()) }
    }

    /// The buffers the next activation hands the plugin.
    ///
    /// # Errors
    ///
    /// [`HostError::Active`] if the plugin is active; [`HostError::Unsupported`] for `F64`
    /// when the processor doesn't take 64-bit buffers.
    pub fn set_precision(&mut self, precision: Precision) -> Result<(), HostError> {
        if self.is_active() {
            return Err(HostError::Active);
        }
        if precision == Precision::F64 && !self.supports_double_precision() {
            return Err(HostError::Unsupported("64-bit processing"));
        }
        self.precision = precision;
        Ok(())
    }

    /// The tail; `None` before activation.
    pub fn tail(&self) -> Option<Tail> {
        if !self.is_active() {
            return None;
        }
        // SAFETY: an active plugin.
        let samples = unsafe { nova_vst3_tail(self.raw()) };
        Some(match samples {
            0 => Tail::None,
            u32::MAX => Tail::Infinite,
            samples => Tail::Samples(samples),
        })
    }

    /// Renders offline (faster or slower than real time) or in real time: the process mode
    /// `setupProcessing` gives the plugin, from the next activation on.
    pub fn set_offline(&mut self, offline: bool) {
        self.offline = offline;
    }

    /// Activates the plugin and returns its audio-thread half.
    ///
    /// # Errors
    ///
    /// - [`HostError::Active`] if it is already active.
    /// - [`HostError::InvalidArgument`] for a sample rate or `max_block` out of range.
    /// - [`HostError::Misbehaved`] if its buses or its latency are out of bounds (it is
    ///   deactivated again for a bad latency).
    /// - [`HostError::Refused`] if `setupProcessing` or `setActive` fails.
    pub fn activate(
        &mut self,
        sample_rate: f64,
        max_block: u32,
    ) -> Result<Vst3Processor, HostError> {
        if self.is_active() {
            return Err(HostError::Active);
        }
        limits::check_format(sample_rate, max_block)?;
        let all_inputs = self.checked_bus_channels(true)?;
        let all_outputs = self.checked_bus_channels(false)?;
        let inputs = self.active_bus_channels(true);
        let outputs = self.active_bus_channels(false);
        // SAFETY: an inactive plugin.
        let ok = unsafe {
            nova_vst3_activate(
                self.raw(),
                sample_rate,
                max_block as i32,
                self.precision == Precision::F64,
                crate::quirks::SWITCHED_OFF_BUSES_GET_BUFFERS,
                self.offline,
            )
        };
        accepted(ok, "setupProcessing / setActive")?;
        self.plugin.active.store(true, Ordering::Release);
        // SAFETY: active.
        let latency = limits::check_latency(unsafe { nova_vst3_latency(self.raw()) }, sample_rate)
            .inspect_err(|_| self.plugin.deactivate())?;
        self.plugin.faults.reset_overrun();
        let (midi_map, program_map) = self.midi_maps();
        let mut processor = Vst3Processor::new(
            self.plugin.clone(),
            self.params_in.clone(),
            self.params_out.clone(),
            &inputs,
            &outputs,
            (&all_inputs, &all_outputs),
            sample_rate,
            max_block as usize,
            latency,
            self.precision,
            self.info.name.clone(),
        );
        processor.midi_map = midi_map;
        processor.program_map = program_map;
        processor.backlog = std::mem::take(&mut self.params_while_inactive)
            .into_iter()
            .collect();
        Ok(processor)
    }

    /// The parameter a MIDI controller on `channel` of the first event input bus drives,
    /// through the plugin's IMidiMapping: `controller` is a CC number (0..=127),
    /// [`CHANNEL_PRESSURE`], [`PITCH_BEND`] or [`PROGRAM_CHANGE`].
    pub fn midi_mapping(&self, channel: u8, controller: u8) -> Option<u32> {
        self.midi_mapping_on(0, channel, controller)
    }

    /// As [`midi_mapping`](Self::midi_mapping), for any event input bus.
    pub fn midi_mapping_on(&self, bus: u32, channel: u8, controller: u8) -> Option<u32> {
        let mut id = 0;
        // SAFETY: a live plugin.
        unsafe {
            nova_vst3_midi_mapping(
                self.raw(),
                bus as i32,
                i16::from(channel),
                i16::from(controller),
                &mut id,
            )
        }
        .then_some(id)
    }

    /// Every mapped event bus's controller mapping and program-change parameter per
    /// channel, as the processor looks them up (read at activation).
    fn midi_maps(&self) -> (Vec<u32>, Vec<(u32, i32)>) {
        let buses = (self.event_buses_count(true) as usize).clamp(1, MAPPED_BUSES);
        let mut controllers = vec![NO_PARAM; buses * MIDI_CHANNELS * CONTROLLERS];
        let mut programs = vec![(NO_PARAM, 0); buses * MIDI_CHANNELS];
        let units = self.units();
        for bus in 0..buses {
            for channel in 0..MIDI_CHANNELS as u8 {
                let row = midi_row(bus, channel);
                for controller in 0..CONTROLLERS as u8 {
                    if let Some(id) = self.midi_mapping_on(bus as u32, channel, controller) {
                        controllers[row * CONTROLLERS + controller as usize] = id;
                    }
                }
                if let Some(program) = self.program_change_param_among(&units, bus as u32, channel)
                {
                    programs[row] = program;
                }
            }
        }
        (controllers, programs)
    }

    /// Deactivates the plugin, taking back its processor (dropping it does the same).
    ///
    /// # Errors
    ///
    /// [`HostError::ForeignProcessor`] if the processor belongs to another instance (it
    /// is dropped all the same, deactivating that one).
    pub fn deactivate(&mut self, processor: Vst3Processor) -> Result<(), HostError> {
        if !Arc::ptr_eq(&processor.plugin, &self.plugin) {
            return Err(HostError::ForeignProcessor);
        }
        drop(processor);
        Ok(())
    }

    /// What the plugin asked since the last call: restarts, latency or parameter changes,
    /// dirty state, edits and gestures from its editor (passed on to the processor),
    /// parameter outputs (passed on to the controller), a context menu it popped up and
    /// host items chosen from one, editor resizes.
    pub fn poll(&mut self) -> Vec<HostRequest> {
        self.plugin.settle();
        let mut requests = Vec::new();
        // Linux: the editor's descriptors and timers, which it registered with the frame's
        // `IRunLoop`.
        #[cfg(target_os = "linux")]
        // SAFETY: a live plugin, main thread.
        unsafe {
            nova_vst3_run_loop(self.raw())
        };
        // SAFETY: a live plugin, main thread.
        let flags = unsafe { nova_vst3_take_restart_flags(self.raw()) };
        if flags & (RESTART_RELOAD_COMPONENT | RESTART_IO_CHANGED) != 0 {
            requests.push(HostRequest::Restart);
        }
        if flags & RESTART_LATENCY_CHANGED != 0 {
            requests.push(HostRequest::LatencyChanged);
        }
        let rescan = param_rescan(flags);
        if rescan != 0 {
            requests.push(HostRequest::ParamsRescan(rescan));
        }
        // SAFETY: a live plugin on the main thread; the call takes no pointers.
        if unsafe { nova_vst3_take_dirty(self.raw()) } {
            requests.push(HostRequest::StateDirty);
        }
        let (mut id, mut value, mut kind) = (0, 0.0, 0);
        // SAFETY: a live plugin on the main thread; `id`, `value` and `kind` are locals the shim
        // writes during the call.
        while unsafe { nova_vst3_pop_edit(self.raw(), &mut id, &mut value, &mut kind) } {
            match kind {
                EDIT_VALUE => {
                    // A full queue drops the edit for the processor; the controller has it.
                    let _ = self.send_to_processor(id, value);
                    requests.push(HostRequest::ParamChanged { id, value });
                }
                EDIT_BEGIN | EDIT_END => requests.push(HostRequest::ParamGesture {
                    id,
                    begin: kind == EDIT_BEGIN,
                }),
                _ => {}
            }
        }
        while let Some((id, value)) = self.params_out.pop() {
            // The processor already has the value: a controller that refuses it leaves
            // nothing to undo.
            // SAFETY: main thread.
            unsafe { nova_vst3_param_set(self.raw(), id, value) };
            requests.push(HostRequest::ParamChanged { id, value });
        }
        self.plugin
            .faults
            .report(&self.info.name, DEFAULT_STALL_TIMEOUT, &mut requests);
        self.take_menu_requests(&mut requests);
        let (mut width, mut height) = (0, 0);
        // SAFETY: a live plugin on the main thread; `width` and `height` are locals the shim writes
        // during the call.
        if unsafe { nova_vst3_take_resize_request(self.raw(), &mut width, &mut height) } {
            requests.push(HostRequest::GuiResize {
                width: width.max(0) as u32,
                height: height.max(0) as u32,
            });
        }
        requests
    }

    fn platform() -> &'static std::ffi::CStr {
        if cfg!(target_os = "macos") {
            c"NSView"
        } else if cfg!(windows) {
            c"HWND"
        } else {
            c"X11EmbedWindowID"
        }
    }

    /// Whether the plugin has an editor for this platform.
    pub fn has_gui(&self) -> bool {
        // SAFETY: a live plugin; a static platform string.
        unsafe { nova_vst3_view_supported(self.raw(), Self::platform().as_ptr()) }
    }

    /// Opens the editor inside `parent` (an NSView, HWND or X11 window). Returns its size.
    ///
    /// # Errors
    ///
    /// [`HostError::InvalidArgument`] for a window of another kind;
    /// [`HostError::Refused`] if an editor is already open, or the plugin has none for
    /// this platform or it fails to attach.
    pub fn create_gui(&mut self, parent: RawWindowHandle) -> Result<(u32, u32), HostError> {
        let pointer: *mut c_void = match parent {
            RawWindowHandle::AppKit(h) => h.ns_view.as_ptr(),
            RawWindowHandle::Win32(h) => h.hwnd.get() as *mut c_void,
            RawWindowHandle::Xlib(h) => h.window as *mut c_void,
            RawWindowHandle::Xcb(h) => h.window.get() as usize as *mut c_void,
            _ => {
                return Err(HostError::InvalidArgument(
                    "unsupported window handle".into(),
                ));
            }
        };
        let (mut width, mut height) = (0, 0);
        // SAFETY: the caller's live window on the main thread.
        let ok = unsafe {
            nova_vst3_view_open(
                self.raw(),
                pointer,
                Self::platform().as_ptr(),
                &mut width,
                &mut height,
            )
        };
        accepted(ok, "IPlugView::attached")?;
        self.view_open = true;
        Ok((width.max(0) as u32, height.max(0) as u32))
    }

    /// The open editor's size in pixels; `None` without one.
    pub fn gui_size(&self) -> Option<(u32, u32)> {
        let (mut width, mut height) = (0, 0);
        // SAFETY: a live plugin.
        unsafe { nova_vst3_view_size(self.raw(), &mut width, &mut height) }
            .then_some((width.max(0) as u32, height.max(0) as u32))
    }

    /// Whether the open editor can be resized (`IPlugView::canResize`).
    pub fn can_resize_gui(&self) -> bool {
        // SAFETY: a live plugin.
        unsafe { nova_vst3_view_can_resize(self.raw()) }
    }

    /// Resizes the open editor (after the host resized its parent).
    ///
    /// # Errors
    ///
    /// [`HostError::Refused`] if no editor is open or it refuses the size.
    pub fn set_gui_size(&mut self, width: u32, height: u32) -> Result<(), HostError> {
        // SAFETY: a live plugin.
        accepted(
            unsafe { nova_vst3_view_resize(self.raw(), width as i32, height as i32) },
            "IPlugView::onSize",
        )
    }

    /// Closes the editor, if open (also done when the instance is dropped).
    pub fn destroy_gui(&mut self) {
        if std::mem::take(&mut self.view_open) {
            // SAFETY: main thread.
            unsafe { nova_vst3_view_close(self.raw()) };
        }
    }
}

impl std::fmt::Debug for Vst3Instance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vst3Instance")
            .field("id", &self.info.id())
            .field("name", &self.info.name)
            .field("active", &self.plugin.active.load(Ordering::Acquire))
            .field("precision", &self.precision)
            .field("view_open", &self.view_open)
            .finish_non_exhaustive()
    }
}

impl Drop for Vst3Instance {
    fn drop(&mut self) {
        self.destroy_gui();
    }
}

/// The `CLAP_PARAM_RESCAN_*` flags [`HostRequest::ParamsRescan`] carries, for the
/// parameter bits of a `restartComponent` call: changed values, and changed titles
/// (with which VST3 also means defaults and flags).
fn param_rescan(restart_flags: i32) -> u32 {
    let mut rescan = 0;
    if restart_flags & RESTART_PARAM_VALUES_CHANGED != 0 {
        rescan |= CLAP_PARAM_RESCAN_VALUES;
    }
    if restart_flags & RESTART_PARAM_TITLES_CHANGED != 0 {
        rescan |= CLAP_PARAM_RESCAN_INFO;
    }
    rescan
}

#[cfg(test)]
mod tests;
