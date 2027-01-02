//! The backend driven as a host drives it, with the shared fault-test plugin behind it:
//! what a panic in the plugin does to a block and to the calls after it, and the lifecycle
//! rules that need a whole instance to show.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova_format_runtime::testing::{FaultEntry, Faults, MARK};
use nova_plugin_api::{OutputEvent, ParamGestureEvent, ParamValueEvent};
use vst3::Steinberg::Vst::BusDirections_::kOutput;
use vst3::Steinberg::Vst::MediaTypes_::kAudio;
use vst3::Steinberg::Vst::ProcessModes_::kRealtime;
use vst3::Steinberg::Vst::RestartFlags_::{
    kIoChanged, kLatencyChanged, kMidiCCAssignmentChanged, kParamTitlesChanged, kParamValuesChanged,
};
use vst3::Steinberg::Vst::SymbolicSampleSizes_::kSample32;
use vst3::Steinberg::Vst::{
    AudioBusBuffers, Event, IAudioProcessorTrait, IComponentHandler, IComponentHandlerTrait,
    IComponentTrait, IConnectionPoint, IConnectionPointTrait, IEditControllerTrait, IEventList,
    IEventListTrait, ProcessData, ProcessSetup,
};
use vst3::Steinberg::{
    IBStream, IBStreamTrait, IPluginBaseTrait, int32, int64, kNotInitialized, kResultFalse,
    kResultOk, tresult,
};
use vst3::{Class, ComPtr, ComWrapper};

use crate::Vst3Entry;
use crate::controller::ControllerObject;
use crate::processor::Processor;

mod hosts;
mod plugin_requests;

const FRAMES: usize = 64;
/// What the host's output buffers hold before a block: neither silence nor the plugin's
/// mark, so a block nobody wrote shows.
const STALE: f32 = 9.0;

fn entry() -> (&'static Vst3Entry, Arc<Faults>) {
    let (plugin, faults) = FaultEntry::leak();
    (Box::leak(Box::new(Vst3Entry::new(plugin))), faults)
}

/// An initialised processor, set up for 32-bit blocks of [`FRAMES`], active and processing.
fn running_processor() -> (Processor, Arc<Faults>) {
    let (entry, faults) = entry();
    let processor = Processor::new(entry, 0);
    start(&processor);
    (processor, faults)
}

/// Initialises `processor`, sets it up for 32-bit blocks of [`FRAMES`], and activates it
/// and starts its processing.
fn start(processor: &Processor) {
    // SAFETY: a null host context is allowed (`quirks::host_application`).
    unsafe { assert_eq!(processor.initialize(std::ptr::null_mut()), kResultOk) };
    activate(processor);
    // SAFETY: the call a host makes after activating.
    unsafe { assert_eq!(processor.setProcessing(1), kResultOk) };
}

/// Sets an initialised `processor` up for 32-bit blocks of [`FRAMES`] and activates it.
fn activate(processor: &Processor) {
    let mut setup = ProcessSetup {
        processMode: kRealtime as int32,
        symbolicSampleSize: kSample32 as int32,
        maxSamplesPerBlock: FRAMES as int32,
        sampleRate: 48_000.0,
    };
    // SAFETY: the calls a host makes, in its order, with a live setup.
    unsafe {
        assert_eq!(processor.setupProcessing(&mut setup), kResultOk);
        assert_eq!(processor.setActive(1), kResultOk);
    }
}

/// One stereo bus each way, over arrays of two channel pointers.
fn stereo_buses(
    input_channels: *mut *mut f32,
    output_channels: *mut *mut f32,
) -> (AudioBusBuffers, AudioBusBuffers) {
    // SAFETY: plain data, filled in below.
    let (mut inputs, mut outputs): (AudioBusBuffers, AudioBusBuffers) =
        unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
    inputs.numChannels = 2;
    inputs.__field0.channelBuffers32 = input_channels;
    outputs.numChannels = 2;
    outputs.__field0.channelBuffers32 = output_channels;
    (inputs, outputs)
}

/// A realtime 32-bit block of `frames` over one input and one output bus, with no event
/// lists or context.
fn process_data(
    frames: usize,
    inputs: &mut AudioBusBuffers,
    outputs: &mut AudioBusBuffers,
) -> ProcessData {
    // SAFETY: plain data with null lists and context, which the backend allows.
    let mut data: ProcessData = unsafe { std::mem::zeroed() };
    data.processMode = kRealtime as int32;
    data.symbolicSampleSize = kSample32 as int32;
    data.numSamples = frames as int32;
    data.numInputs = 1;
    data.numOutputs = 1;
    data.inputs = inputs;
    data.outputs = outputs;
    data
}

