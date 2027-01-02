//! Hosting Audio Unit v2 plugins (macOS), through AudioToolbox.
//!
//! Components are found in the system's registry ([`registered_components`]) or read from
//! a `.component` bundle's Info.plist without running its code ([`bundle_components`]).
//! [`AuInstance`] creates one (from the registry, or from a bundle registered for this
//! process only, so a build can be tested without installing it), and its
//! [`activate`](AuInstance::activate) returns an [`AuProcessor`] that renders without
//! allocating and is a graph node.

pub(crate) mod ffi;
mod gui;

use std::collections::VecDeque;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use nova_graph::{
    EventBuffer, EventKind, Node, NodeLayout, ProcessContext, Transport, block_chunks,
};

use crate::description::{PluginDescription, PluginFormat, PortSummary, modified_time};
use crate::error::{HostError, ScanError};
use crate::fault::{DEFAULT_STALL_TIMEOUT, FaultState};
use crate::instance::Tail;
use crate::io::{Block, Precision, Scratch};
use crate::limits::{self, MAX_PORTS};
use crate::params::ParamInfo;
use crate::quirks;
use crate::threads::MainThread;
use ffi::*;

mod buses;
mod components;
mod midi;
mod params;
mod processor;
mod render;
mod v3;

mod class_info;
use components::*;
pub use components::{
    AuComponentInfo, AuDescription, bundle_components, default_search_paths, register_bundle,
    registered_components, scan_bundle, v3_components,
};
pub use gui::AuGui;
pub use processor::AuProcessor;
use render::*;
pub use v3::{AuApi, AuInstantiateOptions, AuLoading, AuUserPreset, AuV3Param};

mod listener;
mod unit;
use listener::*;
use unit::*;

/// A hosted Audio Unit (main-thread half).
pub struct AuInstance {
    pub(crate) unit: Arc<Unit>,
    precision: Precision,
    info: AuComponentInfo,
    /// Parameters the event listener is registered for.
    listened: Vec<u32>,
    /// The MIDI protocol asked for with [`set_host_midi_protocol`](Self::set_host_midi_protocol).
    host_midi_protocol: Option<MidiProtocol>,
    /// The unit's `AUAudioUnit`, when it was created through `AVAudioUnit` (v3 extras:
    /// the full parameter tree, document state, user presets).
    au_audio_unit: Option<v3::ObjcObject>,
    /// The open editor's view, watched for sizes it takes by itself.
    editor_watch: std::cell::RefCell<Option<gui::ViewWatch>>,
    _main_thread: std::marker::PhantomData<*const ()>,
}

/// A MIDI protocol, as Audio Units negotiate them (`kAudioUnitProperty_HostMIDIProtocol`,
/// `kAudioUnitProperty_AudioUnitMIDIProtocol`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MidiProtocol {
    /// MIDI 1.0 (as Universal MIDI Packets of message type 2 on the event-list path).
    Midi1,
    /// MIDI 2.0 (message type 4).
    Midi2,
}

impl MidiProtocol {
    fn raw(self) -> i32 {
        match self {
            Self::Midi1 => 1,
            Self::Midi2 => 2,
        }
    }

    fn from_raw(raw: i32) -> Option<Self> {
        match raw {
            1 => Some(Self::Midi1),
            2 => Some(Self::Midi2),
            _ => None,
        }
    }
}

impl AuInstance {
    /// Creates a component from the system's registry (or one registered for this
    /// process by [`register_bundle`]).
    ///
    /// # Errors
    ///
    /// - [`HostError::UnknownPlugin`] if no component has these codes, or the one found
    ///   implements the other API.
    /// - [`HostError::CreateFailed`] if the component can't be created.
    /// - [`HostError::TimedOut`] if an asynchronous creation (v3 units) doesn't finish in
    ///   time.
    pub fn new(description: AuDescription) -> Result<Self, HostError> {
        Self::new_with_api(description, AuApi::Any)
    }

