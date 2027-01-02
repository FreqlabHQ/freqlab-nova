//! The backend as particular hosts drive it: calls they make or leave out, and the newer
//! interfaces they offer or ask for.

use std::ffi::c_void;

use nova_format_runtime::testing::GAIN_REDUCTION_DB;
use nova_plugin_api::TransportRequest;
use vst3::Steinberg::Vst::BusDirections_::{kInput, kOutput};
use vst3::Steinberg::Vst::{
    BusDirections, IEditControllerHostEditingTrait, IHostApplication, IHostApplicationTrait,
    IMidiMapping, IMidiMappingTrait, IParamValueQueue, IParamValueQueueTrait, IParameterChanges,
    IParameterChangesTrait, ParamID, ParamValue, String128,
};
use vst3::Steinberg::{FUnknown, TUID, int16, kNotImplemented, kResultTrue};

use super::*;
use crate::sdk::transport_action::{LOCATE, PLAYBACK_START, RECORD_ON_PLAYBACK_START};
use crate::sdk::{
    IGainReductionInfo, IGainReductionInfoTrait, IMidiMapping2, IMidiMapping2Trait,
    ITransportControl, ITransportControlTrait, Midi1ControllerParamIDAssignment,
    Midi1ControllerParamIDAssignmentList, TransportPosition,
};

/// One parameter's change in a block: a single point at the block's last frame, where
/// hosts put them.
struct HostQueue {
    id: ParamID,
    value: ParamValue,
}

impl Class for HostQueue {
    type Interfaces = (IParamValueQueue,);
}

impl IParamValueQueueTrait for HostQueue {
    unsafe fn getParameterId(&self) -> ParamID {
        self.id
    }
    unsafe fn getPointCount(&self) -> int32 {
        1
    }
    unsafe fn getPoint(&self, index: int32, offset: *mut int32, value: *mut ParamValue) -> tresult {
        if index != 0 {
            return kResultFalse;
        }
        // SAFETY: the backend's out-parameters.
        unsafe {
            *offset = FRAMES as int32 - 1;
            *value = self.value;
        }
        kResultOk
    }
    unsafe fn addPoint(&self, _: int32, _: ParamValue, _: *mut int32) -> tresult {
        kResultFalse
    }
}

/// The host's parameter changes for a block.
struct HostChanges(Vec<ComWrapper<HostQueue>>);

impl HostChanges {
    fn of(changes: &[(ParamID, ParamValue)]) -> ComWrapper<Self> {
        ComWrapper::new(Self(
            changes
                .iter()
                .map(|&(id, value)| ComWrapper::new(HostQueue { id, value }))
                .collect(),
        ))
    }
}

impl Class for HostChanges {
    type Interfaces = (IParameterChanges,);
}

impl IParameterChangesTrait for HostChanges {
    unsafe fn getParameterCount(&self) -> int32 {
        self.0.len() as int32
    }
    unsafe fn getParameterData(&self, index: int32) -> *mut IParamValueQueue {
        self.0
            .get(index as usize)
            .and_then(|queue| queue.as_com_ref::<IParamValueQueue>())
            .map_or(std::ptr::null_mut(), |queue| queue.as_ptr())
    }
    unsafe fn addParameterData(&self, _: *const ParamID, _: *mut int32) -> *mut IParamValueQueue {
        std::ptr::null_mut()
    }
}

/// One stereo block with `changes` from the host, over host buses of `channels` each.
fn process_with(
    processor: &Processor,
    changes: &[(ParamID, ParamValue)],
    channels: usize,
) -> (tresult, Vec<[f32; FRAMES]>, u64) {
    let mut input = vec![[0.25_f32; FRAMES]; channels];
    let mut output = vec![[STALE; FRAMES]; channels];
    let mut input_channels: Vec<_> = input.iter_mut().map(|c| c.as_mut_ptr()).collect();
    let mut output_channels: Vec<_> = output.iter_mut().map(|c| c.as_mut_ptr()).collect();
    let (mut inputs, mut outputs) =
        stereo_buses(input_channels.as_mut_ptr(), output_channels.as_mut_ptr());
    inputs.numChannels = channels as int32;
    outputs.numChannels = channels as int32;
    let mut data = process_data(FRAMES, &mut inputs, &mut outputs);
    let changes = HostChanges::of(changes);
    let list = changes.to_com_ptr::<IParameterChanges>().unwrap();
    data.inputParameterChanges = list.as_ptr();
    // SAFETY: `data` describes live buffers and lists for the call.
    let result = unsafe { processor.process(&mut data) };
    (result, output, outputs.silenceFlags)
}