/// One stereo block through `process`: its result, and the output as the host finds it.
fn process(processor: &Processor) -> (tresult, [[f32; FRAMES]; 2]) {
    let mut input = [[0.25_f32; FRAMES]; 2];
    let mut output = [[STALE; FRAMES]; 2];
    let mut input_channels = input.each_mut().map(|channel| channel.as_mut_ptr());
    let mut output_channels = output.each_mut().map(|channel| channel.as_mut_ptr());
    let (mut inputs, mut outputs) =
        stereo_buses(input_channels.as_mut_ptr(), output_channels.as_mut_ptr());
    let mut data = process_data(FRAMES, &mut inputs, &mut outputs);
    // SAFETY: `data` describes live buffers of `FRAMES` frames for the call.
    let result = unsafe { processor.process(&mut data) };
    (result, output)
}

fn all(output: &[[f32; FRAMES]; 2], value: f32) -> bool {
    output.iter().flatten().all(|&sample| sample == value)
}

#[test]
fn a_panic_in_process_silences_the_block_and_the_processor_is_not_called_again() {
    let (processor, faults) = running_processor();
    let (result, output) = process(&processor);
    assert_eq!(result, kResultOk);
    assert!(all(&output, MARK), "a healthy block is the plugin's");

    faults.panic_in_process.store(true, Ordering::Relaxed);
    let (result, output) = process(&processor);
    assert_eq!(result, kResultFalse, "the block that panicked fails");
    assert!(
        all(&output, 0.0),
        "and the half the plugin wrote is silenced"
    );
    assert_eq!(faults.process_calls(), 2);

    faults.panic_in_process.store(false, Ordering::Relaxed);
    for _ in 0..3 {
        let (result, output) = process(&processor);
        assert_eq!(result, kResultOk);
        assert!(all(&output, 0.0), "later blocks are silent");
    }
    assert_eq!(
        faults.process_calls(),
        2,
        "a processor that panicked is not called again"
    );

    // SAFETY: the calls a host makes to restart the plugin.
    unsafe {
        processor.setProcessing(0);
        assert_eq!(processor.setActive(0), kResultOk);
        assert_eq!(
            faults.reset_calls(),
            0,
            "nor is it reset on the way out: it is only handed back"
        );
        assert_eq!(processor.setActive(1), kResultOk);
        processor.setProcessing(1);
    }
    let (result, output) = process(&processor);
    assert_eq!(result, kResultOk);
    assert!(all(&output, MARK), "a new activation has a new processor");
}

#[test]
fn a_panic_in_reset_latches_the_processor_too() {
    let (processor, faults) = running_processor();
    faults.panic_in_reset.store(true, Ordering::Relaxed);
    // SAFETY: a host stopping and restarting processing.
    unsafe {
        processor.setProcessing(0);
        processor.setProcessing(1);
    }
    // The stop reaches the processor at the next block, and panics there.
    let (result, output) = process(&processor);
    assert_eq!(result, kResultOk);
    assert!(all(&output, 0.0));
    assert_eq!(faults.reset_calls(), 1);
    assert_eq!(faults.process_calls(), 0, "half reset: not processed");
}

#[test]
fn a_block_the_processor_fails_is_silent_and_the_next_is_processed() {
    let (processor, faults) = running_processor();
    faults.fail_process.store(true, Ordering::Relaxed);
    for _ in 0..2 {
        let (result, output) = process(&processor);
        assert_eq!(result, kResultOk);
        assert!(all(&output, 0.0), "what a failed block wrote isn't played");
    }
    assert_eq!(faults.process_calls(), 2, "an error doesn't latch");

    faults.fail_process.store(false, Ordering::Relaxed);
    let (result, output) = process(&processor);
    assert_eq!(result, kResultOk);
    assert!(all(&output, MARK));
}

#[test]
fn a_panic_in_activation_fails_the_call_and_the_next_one_succeeds() {
    let (processor, faults) = running_processor();
    // SAFETY: a host restarting the plugin.
    unsafe {
        processor.setProcessing(0);
        assert_eq!(processor.setActive(0), kResultOk);
        faults.panic_in_activate.store(true, Ordering::Relaxed);
        assert_eq!(
            processor.setActive(1),
            kResultFalse,
            "the panic stops at the boundary"
        );
        faults.panic_in_activate.store(false, Ordering::Relaxed);
        assert_eq!(
            processor.setActive(1),
            kResultOk,
            "the processor the panic consumed is replaced"
        );
        processor.setProcessing(1);
    }
    let (result, output) = process(&processor);
    assert_eq!(result, kResultOk);
    assert!(all(&output, MARK));
}