    /// [`new`](Self::new) for a component of one API only: a component of these codes that
    /// implements the other is refused, not hosted in its place (see [`AuApi`]).
    ///
    /// # Errors
    ///
    /// - [`HostError::UnknownPlugin`] if no component has these codes, or the one found
    ///   implements the other API.
    /// - [`HostError::CreateFailed`] if the component can't be created.
    /// - [`HostError::TimedOut`] if an asynchronous creation (v3 units) doesn't finish in
    ///   time.
    pub fn new_with_api(description: AuDescription, api: AuApi) -> Result<Self, HostError> {
        // A bundle this process registered is an AU v2 by construction.
        if api != AuApi::V3
            && let Some(component) = registered_component(&description)
        {
            return Self::from_registered(component, description);
        }
        let raw = description.raw();
        // SAFETY: a valid description.
        let component = unsafe { AudioComponentFindNext(ptr::null_mut(), &raw) };
        if component.is_null() {
            return Err(HostError::UnknownPlugin(description.id()));
        }
        let info = component_info(component).ok_or(HostError::CreateFailed(description.id()))?;
        if !api.accepts(&info) {
            return Err(v3::api_mismatch(&description, api));
        }
        Self::create(component)
    }

    /// Creates a component this process registered from a bundle. Its factory is an AU v2
    /// one, so it is made synchronously even when AudioToolbox reports the flags of a v3
    /// extension registered with the same codes (an AUv3 build of the same plugin: the
    /// registry merges the two descriptions).
    fn from_registered(
        component: AudioComponent,
        description: AuDescription,
    ) -> Result<Self, HostError> {
        let mut info =
            component_info(component).ok_or(HostError::CreateFailed(description.id()))?;
        if info.is_v3() {
            info.flags &= !(kAudioComponentFlag_IsV3AudioUnit
                | kAudioComponentFlag_RequiresAsyncInstantiation);
        } else if info.requires_async_instantiation() {
            return Self::instantiate_component(component, info, AuInstantiateOptions::default());
        }
        Self::create_v2(component, info)
    }

    /// Registers a `.component` bundle for this process and creates one of its
    /// components (the first, without `description`): that bundle's, also when another
    /// bundle registered here holds a component of the same codes (another build).
    ///
    /// # Errors
    ///
    /// - [`HostError::Scan`] if [`register_bundle`] fails.
    /// - [`HostError::UnknownPlugin`] if the bundle has no such component (or none).
    /// - [`HostError::CreateFailed`] or [`HostError::TimedOut`] as [`new`](Self::new).
    pub fn from_bundle(path: &Path, description: Option<AuDescription>) -> Result<Self, HostError> {
        let descriptions = register_bundle(path)?;
        let wanted = match description {
            Some(description) if descriptions.contains(&description) => description,
            Some(description) => return Err(HostError::UnknownPlugin(description.id())),
            None => *descriptions
                .first()
                .ok_or_else(|| HostError::UnknownPlugin(path.display().to_string()))?,
        };
        let component = registered_component_in(path, &wanted)
            .ok_or_else(|| HostError::UnknownPlugin(wanted.id()))?;
        Self::from_registered(component, wanted)
    }

    /// Creates an instance of `component`: v3 units (and any unit that asks for it)
    /// asynchronously, as AudioToolbox requires, with [`AuInstantiateOptions::default`].
    fn create(component: AudioComponent) -> Result<Self, HostError> {
        let info = component_info(component).ok_or(HostError::CreateFailed("AU".into()))?;
        if info.is_v3() || info.requires_async_instantiation() {
            return Self::instantiate_component(component, info, AuInstantiateOptions::default());
        }
        Self::create_v2(component, info)
    }

    /// Creates a v2 component synchronously (`AudioComponentInstanceNew`).
    fn create_v2(component: AudioComponent, info: AuComponentInfo) -> Result<Self, HostError> {
        let mut unit = ptr::null_mut();
        // SAFETY: a registered component.
        let created = unsafe { AudioComponentInstanceNew(component, &mut unit) };
        if created != 0 || unit.is_null() {
            return Err(HostError::CreateFailed(info.description.id()));
        }
        Ok(Self::wrap(info, unit, None, None))
    }

