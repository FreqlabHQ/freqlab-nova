//! `IMidiMapping` and `IMidiLearn`: MIDI controllers as parameters.

use vst3::Steinberg::Vst::{CtrlNumber, IMidiLearnTrait, IMidiMappingTrait, ParamID};
use vst3::Steinberg::{int16, int32, kResultFalse, kResultTrue, tresult};

use nova_plugin_api::MidiController;

use super::ControllerObject;
use crate::guard;
use crate::params::CONTROLLERS;

/// VST3's controller number as the core's.
fn controller_of(number: CtrlNumber) -> Option<MidiController> {
    use vst3::Steinberg::Vst::ControllerNumbers_::*;
    Some(match number {
        n if (0..128).contains(&n) => MidiController::Cc(n as u8),
        n if n == kAfterTouch as CtrlNumber => MidiController::ChannelPressure,
        n if n == kPitchBend as CtrlNumber => MidiController::PitchBend,
        n if n == kCtrlProgramChange as CtrlNumber => MidiController::ProgramChange,
        n if n == kCtrlPolyPressure as CtrlNumber => MidiController::PolyPressure,
        _ => return None,
    })
}

impl<S> IMidiMappingTrait for ControllerObject<S> {
    unsafe fn getMidiControllerAssignment(
        &self,
        bus: int32,
        channel: int16,
        number: CtrlNumber,
        id: *mut ParamID,
    ) -> tresult {
        guard(
            "vst3 IMidiMapping::getMidiControllerAssignment",
            kResultFalse,
            || {
                let Some(instance) = self.instance() else {
                    return kResultFalse;
                };
                if id.is_null() || !(0..16).contains(&channel) {
                    return kResultFalse;
                }
                // A plugin that maps controllers itself answers for any of its note inputs.
                let port = usize::try_from(bus)
                    .ok()
                    .and_then(|bus| instance.buses.lock().input_port_by_bus.get(bus).copied());
                if let (Some(mapping), Some(controller), Some(port)) = (
                    instance.caps.midi_mapping.as_ref(),
                    controller_of(number),
                    port,
                ) && let Some(param) = mapping.controller_param(port, channel as u8, controller)
                {
                    // SAFETY: the host's out-parameter.
                    unsafe { *id = param & nova_plugin_api::PARAM_ID_MASK };
                    return kResultTrue;
                }
                // The proxies belong to the first event bus, as in the wrapper builds.
                if bus != 0 {
                    return kResultFalse;
                }
                let table = instance.table();
                let Some(proxy) = usize::try_from(number)
                    .ok()
                    .filter(|&number| number < CONTROLLERS)
                    .and_then(|number| table.midi_proxy(channel as usize, number))
                else {
                    return kResultFalse;
                };
                // SAFETY: the host's out-parameter.
                unsafe { *id = proxy };
                kResultTrue
            },
        )
    }
}

impl<S> IMidiLearnTrait for ControllerObject<S> {
    unsafe fn onLiveMIDIControllerInput(
        &self,
        bus: int32,
        channel: int16,
        number: CtrlNumber,
    ) -> tresult {
        guard(
            "vst3 IMidiLearn::onLiveMIDIControllerInput",
            kResultFalse,
            || {
                let Some(instance) = self.instance() else {
                    return kResultFalse;
                };
                let (Some(learn), Some(controller)) =
                    (instance.caps.midi_learn.as_ref(), controller_of(number))
                else {
                    return kResultFalse;
                };
                let port = usize::try_from(bus)
                    .ok()
                    .and_then(|bus| instance.buses.lock().input_port_by_bus.get(bus).copied());
                let Some(port) = port.filter(|_| (0..16).contains(&channel)) else {
                    return kResultFalse;
                };
                if learn.on_live_controller(port, channel as u8, controller) {
                    // The host re-reads the mapping after the next idle tick's restart.
                    instance
                        .requests
                        .midi_mapping_changed
                        .store(true, std::sync::atomic::Ordering::Release);
                    kResultTrue
                } else {
                    kResultFalse
                }
            },
        )
    }
}
