//! What the plugin asks of hosts that offer the newer handler interfaces: bus activation
//! and progress; and MIDI 2.0 controllers it maps, through `IMidiMapping2` and
//! `IMidiLearn2`.

use nova_plugin_api::{MidiController, MidiMapping, ProgressKind};
use vst3::Steinberg::Vst::BusDirections_::kInput;
use vst3::Steinberg::Vst::IProgress_::ProgressType_::{AsyncStateRestoration, UIBackgroundTask};
use vst3::Steinberg::Vst::IProgress_::{ID, ProgressType};
use vst3::Steinberg::Vst::{
    BusDirection, BusDirections, IComponentHandlerBusActivation,
    IComponentHandlerBusActivationTrait, IProgress, IProgressTrait, MediaType, TChar,
};
use vst3::Steinberg::{TBool, kResultTrue};

use super::*;
use crate::sdk::{
    IMidiLearn2, IMidiLearn2Trait, IMidiMapping2, IMidiMapping2Trait, Midi2Controller,
    Midi2ControllerParamIDAssignment, Midi2ControllerParamIDAssignmentList,
};

/// What a [`ModernHost`] was asked.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Call {
    Bus(MediaType, BusDirection, int32, TBool),
    Start(ProgressType, ID),
    Update(ID, f64),
    Finish(ID),
}

/// A component handler with bus activation and progress, which takes every request.
#[derive(Default)]
struct ModernHost {
    calls: RefCell<Vec<Call>>,
    next_id: Cell<ID>,
}

impl Class for ModernHost {
    type Interfaces = (IComponentHandler, IComponentHandlerBusActivation, IProgress);
}

impl IComponentHandlerTrait for ModernHost {
    unsafe fn beginEdit(&self, _: u32) -> tresult {
        kResultOk
    }
    unsafe fn performEdit(&self, _: u32, _: f64) -> tresult {
        kResultOk
    }
    unsafe fn endEdit(&self, _: u32) -> tresult {
        kResultOk
    }
    unsafe fn restartComponent(&self, _: int32) -> tresult {
        kResultOk
    }
}

impl IComponentHandlerBusActivationTrait for ModernHost {
    unsafe fn requestBusActivation(
        &self,
        media: MediaType,
        direction: BusDirection,
        index: int32,
        state: TBool,
    ) -> tresult {
        self.calls
            .borrow_mut()
            .push(Call::Bus(media, direction, index, state));
        kResultOk
    }
}

impl IProgressTrait for ModernHost {
    unsafe fn start(&self, kind: ProgressType, _: *const TChar, id: *mut ID) -> tresult {
        let next = self.next_id.get() + 1;
        self.next_id.set(next);
        // SAFETY: the backend's out-parameter.
        unsafe { *id = next };
        self.calls.borrow_mut().push(Call::Start(kind, next));
        kResultOk
    }
    unsafe fn update(&self, id: ID, value: f64) -> tresult {
        self.calls.borrow_mut().push(Call::Update(id, value));
        kResultOk
    }
    unsafe fn finish(&self, id: ID) -> tresult {
        self.calls.borrow_mut().push(Call::Finish(id));
        kResultOk
    }
}

fn with_modern_host() -> (Processor, Arc<Faults>, ComWrapper<ModernHost>) {
    let (processor, faults) = running_processor();
    let host = ComWrapper::new(ModernHost::default());
    processor.instance().unwrap().ui.lock().handler = host.to_com_ptr::<IComponentHandler>();
    (processor, faults, host)
}

#[test]
fn a_bus_request_reaches_a_host_with_bus_activation() {
    let (processor, faults, host) = with_modern_host();
    let ports = faults.host().audio_ports;
    assert!(ports.request_bus_active(true, 0, false));
    assert!(ports.request_bus_active(false, 1, true));
    assert_eq!(
        *host.calls.borrow(),
        [
            Call::Bus(kAudio as MediaType, kInput as BusDirection, 0, 0),
            Call::Bus(kAudio as MediaType, kOutput as BusDirection, 1, 1),
        ]
    );
    // A host without the interface takes none.
    processor.instance().unwrap().ui.lock().handler = None;
    assert!(!ports.request_bus_active(true, 0, true));
}

#[test]
fn progress_reaches_the_host_on_the_idle_tick() {
    let (processor, faults, host) = with_modern_host();
    let instance = processor.instance().unwrap();
    let state = faults.host().state;
    state.progress(ProgressKind::StateLoad, Some(0.0));
    state.progress(ProgressKind::Task, Some(0.25));
    assert!(host.calls.borrow().is_empty(), "the UI thread's calls");
    instance.idle();
    assert_eq!(
        *host.calls.borrow(),
        [
            Call::Start(AsyncStateRestoration, 1),
            Call::Start(UIBackgroundTask, 2),
            Call::Update(2, 0.25),
        ]
    );
    host.calls.borrow_mut().clear();
    instance.idle();
    assert!(host.calls.borrow().is_empty(), "nothing new");
    state.progress(ProgressKind::Task, Some(0.5));
    state.progress(ProgressKind::StateLoad, None);
    instance.idle();
    assert_eq!(
        *host.calls.borrow(),
        [Call::Finish(1), Call::Update(2, 0.5)]
    );
    host.calls.borrow_mut().clear();
    // An operation that started and ended between two ticks never shows.
    state.progress(ProgressKind::StateLoad, Some(0.0));
    state.progress(ProgressKind::StateLoad, None);
    state.progress(ProgressKind::Task, None);
    instance.idle();
    assert_eq!(*host.calls.borrow(), [Call::Finish(2)]);
}

