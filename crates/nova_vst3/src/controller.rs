//! The controller class: IEditController and the interfaces around it.
//!
//! It shares its processor's instance once the host connects the two; until then (or with a
//! host that never connects them) it creates one of its own on first use. Three of its
//! interfaces exist only for plugins they answer for, because hosts treat their presence as
//! a promise: `IMidiMapping` (a note input that takes MIDI), `IParameterFunctionName` (a
//! parameter with a role) and `IRemapParamID` (old VST3 IDs). COM interface lists are
//! static here, so each combination is its own class over one implementation.

use std::marker::PhantomData;
use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use nova_plugin_api::{HostAutomationState, PARAM_ID_MASK, ParamRole, TrackInfo, TrackLocation};
use parking_lot::{Mutex, RwLock};
use vst3::Steinberg::Vst::ChannelContext::{
    IInfoListener, IInfoListenerTrait, kChannelColorKey, kChannelIndexKey, kChannelNameKey,
    kChannelPluginLocationKey, kChannelUIDKey,
};
use vst3::Steinberg::Vst::FunctionNameType::{
    kCompGainReduction, kDryWetMix, kLowLatencyMode, kRandomize,
};
use vst3::Steinberg::Vst::IAutomationState_::AutomationStates_::kReadWriteState;
use vst3::Steinberg::Vst::{
    IAttributeList, IAttributeListTrait, IAutomationState, IAutomationStateTrait,
    IComponentHandler, IConnectionPoint, IConnectionPointTrait, IEditController, IEditController2,
    IEditController2Trait, IEditControllerTrait, IHostApplication, IKeyswitchController, IMessage,
    IMidiLearn, IMidiMapping, INoteExpressionController, INoteExpressionPhysicalUIMapping,
    IParameterFunctionName, IParameterFunctionNameTrait, IRemapParamID, IRemapParamIDTrait,
    IUnitInfo, KnobMode, ParamID, ParamValue, ParameterInfo, String128, TChar, UnitID,
};
use vst3::Steinberg::{
    FIDString, FUnknown, IBStream, IPlugView, IPluginBaseTrait, TBool, TUID, int32, int64,
    kInvalidArgument, kResultFalse, kResultOk, kResultTrue, tresult,
};
use vst3::{Class, ComPtr, ComRef};

use crate::entry::Vst3Entry;
use crate::guard;
use crate::instance::{ControllerShape, Instance};
use crate::message::{self, Message};
use crate::text::{copy_utf16, read_c, read_utf16};

mod midi;
mod notes;
mod units;

pub(crate) struct Controller {
    entry: &'static Vst3Entry,
    plugin_index: usize,
    instance: RwLock<Option<Arc<Instance>>>,
    /// The instance is the processor's.
    adopted: AtomicBool,
    initialized: AtomicBool,
    host_application: Mutex<Option<ComPtr<IHostApplication>>>,
    handler: Mutex<Option<ComPtr<IComponentHandler>>>,
    peer: Mutex<Option<ComPtr<IConnectionPoint>>>,
    selected_unit: AtomicI32,
}

/// One class per [`ControllerShape`]: the markers say which optional interfaces it has.
pub(crate) struct ControllerObject<S>(Controller, PhantomData<S>);

impl<S> Deref for ControllerObject<S> {
    type Target = Controller;

    fn deref(&self) -> &Controller {
        &self.0
    }
}

macro_rules! shapes {
    ($($shape:ident: ($($optional:ident),*);)*) => {
        $(
            pub(crate) struct $shape;

            impl Class for ControllerObject<$shape> {
                type Interfaces = (
                    IEditController,
                    IEditController2,
                    IMidiLearn,
                    INoteExpressionController,
                    INoteExpressionPhysicalUIMapping,
                    IKeyswitchController,
                    IUnitInfo,
                    IInfoListener,
                    IAutomationState,
                    IConnectionPoint,
                    $($optional,)*
                );
            }
        )*

        /// A new controller object of the class for `shape`, as `FUnknown`.
        pub(crate) fn create(
            entry: &'static Vst3Entry,
            plugin_index: usize,
            shape: ControllerShape,
            instance: Option<Arc<Instance>>,
        ) -> Option<ComPtr<FUnknown>> {
            let controller = Controller::new(entry, plugin_index, instance);
            $(
                if shape == shapes!(@shape $($optional),*) {
                    return vst3::ComWrapper::new(ControllerObject::<$shape>(controller, PhantomData))
                        .to_com_ptr::<FUnknown>();
                }
            )*
            None
        }
    };
    (@shape $($optional:ident),*) => {
        ControllerShape {
            midi_mapping: false $(|| <$optional as OptionalInterface>::SHAPE.midi_mapping)*,
            function_names: false $(|| <$optional as OptionalInterface>::SHAPE.function_names)*,
            remap: false $(|| <$optional as OptionalInterface>::SHAPE.remap)*,
        }
    };
}