#[test]
fn set_processing_never_waits_for_the_processor_lock() {
    let (processor, faults) = running_processor();
    let instance = processor.instance().unwrap();
    {
        // As when the UI thread is flushing parameters: a `setProcessing` that took this
        // lock would never return here.
        let _held = instance.proc.lock();
        // SAFETY: a host call, which hosts may make on the audio thread.
        assert_eq!(unsafe { processor.setProcessing(0) }, kResultOk);
    }
    let (result, output) = process(&processor);
    assert_eq!(result, kNotInitialized, "processing is off");
    assert!(all(&output, 0.0));
    assert_eq!(
        faults.reset_calls(),
        1,
        "the stop reached the processor with the next holder of the lock"
    );
}

#[test]
fn a_stop_between_two_blocks_resets_the_processor_once() {
    let (processor, faults) = running_processor();
    // SAFETY: a host toggling processing, as offline renders do to reset a plugin.
    unsafe {
        processor.setProcessing(0);
        processor.setProcessing(1);
    }
    let (result, output) = process(&processor);
    assert_eq!(result, kResultOk);
    assert!(all(&output, MARK), "processing is on again");
    assert_eq!(
        faults.reset_calls(),
        1,
        "and the stop in between was not lost"
    );
}

#[test]
fn the_audio_thread_follows_a_rebuilt_parameter_table_without_freeing_the_old_one() {
    let (processor, _faults) = running_processor();
    let instance = processor.instance().unwrap();
    let old = instance.table();
    let references = Arc::strong_count(&old);
    instance.rescan_params(nova_plugin_api::ParamRescanFlags::LIST);
    let new = instance.table();
    assert!(!Arc::ptr_eq(&old, &new));
    process(&processor);
    {
        let proc = instance.proc.lock();
        assert!(
            Arc::ptr_eq(proc.block.as_ref().unwrap().table(), &new),
            "the block reads the table the controller answers from"
        );
    }
    assert_eq!(
        Arc::strong_count(&old),
        references - 1,
        "the instance let go of the old table; the audio thread only set it aside"
    );
    instance.idle();
    assert_eq!(
        Arc::strong_count(&old),
        1,
        "and the UI thread freed the audio thread's reference"
    );
}

/// A host handler that records what it is told, and whether that was during `setActive`.
#[derive(Default)]
struct RecordingHandler {
    in_set_active: Cell<bool>,
    restarts: RefCell<Vec<(int32, bool)>>,
    /// The plugin's edits: `'b'` begin, `'v'` a value, `'e'` end.
    edits: RefCell<Vec<char>>,
}

impl Class for RecordingHandler {
    type Interfaces = (IComponentHandler,);
}

impl IComponentHandlerTrait for RecordingHandler {
    unsafe fn beginEdit(&self, _: u32) -> tresult {
        self.edits.borrow_mut().push('b');
        kResultOk
    }
    unsafe fn performEdit(&self, _: u32, _: f64) -> tresult {
        self.edits.borrow_mut().push('v');
        kResultOk
    }
    unsafe fn endEdit(&self, _: u32) -> tresult {
        self.edits.borrow_mut().push('e');
        kResultOk
    }
    unsafe fn restartComponent(&self, flags: int32) -> tresult {
        self.restarts
            .borrow_mut()
            .push((flags, self.in_set_active.get()));
        kResultOk
    }
}

/// An inactive plugin with one parameter (ID 1) and `host` as its handler.
fn inactive_with_a_parameter(host: &ComWrapper<RecordingHandler>) -> (Processor, Arc<Faults>) {
    let (processor, faults) = running_processor();
    let instance = processor.instance().unwrap();
    faults.param_count.store(1, Ordering::Relaxed);
    instance.rescan_params(nova_plugin_api::ParamRescanFlags::LIST);
    instance.ui.lock().handler = host.to_com_ptr::<IComponentHandler>();
    // SAFETY: a host stopping and deactivating the plugin.
    unsafe {
        processor.setProcessing(0);
        assert_eq!(processor.setActive(0), kResultOk);
    }
    (processor, faults)
}

/// The inactive plugin's editor sends `events`; the next idle tick flushes them.
fn idle_flush(processor: &Processor, faults: &Faults, events: &[OutputEvent<'static>]) {
    let instance = processor.instance().unwrap();
    faults.inactive_flush_out.lock().extend_from_slice(events);
    instance.requests.flush.store(true, Ordering::Release);
    instance.idle();
}

fn begin(param_id: u32) -> OutputEvent<'static> {
    OutputEvent::ParamGestureBegin(ParamGestureEvent { time: 0, param_id })
}