const REGISTERED: MidiController = MidiController::Registered { bank: 0, index: 5 };
const ASSIGNABLE: MidiController = MidiController::Assignable { bank: 3, index: 21 };

#[test]
fn a_midi_2_host_reads_and_teaches_registered_and_assignable_controllers() {
    let (entry, faults) = entry();
    faults.midi_in.store(true, Ordering::Relaxed);
    faults.midi_map.store(true, Ordering::Relaxed);
    faults.param_count.store(3, Ordering::Relaxed);
    *faults.mappings.lock() = vec![
        MidiMapping {
            channel: None,
            controller: REGISTERED,
            param_id: 1,
        },
        MidiMapping {
            channel: Some(2),
            controller: REGISTERED,
            param_id: 2,
        },
        MidiMapping {
            channel: Some(0),
            controller: MidiController::Cc(7),
            param_id: 3,
        },
    ];
    let processor = Processor::new(entry, 0);
    start(&processor);
    let instance = processor.instance().unwrap();
    let controller =
        crate::controller::create(entry, 0, instance.shape, Some(instance.clone())).unwrap();
    let mapping2 = controller.cast::<IMidiMapping2>().unwrap();
    let input = kInput as BusDirections;
    let read = || {
        // SAFETY: a host's calls, with a list it allocated.
        unsafe {
            let count = mapping2.getNumMidi2ControllerAssignments(input);
            let empty = Midi2ControllerParamIDAssignment {
                pId: 0,
                busIndex: -1,
                channel: 0,
                controller: Midi2Controller { byte1: 0, byte2: 0 },
            };
            let mut map = vec![empty; count as usize];
            let list = Midi2ControllerParamIDAssignmentList {
                count,
                map: map.as_mut_ptr(),
            };
            assert_eq!(
                mapping2.getMidi2ControllerAssignments(input, &list),
                kResultTrue
            );
            map
        }
    };
    // Registered 0:5 is parameter 1 on every channel but 2, parameter 2 on that one;
    // MIDI 1.0 CC 7 is not in the list.
    let rpn = Midi2Controller {
        byte1: 0x80,
        byte2: 5,
    };
    let map = read();
    assert_eq!(map.len(), 16, "{map:?}");
    for assignment in &map {
        assert_eq!(assignment.controller, rpn);
        assert_eq!(assignment.busIndex, 0);
        let expected = if assignment.channel == 2 { 2 } else { 1 };
        assert_eq!(assignment.pId, expected, "{assignment:?}");
    }
    // SAFETY: a host's call.
    unsafe {
        assert_eq!(
            mapping2.getNumMidi2ControllerAssignments(kOutput as BusDirections),
            0
        );
    }

    // The user moves assignable 3:21 on channel 4 while the plugin learns parameter 3.
    faults.learning.lock().replace(3);
    let learn2 = controller.cast::<IMidiLearn2>().unwrap();
    let nrpn = Midi2Controller {
        byte1: 3,
        byte2: 21,
    };
    // SAFETY: a host's call.
    unsafe { assert_eq!(learn2.onLiveMidi2ControllerInput(0, 4, nrpn), kResultTrue) };
    assert!(faults.mappings.lock().contains(&MidiMapping {
        channel: Some(4),
        controller: ASSIGNABLE,
        param_id: 3,
    }));
    assert!(read().contains(&Midi2ControllerParamIDAssignment {
        pId: 3,
        busIndex: 0,
        channel: 4,
        controller: nrpn,
    }));
    assert!(
        instance
            .requests
            .midi_mapping_changed
            .load(Ordering::Acquire),
        "the host reads the mapping again"
    );
    // SAFETY: a host's call, with nothing waiting to learn.
    unsafe { assert_eq!(learn2.onLiveMidi2ControllerInput(0, 4, nrpn), kResultFalse) };
}

#[test]
fn midi_2_controllers_convert_both_ways() {
    use crate::controller::midi::{midi2_controller, midi2_controller_of};
    for controller in [REGISTERED, ASSIGNABLE] {
        assert_eq!(
            midi2_controller(controller).map(midi2_controller_of),
            Some(controller)
        );
    }
    assert_eq!(midi2_controller(MidiController::Cc(1)), None);
}