/// The [`ControllerShape`] flag an optional interface stands for.
trait OptionalInterface {
    const SHAPE: ControllerShape;
}

const NO_OPTIONAL_INTERFACE: ControllerShape = ControllerShape {
    midi_mapping: false,
    function_names: false,
    remap: false,
};

impl OptionalInterface for IMidiMapping {
    const SHAPE: ControllerShape = ControllerShape {
        midi_mapping: true,
        ..NO_OPTIONAL_INTERFACE
    };
}

impl OptionalInterface for IParameterFunctionName {
    const SHAPE: ControllerShape = ControllerShape {
        function_names: true,
        ..NO_OPTIONAL_INTERFACE
    };
}

impl OptionalInterface for IRemapParamID {
    const SHAPE: ControllerShape = ControllerShape {
        remap: true,
        ..NO_OPTIONAL_INTERFACE
    };
}

shapes! {
    Plain: ();
    Mapping: (IMidiMapping);
    Names: (IParameterFunctionName);
    Remap: (IRemapParamID);
    MappingNames: (IMidiMapping, IParameterFunctionName);
    MappingRemap: (IMidiMapping, IRemapParamID);
    NamesRemap: (IParameterFunctionName, IRemapParamID);
    All: (IMidiMapping, IParameterFunctionName, IRemapParamID);
}

#[cfg(test)]
impl ControllerObject<Plain> {
    /// A controller with no optional interfaces, as a test drives it.
    pub(crate) fn for_test(entry: &'static Vst3Entry, plugin_index: usize) -> Self {
        Self(Controller::new(entry, plugin_index, None), PhantomData)
    }
}

impl Controller {
    fn new(
        entry: &'static Vst3Entry,
        plugin_index: usize,
        instance: Option<Arc<Instance>>,
    ) -> Self {
        Self {
            entry,
            plugin_index,
            instance: RwLock::new(instance),
            adopted: AtomicBool::new(false),
            initialized: AtomicBool::new(false),
            host_application: Mutex::new(None),
            handler: Mutex::new(None),
            peer: Mutex::new(None),
            selected_unit: AtomicI32::new(0),
        }
    }

    /// The shared instance, or one of our own until the processor's arrives.
    fn instance(&self) -> Option<Arc<Instance>> {
        if let Some(instance) = self.instance.read().clone() {
            return Some(instance);
        }
        if !self.initialized.load(Ordering::Acquire) {
            return None;
        }
        let host = self.host_application.lock().clone();
        let instance = Instance::create(self.entry, self.plugin_index, host)?;
        let mut slot = self.instance.write();
        if let Some(existing) = slot.clone() {
            return Some(existing);
        }
        instance.ui.lock().handler = self.handler.lock().clone();
        *slot = Some(instance.clone());
        Some(instance)
    }

    fn adopt(&self, token: u64) {
        let Some(instance) = crate::idle::lookup(token) else {
            return;
        };
        // A host that connects a controller to another class's processor would pair this
        // class's parameter list with that plugin.
        if !std::ptr::eq(instance.entry, self.entry) || instance.plugin_index != self.plugin_index {
            log::warn!(
                "vst3: a controller of plugin {} was connected to a processor of plugin {}; \
                 it keeps its own instance",
                self.plugin_index,
                instance.plugin_index
            );
            return;
        }
        let previous = {
            let mut slot = self.instance.write();
            if slot
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &instance))
            {
                return;
            }
            slot.replace(instance.clone())
        };
        self.adopted.store(true, Ordering::Release);
        instance.ui.lock().handler = self.handler.lock().clone();
        instance.table().sync_values(instance.caps.params.as_ref());
        drop(previous);
    }

    fn table(&self) -> Option<Arc<crate::params::ParamTable>> {
        self.instance().map(|instance| instance.table())
    }

    /// Runs the idle tick from a host call, where nothing else does
    /// (`quirks::idle_rides_host_calls`).
    fn tick(&self) {
        if let Some(instance) = self.instance.read().clone()
            && crate::quirks::idle_rides_host_calls(instance.view().is_some())
            && instance.is_main_thread()
        {
            instance.idle();
        }
    }
}