fn value(param_id: u32, value: f64) -> OutputEvent<'static> {
    OutputEvent::ParamValue(ParamValueEvent {
        time: 0,
        param_id,
        value,
        note_id: -1,
        port_index: -1,
        channel: -1,
        key: -1,
    })
}

fn end(param_id: u32) -> OutputEvent<'static> {
    OutputEvent::ParamGestureEnd(ParamGestureEvent { time: 0, param_id })
}

#[test]
fn an_inactive_plugins_gesture_spans_idle_ticks_until_it_ends() {
    let host = ComWrapper::new(RecordingHandler::default());
    let (processor, faults) = inactive_with_a_parameter(&host);
    // A drag in the editor over three idle ticks (or edits from an editor thread).
    idle_flush(&processor, &faults, &[begin(1), value(1, 0.25)]);
    idle_flush(&processor, &faults, &[value(1, 0.5)]);
    idle_flush(&processor, &faults, &[end(1)]);
    assert_eq!(*host.edits.borrow(), ['b', 'v', 'v', 'e']);
    processor.instance().unwrap().ui.lock().handler = None;
}

#[test]
fn an_idle_gesture_still_open_ends_when_the_plugin_activates() {
    let host = ComWrapper::new(RecordingHandler::default());
    let (processor, faults) = inactive_with_a_parameter(&host);
    idle_flush(&processor, &faults, &[begin(1)]);
    // SAFETY: a host activating the plugin.
    unsafe { assert_eq!(processor.setActive(1), kResultOk) };
    let instance = processor.instance().unwrap();
    instance.idle();
    assert_eq!(
        *host.edits.borrow(),
        ['b', 'e'],
        "the host isn't left in touch"
    );
    instance.ui.lock().handler = None;
}

#[test]
fn a_changed_parameter_list_has_the_host_reread_infos_values_and_mappings() {
    let (processor, faults) = running_processor();
    let instance = processor.instance().unwrap();
    let host = ComWrapper::new(RecordingHandler::default());
    instance.ui.lock().handler = host.to_com_ptr::<IComponentHandler>();
    faults.param_count.store(2, Ordering::Relaxed);
    instance.rescan_params(nova_plugin_api::ParamRescanFlags::LIST);
    let expected = (kParamTitlesChanged | kParamValuesChanged | kMidiCCAssignmentChanged) as int32;
    assert_eq!(*host.restarts.borrow(), [(expected, false)]);
    instance.ui.lock().handler = None;
}

#[test]
fn a_latency_change_at_activation_reaches_the_host_after_set_active_returned() {
    let (processor, faults) = running_processor();
    let instance = processor.instance().unwrap();
    let host = ComWrapper::new(RecordingHandler::default());
    instance.ui.lock().handler = host.to_com_ptr::<IComponentHandler>();
    faults.report_latency_change.store(true, Ordering::Relaxed);
    // SAFETY: a host restarting the plugin.
    unsafe {
        processor.setProcessing(0);
        host.in_set_active.set(true);
        assert_eq!(processor.setActive(0), kResultOk);
        assert_eq!(processor.setActive(1), kResultOk);
        host.in_set_active.set(false);
    }
    assert!(
        host.restarts.borrow().is_empty(),
        "nothing is sent from inside setActive"
    );
    instance.idle();
    assert_eq!(
        *host.restarts.borrow(),
        [(kLatencyChanged as int32, false)],
        "the idle tick sends it"
    );
    instance.ui.lock().handler = None;
}

#[test]
fn a_bus_change_made_during_deactivation_is_in_place_when_set_active_returns() {
    let (processor, faults) = running_processor();
    let instance = processor.instance().unwrap();
    let host = ComWrapper::new(RecordingHandler::default());
    instance.ui.lock().handler = host.to_com_ptr::<IComponentHandler>();
    // SAFETY: a host call with no arguments to keep alive.
    let outputs = || unsafe { processor.getBusCount(kAudio as int32, kOutput as int32) };
    assert_eq!(outputs(), 1);
    faults
        .add_output_on_deactivate
        .store(true, Ordering::Relaxed);
    // SAFETY: a host restarting the plugin after it asked for a new bus set.
    unsafe {
        processor.setProcessing(0);
        host.in_set_active.set(true);
        assert_eq!(processor.setActive(0), kResultOk);
        host.in_set_active.set(false);
    }
    assert_eq!(
        outputs(),
        2,
        "the host reads the new busses as soon as setActive(false) returns"
    );
    assert!(
        host.restarts.borrow().is_empty(),
        "nothing is sent from inside setActive"
    );
    instance.idle();
    assert_eq!(
        *host.restarts.borrow(),
        [(kIoChanged as int32, false)],
        "the idle tick tells the host"
    );
    // SAFETY: the host activating the new set.
    assert_eq!(unsafe { processor.setActive(1) }, kResultOk);
    instance.ui.lock().handler = None;
}