    /// Takes over a created AudioUnit: listeners, then the instance. `owner` owns the unit
    /// when set (else the instance disposes it); `au_audio_unit` is its v3 object, when known.
    fn wrap(
        info: AuComponentInfo,
        unit: AudioUnit,
        owner: Option<v3::ObjcObject>,
        au_audio_unit: Option<v3::ObjcObject>,
    ) -> Self {
        let param_events: Box<ParamEvents> =
            Box::new(Mutex::new(VecDeque::with_capacity(PARAM_EVENTS)));
        let listener = Listener::new(&param_events);
        let unit = Arc::new(Unit {
            unit,
            initialized: AtomicBool::new(false),
            faults: FaultState::new(),
            main_thread: MainThread::here(),
            released: Mutex::new(None),
            changes: Box::new(std::sync::atomic::AtomicU32::new(0)),
            listener,
            param_events,
            owner,
        });
        let refcon = &*unit.changes as *const std::sync::atomic::AtomicU32 as *mut c_void;
        for (property, _) in LISTENED {
            // SAFETY: a live unit; the refcon outlives the listener (removed in Drop).
            unsafe { AudioUnitAddPropertyListener(unit.unit, property, property_changed, refcon) };
        }
        let mut instance = Self {
            unit,
            precision: Precision::F32,
            info,
            listened: Vec::new(),
            host_midi_protocol: None,
            au_audio_unit,
            editor_watch: std::cell::RefCell::default(),
            _main_thread: std::marker::PhantomData,
        };
        instance.listen_to_params();
        instance
    }

    /// Registers the event listener for value changes and gestures of every parameter
    /// not registered yet.
    fn listen_to_params(&mut self) {
        let Some(listener) = self.unit.listener.as_ref().map(|l| l.listener) else {
            return;
        };
        for info in self.params() {
            if self.listened.contains(&info.id) {
                continue;
            }
            for kind in [
                kAudioUnitEvent_ParameterValueChange,
                kAudioUnitEvent_BeginParameterChangeGesture,
                kAudioUnitEvent_EndParameterChangeGesture,
            ] {
                let event = AudioUnitEvent {
                    mEventType: kind,
                    mArgument: AudioUnitEventTarget {
                        mAudioUnit: self.raw(),
                        mID: info.id,
                        mScope: kAudioUnitScope_Global,
                        mElement: 0,
                    },
                };
                // SAFETY: a live listener and unit.
                unsafe { AUEventListenerAddEventType(listener, ptr::null_mut(), &event) };
            }
            self.listened.push(info.id);
        }
    }

    /// Changes a parameter the way the unit's own editor does (`AUParameterSet`, which
    /// tells every listener, this host's included).
    ///
    /// # Errors
    ///
    /// [`HostError::Status`] if `AUParameterSet` fails (an unknown parameter, say).
    pub fn set_param_notifying(&mut self, id: u32, value: f32) -> Result<(), HostError> {
        let parameter = AudioUnitEventTarget {
            mAudioUnit: self.raw(),
            mID: id,
            mScope: kAudioUnitScope_Global,
            mElement: 0,
        };
        status(
            "AUParameterSet",
            // SAFETY: a live unit; no sending listener, so this host hears it too.
            unsafe { AUParameterSet(ptr::null_mut(), ptr::null_mut(), &parameter, value, 0) },
        )
    }

    /// Starts or ends a gesture on a parameter the way an AU editor does
    /// (`AUEventListenerNotify`).
    ///
    /// # Errors
    ///
    /// [`HostError::Status`] if `AUEventListenerNotify` fails.
    pub fn notify_param_gesture(&mut self, id: u32, begin: bool) -> Result<(), HostError> {
        let event = AudioUnitEvent {
            mEventType: if begin {
                kAudioUnitEvent_BeginParameterChangeGesture
            } else {
                kAudioUnitEvent_EndParameterChangeGesture
            },
            mArgument: AudioUnitEventTarget {
                mAudioUnit: self.raw(),
                mID: id,
                mScope: kAudioUnitScope_Global,
                mElement: 0,
            },
        };
        status(
            "AUEventListenerNotify",
            // SAFETY: a live unit.
            unsafe { AUEventListenerNotify(ptr::null_mut(), ptr::null_mut(), &event) },
        )
    }