#[test]
fn a_host_that_never_calls_set_processing_is_processed() {
    let (entry, _faults) = entry();
    let processor = Processor::new(entry, 0);
    // SAFETY: a null host context is allowed.
    unsafe { assert_eq!(processor.initialize(std::ptr::null_mut()), kResultOk) };
    activate(&processor);
    let (result, output) = process(&processor);
    assert_eq!(result, kResultOk);
    assert!(all(&output, MARK), "processed with no setProcessing");
    // SAFETY: a host that stops processing.
    unsafe { processor.setProcessing(0) };
    assert_eq!(
        process(&processor).0,
        kNotInitialized,
        "an explicit stop wins"
    );
}

#[test]
fn a_bus_of_another_width_plays_on_the_channels_in_common() {
    let (processor, _faults) = running_processor();
    // A mono track in Studio One: one channel each way for the stereo plugin.
    let (result, output, _) = process_with(&processor, &[], 1);
    assert_eq!(result, kResultOk);
    assert!(output[0].iter().all(|&sample| sample == MARK));
    // A host bus wider than the port: the channel the plugin has no port for is cleared.
    let (result, output, silent) = process_with(&processor, &[], 3);
    assert_eq!(result, kResultOk);
    assert!(output[..2].iter().flatten().all(|&sample| sample == MARK));
    assert!(output[2].iter().all(|&sample| sample == 0.0));
    assert_eq!(silent, 0b100);
}

#[test]
fn the_hosts_gestures_reach_the_plugin_around_its_changes() {
    let (entry, faults) = entry();
    faults.param_count.store(1, Ordering::Relaxed);
    let (processor, controller) = connected(entry, entry);
    activate(&processor);
    // SAFETY: a host's calls: its own gesture on parameter 1 around two blocks.
    unsafe {
        processor.setProcessing(1);
        assert_eq!(controller.beginEditFromHost(1), kResultOk);
        assert_eq!(
            controller.beginEditFromHost(99),
            kResultFalse,
            "no such parameter"
        );
    }
    process_with(&processor, &[(1, 0.5)], 2);
    assert_eq!(*faults.param_events.lock(), ['b', 'v']);
    // SAFETY: as above.
    unsafe { assert_eq!(controller.endEditFromHost(1), kResultOk) };
    process_with(&processor, &[(1, 0.75)], 2);
    assert_eq!(
        *faults.param_events.lock(),
        ['v', 'e'],
        "the end after the last value"
    );
    // SAFETY: a host's teardown.
    unsafe {
        controller.disconnect(std::ptr::null_mut());
        processor.disconnect(std::ptr::null_mut());
        controller.terminate();
        processor.terminate();
    }
}

/// A host context that names the host `name` and takes transport requests, all but
/// recording.
struct HostContext {
    name: &'static str,
    actions: RefCell<Vec<(int32, Option<f64>)>>,
}

impl Class for HostContext {
    type Interfaces = (IHostApplication, ITransportControl);
}

impl IHostApplicationTrait for HostContext {
    unsafe fn getName(&self, name: *mut String128) -> tresult {
        // SAFETY: the backend's String128.
        crate::text::copy_utf16(self.name, unsafe { &mut *name });
        kResultOk
    }
    unsafe fn createInstance(&self, _: *mut TUID, _: *mut TUID, _: *mut *mut c_void) -> tresult {
        kNotImplemented
    }
}

impl ITransportControlTrait for HostContext {
    unsafe fn requestAction(&self, action: int32, position: *mut TransportPosition) -> tresult {
        // SAFETY: null, or a position for the call.
        let beats = unsafe { position.as_ref() }.map(|position| {
            assert_eq!(position.kind, crate::sdk::POSITION_QUARTER_NOTES);
            // SAFETY: the backend sends quarter notes.
            unsafe { position.value.quarter_notes }
        });
        self.actions.borrow_mut().push((action, beats));
        kResultOk
    }
    unsafe fn isActionSupported(&self, action: int32) -> tresult {
        if action == RECORD_ON_PLAYBACK_START {
            kResultFalse
        } else {
            kResultOk
        }
    }
}

fn processor_in(host: &ComWrapper<HostContext>) -> (Processor, Arc<Faults>) {
    let (entry, faults) = entry();
    faults.param_count.store(1, Ordering::Relaxed);
    let processor = Processor::new(entry, 0);
    let context = host.to_com_ptr::<FUnknown>().unwrap();
    // SAFETY: a live host context for the call.
    unsafe { assert_eq!(processor.initialize(context.as_ptr()), kResultOk) };
    activate(&processor);
    // SAFETY: the host's call after activating.
    unsafe { processor.setProcessing(1) };
    (processor, faults)
}