impl<S> IPluginBaseTrait for ControllerObject<S> {
    unsafe fn initialize(&self, context: *mut FUnknown) -> tresult {
        guard("vst3 IPluginBase::initialize", kResultFalse, || {
            // SAFETY: the host's context for the call, or null.
            let host = unsafe { crate::quirks::host_application(context) };
            *self.host_application.lock() = host.clone();
            self.initialized.store(true, Ordering::Release);
            // Initialised again on a connection that outlived a terminate: ask for the
            // processor's (new) instance. The peer is copied out first: the message can come
            // straight back into this object.
            let peer = self.peer.lock().clone();
            if let Some(peer) = peer {
                message::send(&peer, host.as_ref(), Message::WhichInstance);
            }
            kResultOk
        })
    }

    unsafe fn terminate(&self) -> tresult {
        guard("vst3 IPluginBase::terminate", kResultFalse, || {
            let instance = self.instance.write().take();
            // The host's handler goes with the controller, instance or none.
            let ours = self.handler.lock().take();
            if let Some(instance) = &instance {
                let mut ui = instance.ui.lock();
                if ui
                    .handler
                    .as_ref()
                    .zip(ours.as_ref())
                    .is_some_and(|(theirs, ours)| theirs.as_ptr() == ours.as_ptr())
                {
                    ui.handler = None;
                }
            }
            *self.host_application.lock() = None;
            self.adopted.store(false, Ordering::Release);
            self.initialized.store(false, Ordering::Release);
            drop(instance);
            kResultOk
        })
    }
}

impl<S> IEditControllerTrait for ControllerObject<S> {
    unsafe fn setComponentState(&self, state: *mut IBStream) -> tresult {
        guard(
            "vst3 IEditController::setComponentState",
            kResultFalse,
            || {
                let Some(instance) = self.instance() else {
                    return kResultFalse;
                };
                instance
                    .component_state_arrived
                    .store(true, Ordering::Release);
                if self.adopted.load(Ordering::Acquire) {
                    // The processor restored it into the instance both share: the stream has
                    // nothing more to say.
                    instance.table().sync_values(instance.caps.params.as_ref());
                    return kResultOk;
                }
                // SAFETY: the host's stream for the call.
                let Some(bytes) = (unsafe { crate::quirks::read_state_stream(state) }) else {
                    return kResultFalse;
                };
                // SAFETY: as above.
                let context = unsafe { crate::stream::stream_context(state) };
                if instance.restore_state(bytes, &context) {
                    kResultOk
                } else {
                    kResultFalse
                }
            },
        )
    }

    unsafe fn setState(&self, state: *mut IBStream) -> tresult {
        guard("vst3 IEditController::setState", kResultFalse, || {
            let Some(instance) = self.instance() else {
                return kResultFalse;
            };
            // SAFETY: the host's stream for the call.
            let Some(bytes) = (unsafe { crate::quirks::read_state_stream(state) }) else {
                return kResultOk;
            };
            // The controller's stream carries the same state as the component's. It is
            // restored only when the component's did not arrive first, so a session isn't
            // loaded twice; taking the flag down lets the next load decide afresh.
            let component_restored = instance
                .component_state_arrived
                .swap(false, Ordering::AcqRel);
            if bytes.is_empty() || component_restored {
                return kResultOk;
            }
            // SAFETY: the host's stream for the call.
            let context = unsafe { crate::stream::stream_context(state) };
            if instance.restore_state(bytes, &context) {
                kResultOk
            } else {
                kResultFalse
            }
        })
    }

    unsafe fn getState(&self, state: *mut IBStream) -> tresult {
        guard("vst3 IEditController::getState", kResultFalse, || {
            let Some(instance) = self.instance() else {
                return kResultFalse;
            };
            // SAFETY: the host's stream for the call.
            if unsafe { instance.write_state(state) } {
                kResultOk
            } else {
                kResultFalse
            }
        })
    }

    unsafe fn getParameterCount(&self) -> int32 {
        guard("vst3 IEditController::getParameterCount", 0, || {
            self.tick();
            self.table().map_or(0, |table| table.len() as int32)
        })
    }