    /// Asks the unit to send its MIDI output in this protocol on the event-list (UMP) path
    /// (`kAudioUnitProperty_HostMIDIProtocol`; inactive only). Units that don't know the
    /// property refuse it.
    ///
    /// # Errors
    ///
    /// [`HostError::Active`] if the unit is active; [`HostError::Status`] if it refuses
    /// the property.
    pub fn set_host_midi_protocol(&mut self, protocol: MidiProtocol) -> Result<(), HostError> {
        if self.is_active() {
            return Err(HostError::Active);
        }
        status(
            "kAudioUnitProperty_HostMIDIProtocol",
            set(
                self.raw(),
                kAudioUnitProperty_HostMIDIProtocol,
                kAudioUnitScope_Global,
                0,
                &protocol.raw(),
            ),
        )?;
        self.host_midi_protocol = Some(protocol);
        Ok(())
    }

    /// The MIDI protocol the unit prefers to receive (`kAudioUnitProperty_AudioUnitMIDIProtocol`).
    pub fn midi_protocol(&self) -> Option<MidiProtocol> {
        get::<i32>(
            self.raw(),
            kAudioUnitProperty_AudioUnitMIDIProtocol,
            kAudioUnitScope_Global,
            0,
        )
        .and_then(MidiProtocol::from_raw)
    }

    pub(crate) fn raw(&self) -> AudioUnit {
        self.unit.unit
    }

    /// The component this instance was created from.
    pub fn info(&self) -> &AuComponentInfo {
        &self.info
    }

    /// The component's codes.
    pub fn description(&self) -> AuDescription {
        self.info.description
    }

    /// Whether the unit is initialised: an [`AuProcessor`] from
    /// [`activate`](Self::activate) is alive.
    pub fn is_active(&self) -> bool {
        self.unit.settle();
        self.unit.initialized.load(Ordering::Acquire)
    }

    fn element_count(&self, scope: u32) -> u32 {
        get::<u32>(self.raw(), kAudioUnitProperty_ElementCount, scope, 0).unwrap_or(0)
    }

    /// Runs a property call; when the unit answers that it must be initialised first
    /// ([`quirks::wants_initialising_first`]), initialises it with its current formats
    /// around a second try, as a host restoring a session would.
    fn initialized_call(&self, mut call: impl FnMut() -> OSStatus) -> OSStatus {
        let code = call();
        if !quirks::wants_initialising_first(code) || self.is_active() {
            return code;
        }
        // SAFETY: an uninitialised unit, initialised and uninitialised around one call.
        if unsafe { AudioUnitInitialize(self.raw()) } != 0 {
            return code;
        }
        let code = call();
        // SAFETY: the unit this instance owns, initialised just above; nothing else uses it during
        // the call (main thread, not active).
        unsafe { AudioUnitUninitialize(self.raw()) };
        code
    }

    /// The unit's state (`kAudioUnitProperty_ClassInfo`) as a binary property list.
    ///
    /// # Errors
    ///
    /// [`HostError::Status`] or [`HostError::Refused`] if the unit gives no state;
    /// [`HostError::State`] if it can't be serialised.
    pub fn save_state(&self) -> Result<Vec<u8>, HostError> {
        let mut list: CFTypeRef = ptr::null();
        let code = self.initialized_call(|| {
            let mut size = size_of::<CFTypeRef>() as u32;
            // SAFETY: storage for one CF reference.
            unsafe {
                AudioUnitGetProperty(
                    self.raw(),
                    kAudioUnitProperty_ClassInfo,
                    kAudioUnitScope_Global,
                    0,
                    &mut list as *mut CFTypeRef as *mut c_void,
                    &mut size,
                )
            }
        });
        status("kAudioUnitProperty_ClassInfo", code)?;
        if list.is_null() {
            return Err(HostError::Refused("kAudioUnitProperty_ClassInfo"));
        }
        // SAFETY: an owned property list from the unit (checked non-null), released
        // once serialised.
        unsafe {
            let bytes = v3::plist_bytes(list);
            CFRelease(list);
            bytes
        }
    }

    /// Restores state saved by [`save_state`](Self::save_state).
    ///
    /// # Errors
    ///
    /// [`HostError::State`] if the bytes aren't a property list; [`HostError::Status`] if
    /// the unit refuses it.
    pub fn load_state(&mut self, bytes: &[u8]) -> Result<(), HostError> {
        self.load_class_info(bytes, false)
    }