/// A host stream over bytes in memory.
struct MemoryStream {
    data: Vec<u8>,
    at: Cell<usize>,
}

impl Class for MemoryStream {
    type Interfaces = (IBStream,);
}

impl IBStreamTrait for MemoryStream {
    unsafe fn read(
        &self,
        buffer: *mut std::ffi::c_void,
        bytes: int32,
        read: *mut int32,
    ) -> tresult {
        let at = self.at.get();
        let count = (bytes.max(0) as usize).min(self.data.len() - at);
        // SAFETY: the reader's buffer holds `bytes`, and `count` is within both.
        unsafe {
            std::ptr::copy_nonoverlapping(self.data[at..].as_ptr(), buffer.cast(), count);
            *read = count as int32;
        }
        self.at.set(at + count);
        kResultOk
    }
    unsafe fn write(&self, _: *mut std::ffi::c_void, _: int32, _: *mut int32) -> tresult {
        kResultFalse
    }
    unsafe fn seek(&self, _: int64, _: int32, _: *mut int64) -> tresult {
        kResultFalse
    }
    unsafe fn tell(&self, _: *mut int64) -> tresult {
        kResultFalse
    }
}

fn stream(bytes: &[u8]) -> ComPtr<IBStream> {
    ComWrapper::new(MemoryStream {
        data: bytes.to_vec(),
        at: Cell::new(0),
    })
    .to_com_ptr::<IBStream>()
    .unwrap()
}

#[test]
fn a_host_that_restores_only_through_the_controller_has_every_load_restored() {
    let (entry, faults) = entry();
    let controller = ControllerObject::for_test(entry, 0);
    // SAFETY: a host's calls, with live streams.
    unsafe {
        assert_eq!(controller.initialize(std::ptr::null_mut()), kResultOk);
        assert_eq!(controller.setState(stream(b"first").as_ptr()), kResultOk);
        assert_eq!(controller.setState(stream(b"second").as_ptr()), kResultOk);
    }
    assert_eq!(faults.restores(), 2);
    assert_eq!(*faults.state.lock(), b"second");
    // SAFETY: as above.
    unsafe { controller.terminate() };
}

/// A processor and a controller of the plugins `processor_entry` and `controller_entry`
/// offer, initialised and connected both ways as a host connects a component's two halves.
fn connected(
    processor_entry: &'static Vst3Entry,
    controller_entry: &'static Vst3Entry,
) -> (ComWrapper<Processor>, ComWrapper<ControllerObject<0>>) {
    let processor = ComWrapper::new(Processor::new(processor_entry, 0));
    let controller = ComWrapper::new(ControllerObject::for_test(controller_entry, 0));
    let processor_point = processor.to_com_ptr::<IConnectionPoint>().unwrap();
    let controller_point = controller.to_com_ptr::<IConnectionPoint>().unwrap();
    // SAFETY: a host's calls, in its order, with live connection points.
    unsafe {
        assert_eq!(processor.initialize(std::ptr::null_mut()), kResultOk);
        assert_eq!(controller.initialize(std::ptr::null_mut()), kResultOk);
        assert_eq!(processor.connect(controller_point.as_ptr()), kResultOk);
        assert_eq!(controller.connect(processor_point.as_ptr()), kResultOk);
    }
    (processor, controller)
}

#[test]
fn a_controller_adopts_its_own_classs_processor_and_no_other() {
    // One class: the controller shares the processor's instance, so the state the host
    // hands it is the one the component already restored.
    let (entry, faults) = entry();
    let (processor, controller) = connected(entry, entry);
    // SAFETY: a host's call, with a live stream.
    unsafe {
        assert_eq!(
            controller.setComponentState(stream(b"shared").as_ptr()),
            kResultOk
        )
    };
    assert_eq!(faults.restores(), 0);
    // SAFETY: a host's calls.
    unsafe {
        controller.disconnect(std::ptr::null_mut());
        processor.disconnect(std::ptr::null_mut());
        controller.terminate();
        processor.terminate();
    }

    // A processor of another class: the controller keeps its own instance, with its own
    // class's parameters, and restores the state into it.
    let (other_entry, other_faults) = self::entry();
    let (processor, controller) = connected(other_entry, entry);
    // SAFETY: as above.
    unsafe {
        assert_eq!(
            controller.setComponentState(stream(b"own").as_ptr()),
            kResultOk
        )
    };
    assert_eq!(faults.restores(), 1);
    assert_eq!(other_faults.restores(), 0);
    // SAFETY: a host's calls.
    unsafe {
        controller.disconnect(std::ptr::null_mut());
        processor.disconnect(std::ptr::null_mut());
        controller.terminate();
        processor.terminate();
    }
}