    unsafe fn getParameterInfo(&self, index: int32, info: *mut ParameterInfo) -> tresult {
        guard(
            "vst3 IEditController::getParameterInfo",
            kResultFalse,
            || {
                let Some(table) = self.table() else {
                    return kResultFalse;
                };
                let Some(param) = usize::try_from(index)
                    .ok()
                    .and_then(|index| table.at(index))
                else {
                    return kInvalidArgument;
                };
                // SAFETY: the host's out-parameter.
                let Some(info) = (unsafe { info.as_mut() }) else {
                    return kInvalidArgument;
                };
                info.id = param.id;
                copy_utf16(&param.title, &mut info.title);
                copy_utf16(&param.short_title, &mut info.shortTitle);
                copy_utf16(&param.units, &mut info.units);
                info.stepCount = param.step_count;
                info.defaultNormalizedValue = param.default_normalized;
                info.unitId = param.unit_id;
                info.flags = param.flags;
                kResultOk
            },
        )
    }

    unsafe fn getParamStringByValue(
        &self,
        id: ParamID,
        normalized: ParamValue,
        string: *mut String128,
    ) -> tresult {
        guard(
            "vst3 IEditController::getParamStringByValue",
            kResultFalse,
            || {
                // SAFETY: the host's out-parameter for the call, or null.
                let (Some(instance), Some(string)) = (self.instance(), unsafe { string.as_mut() })
                else {
                    return kInvalidArgument;
                };
                let table = instance.table();
                let Some(param) = table.get(id) else {
                    return kResultFalse;
                };
                let plain = param.plain(normalized);
                use vst3::Steinberg::Vst::ParameterInfo_::ParameterFlags_::kIsProgramChange;
                let text = if param.flags & kIsProgramChange as i32 != 0 {
                    format!("Program {}", plain as i32)
                } else if !param.is_plugin_owned() {
                    (plain as i32).to_string()
                } else {
                    match instance.caps.params.value_to_text(param.plugin_id, plain) {
                        Ok(text) => text,
                        Err(_) => format!("{normalized:.4}"),
                    }
                };
                copy_utf16(&text, string);
                kResultOk
            },
        )
    }

    unsafe fn getParamValueByString(
        &self,
        id: ParamID,
        string: *mut TChar,
        normalized: *mut ParamValue,
    ) -> tresult {
        guard(
            "vst3 IEditController::getParamValueByString",
            kResultFalse,
            || {
                let Some(instance) = self.instance() else {
                    return kResultFalse;
                };
                let table = instance.table();
                let Some(param) = table.get(id).filter(|param| param.is_plugin_owned()) else {
                    return kResultFalse;
                };
                // SAFETY: the host's NUL-terminated string.
                let Some(text) = (unsafe { read_utf16(string, 128) }) else {
                    return kInvalidArgument;
                };
                match instance.caps.params.text_to_value(param.plugin_id, &text) {
                    Ok(value) if !normalized.is_null() => {
                        // SAFETY: the host's out-parameter.
                        unsafe { *normalized = param.normalize(value) };
                        kResultOk
                    }
                    _ => kResultFalse,
                }
            },
        )
    }

    unsafe fn normalizedParamToPlain(&self, id: ParamID, normalized: ParamValue) -> ParamValue {
        guard(
            "vst3 IEditController::normalizedParamToPlain",
            normalized,
            || {
                self.table()
                    .and_then(|table| table.get(id).map(|param| param.plain(normalized)))
                    .unwrap_or(normalized)
            },
        )
    }

    unsafe fn plainParamToNormalized(&self, id: ParamID, plain: ParamValue) -> ParamValue {
        guard(
            "vst3 IEditController::plainParamToNormalized",
            plain,
            || {
                self.table()
                    .and_then(|table| table.get(id).map(|param| param.normalize(plain)))
                    .unwrap_or(plain)
            },
        )
    }

    unsafe fn getParamNormalized(&self, id: ParamID) -> ParamValue {
        guard("vst3 IEditController::getParamNormalized", 0.0, || {
            self.table()
                .and_then(|table| table.get(id).map(|param| param.normalized()))
                .unwrap_or(0.0)
        })
    }

    unsafe fn setParamNormalized(&self, id: ParamID, value: ParamValue) -> tresult {
        guard(
            "vst3 IEditController::setParamNormalized",
            kResultFalse,
            || match self.table().as_deref().and_then(|table| table.get(id)) {
                Some(param) => {
                    param.set_normalized(value);
                    kResultTrue
                }
                None => kResultFalse,
            },
        )
    }