    /// Loads an `.aupreset` file's bytes: the class info of this unit, refused when it
    /// names no unit or another.
    ///
    /// # Errors
    ///
    /// As [`load_state`](Self::load_state).
    pub fn load_preset_file(&mut self, bytes: &[u8]) -> Result<(), HostError> {
        self.load_class_info(bytes, true)
    }

    /// Sets the class info `bytes` hold, checked first ([`class_info::check_class_info`]).
    fn load_class_info(&mut self, bytes: &[u8], named: bool) -> Result<(), HostError> {
        let list = v3::plist_from_bytes(bytes)?;
        // SAFETY: the list was just created; it is released on every path below.
        let checked =
            unsafe { class_info::check_class_info(list, &self.info().description, named) };
        if let Err(refused) = checked {
            // SAFETY: created above.
            unsafe { CFRelease(list) };
            return Err(refused);
        }
        let code = self.initialized_call(|| {
            set(
                self.raw(),
                kAudioUnitProperty_ClassInfo,
                kAudioUnitScope_Global,
                0,
                &list,
            )
        });
        let result = status("kAudioUnitProperty_ClassInfo", code);
        // SAFETY: created above.
        unsafe { CFRelease(list) };
        result
    }

    /// Factory presets: `(number, name)`.
    pub fn factory_presets(&self) -> Vec<(i32, String)> {
        let Some(array) = get::<CFArrayRef>(
            self.raw(),
            kAudioUnitProperty_FactoryPresets,
            kAudioUnitScope_Global,
            0,
        ) else {
            return Vec::new();
        };
        if array.is_null() {
            return Vec::new();
        }
        // SAFETY: an owned array of AUPreset pointers (released below).
        let presets = unsafe {
            (0..CFArrayGetCount(array))
                .filter_map(|index| {
                    let preset = CFArrayGetValueAtIndex(array, index) as *const AUPreset;
                    preset
                        .as_ref()
                        .map(|preset| (preset.presetNumber, cf_string(preset.presetName)))
                })
                .collect()
        };
        // SAFETY: `array` is the owned array the property call copied out above; the names read
        // from it were copied into `presets`, so this is its last use.
        unsafe { CFRelease(array) };
        presets
    }

    /// Loads a factory preset by number (`kAudioUnitProperty_PresentPreset`).
    ///
    /// # Errors
    ///
    /// [`HostError::Status`] if the unit refuses the preset.
    pub fn load_factory_preset(&mut self, number: i32) -> Result<(), HostError> {
        let preset = AUPreset {
            presetNumber: number,
            presetName: ptr::null(),
        };
        status(
            "kAudioUnitProperty_PresentPreset",
            set(
                self.raw(),
                kAudioUnitProperty_PresentPreset,
                kAudioUnitScope_Global,
                0,
                &preset,
            ),
        )
    }

    /// The unit's latency, in samples at `sample_rate`.
    pub fn latency_samples(&self, sample_rate: f64) -> u32 {
        let seconds = get::<f64>(
            self.raw(),
            kAudioUnitProperty_Latency,
            kAudioUnitScope_Global,
            0,
        )
        .unwrap_or(0.0);
        // A unit that answers with something other than a time has no latency the host
        // can compensate; one too long to compensate is refused at activation.
        if seconds.is_nan() {
            return 0;
        }
        (seconds * sample_rate).round().max(0.0) as u32
    }

    /// The unit's tail at `sample_rate`; `None` if it doesn't answer
    /// `kAudioUnitProperty_TailTime`.
    pub fn tail(&self, sample_rate: f64) -> Option<Tail> {
        let seconds = get::<f64>(
            self.raw(),
            kAudioUnitProperty_TailTime,
            kAudioUnitScope_Global,
            0,
        )?;
        let samples = (seconds * sample_rate).round().max(0.0);
        Some(if seconds.is_infinite() || seconds > 1.0e6 {
            Tail::Infinite
        } else if samples == 0.0 || samples.is_nan() {
            Tail::None
        } else {
            Tail::Samples(samples as u32)
        })
    }