#[test]
fn a_state_the_component_restored_is_not_restored_again_by_the_controller() {
    let (entry, faults) = entry();
    let controller = ControllerObject::for_test(entry, 0);
    // SAFETY: a host's calls, with live streams: each load arrives as the component's
    // state and then as the controller's own.
    unsafe {
        assert_eq!(controller.initialize(std::ptr::null_mut()), kResultOk);
        for load in [b"one", b"two"] {
            assert_eq!(
                controller.setComponentState(stream(load).as_ptr()),
                kResultOk
            );
            assert_eq!(controller.setState(stream(load).as_ptr()), kResultOk);
        }
    }
    assert_eq!(faults.restores(), 2, "once per load, not twice");
    // SAFETY: as above.
    unsafe { controller.terminate() };
}

#[test]
fn the_idle_tick_leaves_the_processor_lock_alone_while_the_host_processes() {
    let (processor, faults) = running_processor();
    let instance = processor.instance().unwrap();
    process(&processor);
    // An editor asks for a flush with every edit. The audio thread is inside a block:
    // a tick that went for the lock would wait for it here, and beside a real block
    // would park on it or silence the next one.
    instance.requests.flush.store(true, Ordering::Release);
    let (done, ticked) = std::sync::mpsc::channel();
    let in_a_block = instance.proc.lock();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            instance.idle();
            let _ = done.send(());
        });
        let returned = ticked.recv_timeout(std::time::Duration::from_secs(5));
        drop(in_a_block);
        assert!(returned.is_ok(), "the tick waited for the processor lock");
    });
    assert_eq!(faults.flush_calls(), 0, "the next block carries the edits");

    // Once the host stops processing, a tick flushes.
    // SAFETY: a host stopping processing.
    unsafe { processor.setProcessing(0) };
    instance.requests.flush.store(true, Ordering::Release);
    instance.idle();
    assert_eq!(faults.flush_calls(), 1);
}

#[test]
fn a_panic_in_an_inactive_flush_latches_until_the_next_activation() {
    let (processor, faults) = running_processor();
    let instance = processor.instance().unwrap();
    // SAFETY: a host deactivating the plugin.
    unsafe {
        processor.setProcessing(0);
        assert_eq!(processor.setActive(0), kResultOk);
    }
    faults
        .panic_in_inactive_flush
        .store(true, Ordering::Relaxed);
    instance.requests.flush.store(true, Ordering::Release);
    instance.idle();
    assert!(instance.fault.is_tripped());
    assert_eq!(faults.inactive_flush_calls(), 1);
    instance.requests.flush.store(true, Ordering::Release);
    instance.idle();
    assert_eq!(faults.inactive_flush_calls(), 1, "not flushed again");

    // SAFETY: a host activating the plugin again.
    unsafe {
        assert_eq!(processor.setActive(1), kResultOk);
        processor.setProcessing(1);
    }
    let (result, output) = process(&processor);
    assert_eq!(result, kResultOk);
    assert!(all(&output, MARK), "a new activation has a new processor");
}

#[test]
fn a_panic_in_deactivation_leaves_no_mark_that_defers_port_rescans() {
    let (processor, faults) = running_processor();
    let instance = processor.instance().unwrap();
    faults.panic_in_deactivate.store(true, Ordering::Relaxed);
    // SAFETY: a host deactivating the plugin; the entry point's guard answers the panic.
    assert_eq!(unsafe { processor.setActive(0) }, kResultFalse);
    assert!(
        !instance.ui.lock().deactivating,
        "the mark came down with the panic"
    );
}

#[test]
fn a_panic_in_a_state_restore_leaves_no_mark_that_holds_titles_back() {
    let (processor, faults) = running_processor();
    let instance = processor.instance().unwrap();
    faults.panic_in_restore.store(true, Ordering::Relaxed);
    // SAFETY: a host loading a state, with a live stream; the entry point's guard
    // answers the panic.
    let result = unsafe { processor.setState(stream(b"state").as_ptr()) };
    assert_eq!(result, kResultFalse);
    assert!(
        !instance.ui.lock().restoring_state,
        "the mark came down with the panic"
    );
}