    unsafe fn setComponentHandler(&self, handler: *mut IComponentHandler) -> tresult {
        guard(
            "vst3 IEditController::setComponentHandler",
            kResultFalse,
            || {
                // SAFETY: the host's handler, or null to clear it.
                let handler =
                    unsafe { ComRef::from_raw(handler) }.map(|handler| handler.to_com_ptr());
                *self.handler.lock() = handler.clone();
                if let Some(instance) = self.instance.read().clone() {
                    instance.ui.lock().handler = handler;
                }
                kResultOk
            },
        )
    }

    unsafe fn createView(&self, name: FIDString) -> *mut IPlugView {
        guard(
            "vst3 IEditController::createView",
            std::ptr::null_mut(),
            || {
                // SAFETY: the host's NUL-terminated name.
                if unsafe { read_c(name) } != Some("editor") {
                    return std::ptr::null_mut();
                }
                self.instance()
                    .and_then(|instance| crate::view::create(&instance))
                    .unwrap_or(std::ptr::null_mut())
            },
        )
    }
}

impl<S> IEditController2Trait for ControllerObject<S> {
    unsafe fn setKnobMode(&self, _mode: KnobMode) -> tresult {
        guard("vst3 IEditController2::setKnobMode", kResultFalse, || {
            kResultFalse
        })
    }

    unsafe fn openHelp(&self, _only_check: TBool) -> tresult {
        guard("vst3 IEditController2::openHelp", kResultFalse, || {
            kResultFalse
        })
    }

    unsafe fn openAboutBox(&self, _only_check: TBool) -> tresult {
        guard("vst3 IEditController2::openAboutBox", kResultFalse, || {
            kResultFalse
        })
    }
}

impl<S> IInfoListenerTrait for ControllerObject<S> {
    unsafe fn setChannelContextInfos(&self, list: *mut IAttributeList) -> tresult {
        guard(
            "vst3 IInfoListener::setChannelContextInfos",
            kResultFalse,
            || {
                let Some(instance) = self.instance() else {
                    return kResultFalse;
                };
                // SAFETY: the host's list for the call.
                let Some(list) = (unsafe { ComRef::from_raw(list) }) else {
                    return kInvalidArgument;
                };
                let mut info = TrackInfo::default();
                let mut color: int64 = 0;
                // SAFETY: the host's list; the keys are static strings.
                if unsafe { list.getInt(kChannelColorKey, &mut color) } == kResultOk {
                    let argb = color as u32;
                    info.color = Some([
                        (argb >> 16) as u8,
                        (argb >> 8) as u8,
                        argb as u8,
                        (argb >> 24) as u8,
                    ]);
                }
                // SAFETY: as above.
                let text = |key| unsafe { crate::stream::attribute_text::<128>(&list, key) };
                let number = |key| {
                    let mut value: int64 = 0;
                    // SAFETY: as above.
                    (unsafe { list.getInt(key, &mut value) } == kResultOk).then_some(value)
                };
                info.name = text(kChannelNameKey);
                info.uid = text(kChannelUIDKey).filter(|uid| !uid.is_empty());
                info.index = number(kChannelIndexKey).and_then(|index| u32::try_from(index).ok());
                info.location = number(kChannelPluginLocationKey).and_then(|location| {
                    use vst3::Steinberg::Vst::ChannelContext::ChannelPluginLocation_::*;
                    // The enum's type differs between platforms' bindings.
                    match location {
                        l if l == kPreVolumeFader as int64 => Some(TrackLocation::PreFader),
                        l if l == kPostVolumeFader as int64 => Some(TrackLocation::PostFader),
                        l if l == kUsedAsPanner as int64 => Some(TrackLocation::Panner),
                        _ => None,
                    }
                });
                instance.ui.lock().track_info = Some(info);
                if let Some(track_info) = instance.caps.track_info.as_ref() {
                    track_info.changed();
                }
                kResultOk
            },
        )
    }
}