    /// Offline (non-real-time) rendering. Returns whether the unit took it.
    pub fn set_offline(&self, offline: bool) -> bool {
        let value = u32::from(offline);
        set(
            self.raw(),
            kAudioUnitProperty_OfflineRender,
            kAudioUnitScope_Global,
            0,
            &value,
        ) == 0
    }

    /// What changed since the last call.
    ///
    /// Parameter values and gestures from the unit's own editor or the unit itself come
    /// from its `AUEventListener` events, as plain values in the order they happened.
    /// AudioToolbox delivers them asynchronously, so call this from a timer. Property
    /// notifications report latency, tail, parameter list or info, stream formats, and the
    /// current preset (as [`HostRequest::PresetLoaded`](crate::HostRequest::PresetLoaded)
    /// with the preset's name as its key).
    pub fn poll(&mut self) -> Vec<crate::HostRequest> {
        use crate::HostRequest;
        self.unit.settle();
        let bits = self.unit.changes.swap(0, Ordering::AcqRel);
        if let Some(listener) = &self.unit.listener {
            listener.flush();
        }
        let events: Vec<ParamEvent> = {
            let mut queue = self
                .unit
                .param_events
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            queue.drain(..).collect()
        };
        let mut requests: Vec<HostRequest> = events
            .into_iter()
            .map(|event| match event {
                ParamEvent::Value(id, value) => HostRequest::ParamChanged {
                    id,
                    value: f64::from(value),
                },
                ParamEvent::Gesture(id, begin) => HostRequest::ParamGesture { id, begin },
            })
            .filter(|request| {
                !matches!(request, HostRequest::ParamChanged { value, .. } if !value.is_finite())
            })
            .collect();
        if bits & changed::STATE != 0 {
            requests.push(HostRequest::StateDirty);
        }
        if bits & changed::LATENCY != 0 {
            requests.push(HostRequest::LatencyChanged);
        }
        if bits & changed::TAIL != 0 {
            requests.push(HostRequest::TailChanged);
        }
        if bits & changed::PARAMETERS != 0 {
            self.listen_to_params();
            requests.push(HostRequest::ParamsRescan(
                clap_sys::ext::params::CLAP_PARAM_RESCAN_ALL,
            ));
        }
        if bits & changed::FORMAT != 0 {
            requests.push(HostRequest::AudioPortsRescan(
                clap_sys::ext::audio_ports::CLAP_AUDIO_PORTS_RESCAN_CHANNEL_COUNT,
            ));
        }
        if bits & changed::PRESET != 0 {
            requests.push(HostRequest::PresetLoaded {
                location: crate::PresetLocation::Plugin,
                load_key: self
                    .current_preset()
                    .map(|(_, name)| name)
                    .unwrap_or_default(),
            });
        }
        requests.extend(self.editor_resized());
        self.unit.faults.report(
            &self.info.vendor_and_name().1,
            DEFAULT_STALL_TIMEOUT,
            &mut requests,
        );
        requests
    }

    /// The current preset `(number, name)` (`kAudioUnitProperty_PresentPreset`).
    pub fn current_preset(&self) -> Option<(i32, String)> {
        let preset: AUPreset = get(
            self.raw(),
            kAudioUnitProperty_PresentPreset,
            kAudioUnitScope_Global,
            0,
        )?;
        // SAFETY: the property hands the host a retained name (or null).
        let name = unsafe { cf_string(preset.presetName) };
        if !preset.presetName.is_null() {
            // SAFETY: that retained name, read above.
            unsafe { CFRelease(preset.presetName) };
        }
        Some((preset.presetNumber, name))
    }

    /// Whether the unit takes 64-bit float buffers: asks it to accept a 64-bit stream
    /// format on its main output (and puts the old one back). Inactive only.
    pub fn supports_double_precision(&self) -> bool {
        if self.is_active() {
            return self.precision == Precision::F64;
        }
        let Some(current) = get::<AudioStreamBasicDescription>(
            self.raw(),
            kAudioUnitProperty_StreamFormat,
            kAudioUnitScope_Output,
            0,
        ) else {
            return false;
        };
        let wide = sample_format(
            current.mSampleRate,
            current.mChannelsPerFrame,
            Precision::F64,
        );
        let accepted = set(
            self.raw(),
            kAudioUnitProperty_StreamFormat,
            kAudioUnitScope_Output,
            0,
            &wide,
        ) == 0;
        // Unchecked: activation sets every bus's format, and the channel count a refused
        // restore would leave is the same.
        set(
            self.raw(),
            kAudioUnitProperty_StreamFormat,
            kAudioUnitScope_Output,
            0,
            &current,
        );
        // The probe isn't a format change the host should hear about.
        self.unit
            .changes
            .fetch_and(!changed::FORMAT, Ordering::AcqRel);
        accepted
    }

