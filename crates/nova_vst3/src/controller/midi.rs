//! `IMidiMapping`, `IMidiMapping2`, `IMidiLearn` and `IMidiLearn2`: MIDI controllers as
//! parameters. A MIDI 2.0 host reads every assignment at once through `IMidiMapping2`;
//! others ask controller by controller. Both answer from [`Assignments`].

use vst3::Steinberg::Vst::BusDirections_::kInput;
use vst3::Steinberg::Vst::{
    BusDirections, CtrlNumber, IMidiLearnTrait, IMidiMappingTrait, ParamID,
};
use vst3::Steinberg::{int16, int32, kInvalidArgument, kResultFalse, kResultTrue, tresult, uint32};

use nova_plugin_api::MidiController;

use super::ControllerObject;
use crate::guard;
use crate::instance::Instance;
use crate::params::{CONTROLLERS, ParamTable};
use crate::sdk::{
    IMidiLearn2Trait, IMidiMapping2Trait, Midi1ControllerParamIDAssignment,
    Midi1ControllerParamIDAssignmentList, Midi2Controller, Midi2ControllerParamIDAssignmentList,
};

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

/// The controller numbers an assignment can have: CCs, pressure and pitch bend, program
/// change and poly pressure.
fn controller_numbers() -> impl Iterator<Item = CtrlNumber> {
    use vst3::Steinberg::Vst::ControllerNumbers_::kCtrlPolyPressure;
    0..=kCtrlPolyPressure as CtrlNumber
}

/// The controller-to-parameter assignments as they stand.
struct Assignments<'a> {
    instance: &'a Instance,
    table: std::sync::Arc<ParamTable>,
    /// The note port of each event input bus.
    ports: Vec<u16>,
}

impl<'a> Assignments<'a> {
    fn of(instance: &'a Instance) -> Self {
        Self {
            instance,
            table: instance.table(),
            ports: instance.buses.lock().input_port_by_bus.clone(),
        }
    }

    /// The parameter `number` on `channel` of event bus `bus` moves.
    fn param(&self, bus: int32, channel: int16, number: CtrlNumber) -> Option<ParamID> {
        if !(0..16).contains(&channel) {
            return None;
        }
        let port = usize::try_from(bus)
            .ok()
            .and_then(|bus| self.ports.get(bus))
            .copied();
        // A plugin that maps controllers itself answers for any of its note inputs.
        if let (Some(mapping), Some(controller), Some(port)) = (
            self.instance.caps.midi_mapping.as_ref(),
            controller_of(number),
            port,
        ) && let Some(param) = mapping.controller_param(port, channel as u8, controller)
        {
            return Some(param & nova_plugin_api::PARAM_ID_MASK);
        }
        // The proxies belong to the first event bus, as in the wrapper builds.
        if bus != 0 {
            return None;
        }
        usize::try_from(number)
            .ok()
            .filter(|&number| number < CONTROLLERS)
            .and_then(|number| self.table.midi_proxy(channel as usize, number))
    }

    /// Every assignment, bus by bus, channel by channel: what [`param`](Self::param)
    /// answers for each.
    fn all(&self) -> impl Iterator<Item = Midi1ControllerParamIDAssignment> + '_ {
        (0..self.ports.len()).flat_map(move |bus| {
            (0..16).flat_map(move |channel| {
                controller_numbers().filter_map(move |number| {
                    self.param(bus as int32, channel, number).map(|id| {
                        Midi1ControllerParamIDAssignment {
                            pId: id,
                            busIndex: bus as int32,
                            channel: channel as u8,
                            controller: number,
                        }
                    })
                })
            })
        })
    }
}

impl<const O: u8> IMidiMappingTrait for ControllerObject<O> {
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
                if id.is_null() {
                    return kResultFalse;
                }
                match Assignments::of(&instance).param(bus, channel, number) {
                    Some(param) => {
                        // SAFETY: the host's out-parameter.
                        unsafe { *id = param };
                        kResultTrue
                    }
                    None => kResultFalse,
                }
            },
        )
    }
}

/// The core maps MIDI 1.0 controllers only: no MIDI 2.0 assignments.
impl<const O: u8> IMidiMapping2Trait for ControllerObject<O> {
    unsafe fn getNumMidi2ControllerAssignments(&self, _direction: BusDirections) -> uint32 {
        guard(
            "vst3 IMidiMapping2::getNumMidi2ControllerAssignments",
            0,
            || 0,
        )
    }

    unsafe fn getMidi2ControllerAssignments(
        &self,
        _direction: BusDirections,
        _list: *const Midi2ControllerParamIDAssignmentList,
    ) -> tresult {
        guard(
            "vst3 IMidiMapping2::getMidi2ControllerAssignments",
            kResultFalse,
            || kResultFalse,
        )
    }

    unsafe fn getNumMidi1ControllerAssignments(&self, direction: BusDirections) -> uint32 {
        guard(
            "vst3 IMidiMapping2::getNumMidi1ControllerAssignments",
            0,
            || match self.instance() {
                Some(instance) if direction == kInput as BusDirections => {
                    Assignments::of(&instance).all().count() as uint32
                }
                _ => 0,
            },
        )
    }

    unsafe fn getMidi1ControllerAssignments(
        &self,
        direction: BusDirections,
        list: *const Midi1ControllerParamIDAssignmentList,
    ) -> tresult {
        guard(
            "vst3 IMidiMapping2::getMidi1ControllerAssignments",
            kResultFalse,
            || {
                // SAFETY: the host's list for the call, or null.
                let Some(list) = (unsafe { list.as_ref() }) else {
                    return kInvalidArgument;
                };
                if list.map.is_null() && list.count > 0 {
                    return kInvalidArgument;
                }
                let Some(instance) = self.instance() else {
                    return kResultFalse;
                };
                if direction != kInput as BusDirections {
                    return kResultTrue;
                }
                let assignments = Assignments::of(&instance);
                for (at, assignment) in assignments.all().take(list.count as usize).enumerate() {
                    // SAFETY: the host allocated `count` entries at `map`.
                    unsafe { list.map.add(at).write(assignment) };
                }
                kResultTrue
            },
        )
    }
}

impl<const O: u8> ControllerObject<O> {
    /// A controller the user moved, for the plugin's MIDI learn.
    fn learn(&self, bus: int32, channel: int16, number: CtrlNumber) -> tresult {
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
    }
}

impl<const O: u8> IMidiLearnTrait for ControllerObject<O> {
    unsafe fn onLiveMIDIControllerInput(
        &self,
        bus: int32,
        channel: int16,
        number: CtrlNumber,
    ) -> tresult {
        guard(
            "vst3 IMidiLearn::onLiveMIDIControllerInput",
            kResultFalse,
            || self.learn(bus, channel, number),
        )
    }
}

/// The core learns MIDI 1.0 controllers only.
impl<const O: u8> IMidiLearn2Trait for ControllerObject<O> {
    unsafe fn onLiveMidi2ControllerInput(
        &self,
        _bus: int32,
        _channel: u8,
        _controller: Midi2Controller,
    ) -> tresult {
        guard(
            "vst3 IMidiLearn2::onLiveMidi2ControllerInput",
            kResultFalse,
            || kResultFalse,
        )
    }

    unsafe fn onLiveMidi1ControllerInput(
        &self,
        bus: int32,
        channel: u8,
        number: CtrlNumber,
    ) -> tresult {
        guard(
            "vst3 IMidiLearn2::onLiveMidi1ControllerInput",
            kResultFalse,
            || self.learn(bus, int16::from(channel), number),
        )
    }
}
