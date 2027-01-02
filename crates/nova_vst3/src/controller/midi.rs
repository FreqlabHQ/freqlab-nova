//! `IMidiMapping`, `IMidiMapping2`, `IMidiLearn` and `IMidiLearn2`: MIDI controllers as
//! parameters. A MIDI 2.0 host reads every assignment at once through `IMidiMapping2`,
//! registered and assignable controllers included; others ask controller by controller.
//! Both answer from [`Assignments`].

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
    Midi1ControllerParamIDAssignmentList, Midi2Controller, Midi2ControllerParamIDAssignment,
    Midi2ControllerParamIDAssignmentList,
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

/// A MIDI 2.0 registered or assignable controller as the core's.
pub(crate) fn midi2_controller_of(controller: Midi2Controller) -> MidiController {
    let (bank, index) = (controller.byte1 & 0x7f, controller.byte2 & 0x7f);
    if controller.byte1 & 0x80 != 0 {
        MidiController::Registered { bank, index }
    } else {
        MidiController::Assignable { bank, index }
    }
}

/// The core's MIDI 2.0 controller as VST3's; `None` for a MIDI 1.0 one.
pub(crate) fn midi2_controller(controller: MidiController) -> Option<Midi2Controller> {
    let (registered, bank, index) = match controller {
        MidiController::Registered { bank, index } => (0x80, bank, index),
        MidiController::Assignable { bank, index } => (0, bank, index),
        _ => return None,
    };
    Some(Midi2Controller {
        byte1: registered | (bank & 0x7f),
        byte2: index & 0x7f,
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

    /// The parameter the plugin maps `controller` on `channel` of event bus `bus` to.
    fn mapped(&self, bus: int32, channel: int16, controller: MidiController) -> Option<ParamID> {
        if !(0..16).contains(&channel) {
            return None;
        }
        let port = *usize::try_from(bus)
            .ok()
            .and_then(|bus| self.ports.get(bus))?;
        let mapping = self.instance.caps.midi_mapping.as_ref()?;
        // A plugin that maps controllers itself answers for any of its note inputs.
        let param = mapping.controller_param(port, channel as u8, controller)?;
        Some(param & nova_plugin_api::PARAM_ID_MASK)
    }

    /// The parameter `number` on `channel` of event bus `bus` moves.
    fn param(&self, bus: int32, channel: int16, number: CtrlNumber) -> Option<ParamID> {
        if !(0..16).contains(&channel) {
            return None;
        }
        if let Some(param) =
            controller_of(number).and_then(|controller| self.mapped(bus, channel, controller))
        {
            return Some(param);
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

    /// Every MIDI 2.0 assignment, bus by bus, channel by channel: what
    /// [`mapped`](Self::mapped) answers for each registered or assignable controller the
    /// plugin maps on some channel.
    fn all_midi2(&self) -> Vec<Midi2ControllerParamIDAssignment> {
        let Some(mapping) = self.instance.caps.midi_mapping.as_ref() else {
            return Vec::new();
        };
        let mut controllers: Vec<MidiController> = mapping
            .mappings()
            .into_iter()
            .map(|mapped| mapped.controller)
            .filter(|controller| controller.is_midi2())
            .collect();
        controllers.sort_by_key(|&controller| {
            midi2_controller(controller).map(|vst3| (vst3.byte1, vst3.byte2))
        });
        controllers.dedup();
        let mut all = Vec::new();
        for bus in 0..self.ports.len() as int32 {
            for channel in 0..16 {
                for &controller in &controllers {
                    if let (Some(id), Some(vst3)) = (
                        self.mapped(bus, channel, controller),
                        midi2_controller(controller),
                    ) {
                        all.push(Midi2ControllerParamIDAssignment {
                            pId: id,
                            busIndex: bus,
                            channel: channel as u8,
                            controller: vst3,
                        });
                    }
                }
            }
        }
        all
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

impl<const O: u8> IMidiMapping2Trait for ControllerObject<O> {
    unsafe fn getNumMidi2ControllerAssignments(&self, direction: BusDirections) -> uint32 {
        guard(
            "vst3 IMidiMapping2::getNumMidi2ControllerAssignments",
            0,
            || match self.instance() {
                Some(instance) if direction == kInput as BusDirections => {
                    Assignments::of(&instance).all_midi2().len() as uint32
                }
                _ => 0,
            },
        )
    }

    unsafe fn getMidi2ControllerAssignments(
        &self,
        direction: BusDirections,
        list: *const Midi2ControllerParamIDAssignmentList,
    ) -> tresult {
        guard(
            "vst3 IMidiMapping2::getMidi2ControllerAssignments",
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
                let all = Assignments::of(&instance).all_midi2();
                for (at, assignment) in all.into_iter().take(list.count as usize).enumerate() {
                    // SAFETY: the host allocated `count` entries at `map`.
                    unsafe { list.map.add(at).write(assignment) };
                }
                kResultTrue
            },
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
    fn learn(&self, bus: int32, channel: int16, controller: Option<MidiController>) -> tresult {
        let Some(instance) = self.instance() else {
            return kResultFalse;
        };
        let (Some(learn), Some(controller)) = (instance.caps.midi_learn.as_ref(), controller)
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
            || self.learn(bus, channel, controller_of(number)),
        )
    }
}

impl<const O: u8> IMidiLearn2Trait for ControllerObject<O> {
    unsafe fn onLiveMidi2ControllerInput(
        &self,
        bus: int32,
        channel: u8,
        controller: Midi2Controller,
    ) -> tresult {
        guard(
            "vst3 IMidiLearn2::onLiveMidi2ControllerInput",
            kResultFalse,
            || {
                let controller = midi2_controller_of(controller);
                self.learn(bus, int16::from(channel), Some(controller))
            },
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
            || self.learn(bus, int16::from(channel), controller_of(number)),
        )
    }
}