    /// The buffers the next activation uses. Most Audio Units take only 32-bit floats;
    /// [`AuProcessor::process_block_f64`] converts for those.
    ///
    /// # Errors
    ///
    /// [`HostError::Active`] if the unit is active; [`HostError::Unsupported`] for `F64`
    /// when it takes no 64-bit stream format.
    pub fn set_precision(&mut self, precision: Precision) -> Result<(), HostError> {
        if self.is_active() {
            return Err(HostError::Active);
        }
        if precision == Precision::F64 && !self.supports_double_precision() {
            return Err(HostError::Unsupported("64-bit stream formats"));
        }
        self.precision = precision;
        Ok(())
    }

    /// Initialises the unit for `sample_rate` and blocks up to `max_block`, and returns
    /// its render half.
    ///
    /// # Errors
    ///
    /// - [`HostError::Active`] if it is already active.
    /// - [`HostError::InvalidArgument`] for a sample rate or `max_block` out of range.
    /// - [`HostError::Misbehaved`] if its buses or its latency are out of bounds.
    /// - [`HostError::Status`] if it refuses the block size, a stream format, the render
    ///   callback or `AudioUnitInitialize`.
    pub fn activate(&mut self, sample_rate: f64, max_block: u32) -> Result<AuProcessor, HostError> {
        if self.is_active() {
            return Err(HostError::Active);
        }
        limits::check_format(sample_rate, max_block)?;
        for (input, scope) in [
            (true, kAudioUnitScope_Input),
            (false, kAudioUnitScope_Output),
        ] {
            limits::check_port_count(input, self.element_count(scope))?;
            limits::check_ports(input, &self.bus_channels(input))?;
        }
        let unit = self.raw();
        status(
            "kAudioUnitProperty_MaximumFramesPerSlice",
            set(
                unit,
                kAudioUnitProperty_MaximumFramesPerSlice,
                kAudioUnitScope_Global,
                0,
                &max_block,
            ),
        )?;
        let inputs = self.bus_channels(true);
        let outputs = self.bus_channels(false);
        for (scope, buses) in [
            (kAudioUnitScope_Input, &inputs),
            (kAudioUnitScope_Output, &outputs),
        ] {
            for (bus, &channels) in buses.iter().enumerate() {
                let format = sample_format(sample_rate, channels, self.precision);
                status(
                    "kAudioUnitProperty_StreamFormat",
                    set(
                        unit,
                        kAudioUnitProperty_StreamFormat,
                        scope,
                        bus as u32,
                        &format,
                    ),
                )?;
            }
        }
        let mut processor = AuProcessor::new(
            self.unit.clone(),
            &self.info,
            &inputs,
            &outputs,
            sample_rate,
            max_block as usize,
            self.precision,
        );
        // From here on the unit holds pointers into the processor's state. Dropping the
        // processor, as each early return below does, takes them out again.
        let state = &mut **processor.state as *mut RenderState as *mut c_void;
        for bus in 0..inputs.len() {
            let callback = AURenderCallbackStruct {
                inputProc: Some(render_input),
                inputProcRefCon: state,
            };
            status(
                "kAudioUnitProperty_SetRenderCallback",
                set(
                    unit,
                    kAudioUnitProperty_SetRenderCallback,
                    kAudioUnitScope_Input,
                    bus as u32,
                    &callback,
                ),
            )?;
        }
        let callbacks = HostCallbackInfo {
            hostUserData: Arc::as_ptr(&processor.time) as *mut c_void,
            beatAndTempoProc: Some(beat_and_tempo),
            musicalTimeLocationProc: Some(musical_time),
            transportStateProc: Some(transport_state),
            transportStateProc2: Some(transport_state2),
        };
        if self.info.description.takes_midi() {
            let midi = AUMIDIOutputCallbackStruct {
                midiOutputCallback: Some(midi_output),
                userData: state,
            };
            // Optional: units without MIDI output refuse it.
            processor.midi_callback = set(
                unit,
                kAudioUnitProperty_MIDIOutputCallback,
                kAudioUnitScope_Global,
                0,
                &midi,
            ) == 0;
            // The UMP path (macOS 12+), which units use instead when a host offers it and
            // names the protocol it reads.
            if self.host_midi_protocol.is_none() {
                set(
                    unit,
                    kAudioUnitProperty_HostMIDIProtocol,
                    kAudioUnitScope_Global,
                    0,
                    &quirks::PROTOCOL_NAMED_BY_DEFAULT.raw(),
                );
            }
            let address = state as usize;
            let block: processor::MidiBlock =
                block2::RcBlock::new(move |_time: i64, cable: u8, list: *const c_void| {
                    // SAFETY: the processor's RenderState, at a fixed address while the
                    // unit holds this block (taken back before the processor goes); the
                    // unit calls it during render, on the render thread, with an event
                    // list valid for the call.
                    unsafe {
                        match (address as *mut RenderState).as_mut() {
                            Some(state) => midi_event_list(state, cable, list),
                            None => -50,
                        }
                    }
                });
            let pointer: *const block2::Block<dyn Fn(i64, u8, *const c_void) -> OSStatus> = &*block;
            if set(
                unit,
                kAudioUnitProperty_MIDIOutputEventListCallback,
                kAudioUnitScope_Global,
                0,
                &pointer,
            ) == 0
            {
                processor.midi_block = Some(block);
            }
        }
        // Optional: a unit without host callbacks sees no transport.
        set(
            unit,
            kAudioUnitProperty_HostCallbacks,
            kAudioUnitScope_Global,
            0,
            &callbacks,
        );
        // SAFETY: configured above.
        status("AudioUnitInitialize", unsafe { AudioUnitInitialize(unit) })?;
        self.unit.initialized.store(true, Ordering::Release);
        // Our own format changes aren't news for the host.
        self.unit
            .changes
            .fetch_and(!changed::FORMAT, Ordering::AcqRel);
        self.unit.faults.reset_overrun();
        // On refusal, dropping the processor uninitialises the unit.
        processor.latency = limits::check_latency(self.latency_samples(sample_rate), sample_rate)?;
        Ok(processor)
    }