#[test]
fn buffers_that_start_to_overlap_are_refused_whatever_passed_before() {
    let (processor, faults) = running_processor();
    let mut input = [[0.25_f32; FRAMES]; 2];
    let mut output = [[STALE; FRAMES]; 2];
    let mut input_channels = input.each_mut().map(|channel| channel.as_mut_ptr());
    let mut output_channels = output.each_mut().map(|channel| channel.as_mut_ptr());
    let (left, right) = (output_channels[0], output_channels[1]);
    // The channel array is written through this pointer once the host's data holds it.
    let channels = output_channels.as_mut_ptr();
    let (mut inputs, mut outputs) = stereo_buses(input_channels.as_mut_ptr(), channels);
    let mut data = process_data(FRAMES, &mut inputs, &mut outputs);
    // The same buffers block after block, as hosts pass them.
    for _ in 0..3 {
        // SAFETY: `data` describes live buffers of `FRAMES` frames for the call.
        assert_eq!(unsafe { processor.process(&mut data) }, kResultOk);
    }
    assert_eq!(faults.process_calls(), 3);

    // Both output channels on one buffer: two `&mut` slices over the same samples if the
    // plugin ran.
    // SAFETY: the array of two channel pointers above.
    unsafe { *channels.add(1) = left };
    // SAFETY: as above.
    assert_eq!(unsafe { processor.process(&mut data) }, kResultOk);
    assert_eq!(faults.process_calls(), 3, "the plugin isn't run");
    assert!(
        output[0].iter().all(|&sample| sample == 0.0),
        "and the block is silent, not what the buffer held"
    );

    // Apart again, the plugin runs again.
    // SAFETY: the array of two channel pointers above.
    unsafe { *channels.add(1) = right };
    // SAFETY: as above.
    assert_eq!(unsafe { processor.process(&mut data) }, kResultOk);
    assert_eq!(faults.process_calls(), 4);
    assert!(output[1].iter().all(|&sample| sample == MARK));
}

/// A host's output event list, which keeps each event as hosts do: the `Event` copied,
/// its SysEx bytes left where the plugin's pointer says.
#[derive(Default)]
struct RecordingEvents(RefCell<Vec<Event>>);

impl Class for RecordingEvents {
    type Interfaces = (IEventList,);
}

impl IEventListTrait for RecordingEvents {
    unsafe fn getEventCount(&self) -> int32 {
        self.0.borrow().len() as int32
    }
    unsafe fn getEvent(&self, _: int32, _: *mut Event) -> tresult {
        kResultFalse
    }
    unsafe fn addEvent(&self, event: *mut Event) -> tresult {
        // SAFETY: the backend passes a live event.
        self.0.borrow_mut().push(unsafe { *event });
        kResultOk
    }
}

#[test]
fn sysex_from_every_chunk_of_an_oversized_block_is_still_there_after_the_call() {
    const CHUNKS: usize = 3;
    const LONG: usize = FRAMES * CHUNKS;
    let (entry, faults) = entry();
    faults.sysex_out.store(true, Ordering::Relaxed);
    let processor = Processor::new(entry, 0);
    start(&processor);

    let mut input = [[0.25_f32; LONG]; 2];
    let mut output = [[STALE; LONG]; 2];
    let mut input_channels = input.each_mut().map(|channel| channel.as_mut_ptr());
    let mut output_channels = output.each_mut().map(|channel| channel.as_mut_ptr());
    let (mut inputs, mut outputs) =
        stereo_buses(input_channels.as_mut_ptr(), output_channels.as_mut_ptr());
    let events = ComWrapper::new(RecordingEvents::default());
    let list = events.to_com_ptr::<IEventList>().unwrap();
    // More than `setupProcessing` allowed: `quirks::prepared_chunks`.
    let mut data = process_data(LONG, &mut inputs, &mut outputs);
    data.outputEvents = list.as_ptr();
    // SAFETY: `data` describes live buffers of `LONG` frames and a live list.
    assert_eq!(unsafe { processor.process(&mut data) }, kResultOk);
    assert_eq!(faults.process_calls(), CHUNKS as u32);

    let sent: Vec<(int32, Vec<u8>)> = events
        .0
        .borrow()
        .iter()
        .map(|event| {
            // SAFETY: every event the test plugin sends is a SysEx data event, whose
            // bytes the backend keeps until the next `process` call.
            let bytes = unsafe {
                let data = event.__field0.data;
                std::slice::from_raw_parts(data.bytes, data.size as usize)
            };
            (event.sampleOffset, bytes.to_vec())
        })
        .collect();
    assert_eq!(
        sent,
        [
            (0, vec![0xf0, 1, 0xf7]),
            (FRAMES as int32, vec![0xf0, 2, 0xf7]),
            (2 * FRAMES as int32, vec![0xf0, 3, 0xf7]),
        ]
    );
}