#[test]
fn transport_requests_reach_a_host_that_takes_them() {
    let host = ComWrapper::new(HostContext {
        name: "Transport Host",
        actions: RefCell::new(Vec::new()),
    });
    let (processor, _faults) = processor_in(&host);
    let instance = processor.instance().unwrap();
    assert!(instance.request_transport(TransportRequest::Jump(4.0)));
    assert!(instance.request_transport(TransportRequest::TogglePlay));
    assert!(
        !instance.request_transport(TransportRequest::Record(true)),
        "an action the host doesn't support"
    );
    assert_eq!(
        *host.actions.borrow(),
        [(LOCATE, Some(4.0)), (PLAYBACK_START, None)]
    );
    // A host without the interface takes none.
    let (processor, _faults) = running_processor();
    let instance = processor.instance().unwrap();
    assert!(!instance.request_transport(TransportRequest::Start));
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[test]
fn a_stale_value_after_a_load_is_dropped_and_edited_in_the_host() {
    let live = ComWrapper::new(HostContext {
        name: "Live 12",
        actions: RefCell::new(Vec::new()),
    });
    let (processor, faults) = processor_in(&live);
    let instance = processor.instance().unwrap();
    assert_eq!(
        instance.host_family,
        nova_plugin_api::HostFamily::AbletonLive
    );
    let host = ComWrapper::new(RecordingHandler::default());
    instance.ui.lock().handler = host.to_com_ptr::<IComponentHandler>();
    // The load moves parameter 1 from 0 to 0.75.
    faults.param_values[0].store(0.75_f32.to_bits(), Ordering::Relaxed);
    // SAFETY: the host's load, with a live stream.
    unsafe { assert_eq!(processor.setState(stream(b"set").as_ptr()), kResultOk) };
    // Live sends the value it knew before the load with the first block.
    let received = faults.values_received();
    process_with(&processor, &[(1, 0.0)], 2);
    assert_eq!(
        faults.values_received(),
        received,
        "the stale value is dropped"
    );
    instance.idle();
    assert_eq!(
        *host.edits.borrow(),
        ['b', 'v', 'e'],
        "and Live is told the loaded one"
    );
    assert!(
        host.restarts
            .borrow()
            .iter()
            .any(|&(flags, _)| flags & kParamValuesChanged as int32 != 0),
        "after setState returned"
    );
    // Later blocks are the host's to change.
    process_with(&processor, &[(1, 0.0)], 2);
    assert_eq!(faults.values_received(), received + 1);
    instance.ui.lock().handler = None;
}

#[test]
fn a_midi_2_host_reads_the_assignments_a_midi_1_host_asks_for_one_by_one() {
    let (entry, faults) = entry();
    faults.midi_in.store(true, Ordering::Relaxed);
    let processor = Processor::new(entry, 0);
    start(&processor);
    let instance = processor.instance().unwrap();
    assert!(instance.shape.midi_mapping);
    let controller =
        crate::controller::create(entry, 0, instance.shape, Some(instance.clone())).unwrap();
    let mapping = controller.cast::<IMidiMapping>().unwrap();
    let mapping2 = controller.cast::<IMidiMapping2>().unwrap();
    // SAFETY: a host's calls, with a list it allocated.
    unsafe {
        assert_eq!(
            mapping2.getNumMidi2ControllerAssignments(kInput as BusDirections),
            0
        );
        assert_eq!(
            mapping2.getNumMidi1ControllerAssignments(kOutput as BusDirections),
            0
        );
        let count = mapping2.getNumMidi1ControllerAssignments(kInput as BusDirections);
        assert_eq!(
            count as usize,
            crate::params::CONTROLLERS,
            "one channel's proxies"
        );
        let empty = Midi1ControllerParamIDAssignment {
            pId: 0,
            busIndex: -1,
            channel: 0,
            controller: -1,
        };
        let mut map = vec![empty; count as usize];
        let list = Midi1ControllerParamIDAssignmentList {
            count,
            map: map.as_mut_ptr(),
        };
        assert_eq!(
            mapping2.getMidi1ControllerAssignments(kInput as BusDirections, &list),
            kResultTrue
        );
        for assignment in &map {
            let mut id = 0;
            assert_eq!(
                mapping.getMidiControllerAssignment(
                    assignment.busIndex,
                    int16::from(assignment.channel),
                    assignment.controller,
                    &mut id
                ),
                kResultTrue
            );
            assert_eq!(id, assignment.pId, "{assignment:?}");
        }
    }
}

#[test]
fn a_gain_reduction_meter_reaches_the_hosts_mixer() {
    let (entry, faults) = entry();
    faults.gain_reduction.store(true, Ordering::Relaxed);
    let processor = Processor::new(entry, 0);
    start(&processor);
    let instance = processor.instance().unwrap();
    assert!(instance.shape.gain_reduction);
    let controller =
        crate::controller::create(entry, 0, instance.shape, Some(instance.clone())).unwrap();
    let meter = controller.cast::<IGainReductionInfo>().unwrap();
    // SAFETY: a host's poll.
    let reduction = unsafe { meter.getGainReductionValueInDb() };
    assert_eq!(reduction, GAIN_REDUCTION_DB);
}