    /// Uninitialises the unit, taking back its processor (dropping it does the same).
    ///
    /// # Errors
    ///
    /// [`HostError::ForeignProcessor`] if the processor belongs to another instance (it
    /// is dropped all the same, uninitialising that one).
    pub fn deactivate(&mut self, processor: AuProcessor) -> Result<(), HostError> {
        if !Arc::ptr_eq(&processor.unit, &self.unit) {
            return Err(HostError::ForeignProcessor);
        }
        drop(processor);
        Ok(())
    }
}

impl std::fmt::Debug for AuInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuInstance")
            .field("id", &self.info.description.id())
            .field("name", &self.info.vendor_and_name().1)
            .field("active", &self.unit.initialized.load(Ordering::Acquire))
            .field("precision", &self.precision)
            .field("host_midi_protocol", &self.host_midi_protocol)
            .field("av_audio_unit", &self.au_audio_unit.is_some())
            .finish_non_exhaustive()
    }
}

fn sample_format(
    sample_rate: f64,
    channels: u32,
    precision: Precision,
) -> AudioStreamBasicDescription {
    let bytes = match precision {
        Precision::F32 => 4,
        Precision::F64 => 8,
    };
    AudioStreamBasicDescription {
        mSampleRate: sample_rate,
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsFloat
            | kAudioFormatFlagIsPacked
            | kAudioFormatFlagIsNonInterleaved,
        mBytesPerPacket: bytes,
        mFramesPerPacket: 1,
        mBytesPerFrame: bytes,
        mChannelsPerFrame: channels,
        mBitsPerChannel: bytes * 8,
        mReserved: 0,
    }
}

#[cfg(test)]
mod tests;