/// The bindings' thunks are plain `extern "system"` functions, so a panic that reached
/// one would abort the host. Every method of every interface implemented here must
/// therefore open with the guard; a new method written without it fails this test.
#[test]
fn every_com_method_is_guarded() {
    fn sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, out);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                out.push(path);
            }
        }
    }
    let mut files = Vec::new();
    sources(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    let mut methods = 0;
    for file in files {
        // Tests implement host interfaces, which the host side need not guard.
        if file.ends_with("tests.rs") || file.parent().is_some_and(|dir| dir.ends_with("tests")) {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        let text = text.split("#[cfg(test)]\nmod tests").next().unwrap();
        let lines: Vec<&str> = text.lines().collect();
        let mut impl_indent = None;
        let mut at = 0;
        while at < lines.len() {
            let line = lines[at];
            let indent = line.len() - line.trim_start().len();
            if line.trim_start().starts_with("impl") && line.contains("Trait for ") {
                impl_indent = Some(indent);
            } else if impl_indent == Some(indent) && line.trim() == "}" {
                impl_indent = None;
            } else if impl_indent.is_some() && line.trim_start().starts_with("unsafe fn ") {
                while !lines[at].trim_end().ends_with('{') {
                    at += 1;
                }
                methods += 1;
                let first = lines[at + 1].trim_start();
                assert!(
                    first.starts_with("guard("),
                    "{}:{}: `{}` does not open with the panic guard",
                    file.display(),
                    at + 1,
                    line.trim()
                );
            }
            at += 1;
        }
    }
    assert!(methods > 90, "the scan found only {methods} methods");
}

/// The editor's side of a panic: the instance's fault record says so with the panic's
/// text, the plugin's restart request reaches the host from the idle tick as
/// `restartComponent(kLatencyChanged | kIoChanged)` (the host must deactivate and
/// reactivate the plugin), and that restart clears it.
#[test]
fn a_panic_reaches_the_plugins_fault_record_and_the_hosts_restart_clears_it() {
    let (processor, faults) = running_processor();
    let instance = processor.instance().unwrap();
    let host = ComWrapper::new(RecordingHandler::default());
    instance.ui.lock().handler = host.to_com_ptr::<IComponentHandler>();
    let fault = faults.fault();

    faults.panic_in_process.store(true, Ordering::Relaxed);
    assert_eq!(process(&processor).0, kResultFalse);
    assert!(fault.is_tripped());
    assert_eq!(
        fault.message().as_deref(),
        Some("fault test: process panicked on request")
    );
    faults.panic_in_process.store(false, Ordering::Relaxed);

    faults.request_restart();
    assert!(host.restarts.borrow().is_empty(), "sent from the idle tick");
    instance.idle();
    assert_eq!(
        *host.restarts.borrow(),
        [((kLatencyChanged | kIoChanged) as int32, false)]
    );

    // SAFETY: the host restarting the plugin, as those flags ask.
    unsafe {
        processor.setProcessing(0);
        assert_eq!(processor.setActive(0), kResultOk);
        assert!(fault.is_tripped(), "until a new processor is built");
        assert_eq!(processor.setActive(1), kResultOk);
        processor.setProcessing(1);
    }
    assert!(!fault.is_tripped());
    let (result, output) = process(&processor);
    assert_eq!(result, kResultOk);
    assert!(all(&output, MARK), "the new processor plays");
    instance.ui.lock().handler = None;
}

#[test]
fn each_controller_shape_has_a_class_with_exactly_its_optional_interfaces() {
    use vst3::Steinberg::Vst::{IMidiMapping, IParameterFunctionName, IRemapParamID};

    use crate::controller::ControllerShape;
    use crate::sdk::{IGainReductionInfo, IMidiMapping2};

    let (entry, _) = entry();
    for bits in 0..=ControllerShape::ALL {
        let shape = ControllerShape::from_bits(bits);
        let controller = crate::controller::create(entry, 0, shape, None)
            .unwrap_or_else(|| panic!("no class for {shape:?}"));
        let answers = ControllerShape {
            midi_mapping: controller.cast::<IMidiMapping>().is_some(),
            function_names: controller.cast::<IParameterFunctionName>().is_some(),
            remap: controller.cast::<IRemapParamID>().is_some(),
            gain_reduction: controller.cast::<IGainReductionInfo>().is_some(),
        };
        assert_eq!(answers, shape);
        assert_eq!(
            controller.cast::<IMidiMapping2>().is_some(),
            shape.midi_mapping,
            "{shape:?}"
        );
    }
}