impl<S> IAutomationStateTrait for ControllerObject<S> {
    unsafe fn setAutomationState(&self, state: int32) -> tresult {
        guard(
            "vst3 IAutomationState::setAutomationState",
            kResultFalse,
            || {
                if !(0..=kReadWriteState as int32).contains(&state) {
                    return kInvalidArgument;
                }
                let Some(instance) = self.instance() else {
                    return kResultFalse;
                };
                let previous = std::mem::replace(&mut instance.ui.lock().automation_state, state);
                if previous != state
                    && let Some(automation) = instance.caps.automation_state.as_ref()
                {
                    automation.set_automation_state(HostAutomationState {
                        read: state & 1 != 0,
                        write: state & 2 != 0,
                    });
                }
                kResultOk
            },
        )
    }
}

impl<S> IConnectionPointTrait for ControllerObject<S> {
    unsafe fn connect(&self, other: *mut IConnectionPoint) -> tresult {
        guard("vst3 IConnectionPoint::connect", kResultFalse, || {
            // SAFETY: the host's connection point.
            let Some(other) = (unsafe { ComRef::from_raw(other) }) else {
                return kInvalidArgument;
            };
            let peer = other.to_com_ptr();
            *self.peer.lock() = Some(peer.clone());
            let host = self.host_application.lock().clone();
            message::send(&peer, host.as_ref(), Message::WhichInstance);
            kResultOk
        })
    }

    unsafe fn disconnect(&self, _other: *mut IConnectionPoint) -> tresult {
        guard("vst3 IConnectionPoint::disconnect", kResultFalse, || {
            *self.peer.lock() = None;
            kResultOk
        })
    }

    unsafe fn notify(&self, message: *mut IMessage) -> tresult {
        guard("vst3 IConnectionPoint::notify", kResultFalse, || {
            // SAFETY: the host's message for the call.
            match unsafe { message::read(message) } {
                Some(Message::Instance(token)) => {
                    self.adopt(token);
                    kResultOk
                }
                _ => kResultFalse,
            }
        })
    }
}

impl<S> IParameterFunctionNameTrait for ControllerObject<S> {
    unsafe fn getParameterIDFromFunctionName(
        &self,
        unit: UnitID,
        function: FIDString,
        id: *mut ParamID,
    ) -> tresult {
        guard(
            "vst3 IParameterFunctionName::getParameterIDFromFunctionName",
            kResultFalse,
            || {
                if id.is_null() {
                    return kInvalidArgument;
                }
                // SAFETY: the host's out-parameter.
                unsafe { *id = vst3::Steinberg::Vst::kNoParamId };
                let Some(instance) = self.instance() else {
                    return kResultFalse;
                };
                // SAFETY: the host's NUL-terminated name.
                let Some(function) = (unsafe { read_c(function) }) else {
                    return kResultFalse;
                };
                let roles = [
                    (kDryWetMix, ParamRole::DryWet),
                    (kCompGainReduction, ParamRole::GainReduction),
                    (kLowLatencyMode, ParamRole::LowLatency),
                    (kRandomize, ParamRole::Randomize),
                ];
                let Some(role) = roles.iter().find_map(|&(name, role)| {
                    // SAFETY: the SDK's static names.
                    (unsafe { read_c(name) } == Some(function)).then_some(role)
                }) else {
                    return kResultFalse;
                };
                let Some(found) = instance.caps.params.param_for_role(role) else {
                    return kResultFalse;
                };
                let table = instance.table();
                let Some(param) = table.get(found & PARAM_ID_MASK) else {
                    return kResultFalse;
                };
                if unit != 0 && param.unit_id != unit {
                    return kResultFalse;
                }
                // SAFETY: as above.
                unsafe { *id = param.id };
                kResultTrue
            },
        )
    }
}

impl<S> IRemapParamIDTrait for ControllerObject<S> {
    unsafe fn getCompatibleParamID(
        &self,
        plugin_to_replace: *const TUID,
        old_id: ParamID,
        new_id: *mut ParamID,
    ) -> tresult {
        guard(
            "vst3 IRemapParamID::getCompatibleParamID",
            kResultFalse,
            || {
                if plugin_to_replace.is_null() || new_id.is_null() {
                    return kResultFalse;
                }
                let Some(instance) = self.instance() else {
                    return kResultFalse;
                };
                // One map serves every class the plugin replaces (plugin.toml `vst3_old_ids`).
                let Some(found) = instance.caps.params.param_for_vst3_old_id(old_id) else {
                    return kResultFalse;
                };
                if instance.table().get(found & PARAM_ID_MASK).is_none() {
                    return kResultFalse;
                }
                // SAFETY: the host's out-parameter.
                unsafe { *new_id = found & PARAM_ID_MASK };
                kResultTrue
            },
        )
    }
}
