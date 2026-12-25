//! The engine driven as a front end drives it, over the fault-test plugin.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::ThreadId;

use nova_format_runtime::testing::{EDITED, Faults, MARK};
use nova_plugin_api::{
    GuiSize, HostLifecycle, HostParams, HostState, LoadedFormat, OutputEvent, ParamGestureEvent,
    ParamRescanFlags, PluginError, PluginResult, TransportEvent,
};

use super::*;
use crate::buffers::host_buffers;
use crate::elements::Buses;
use crate::midi::MidiOutput;
use crate::params::ParamTable;
use crate::sys::AudioTimeStamp;
use crate::testing::{HostList, fault_entry, time_stamp};

#[global_allocator]
static ALLOC: nova_alloc_check::CheckingAllocator = nova_alloc_check::CheckingAllocator;

const FRAMES: u32 = 64;
const RATE: f64 = 48_000.0;

/// A front end with nothing of its own.
struct TestUnit {
    engine: Engine<()>,
    buses: Buses,
    latency_changes: AtomicU32,
    /// The plugin's host, as the plugin's own threads keep it.
    proxy: Arc<HostProxy<Self>>,
    /// Where the unit was dropped.
    dropped_on: Arc<Mutex<Option<ThreadId>>>,
}

// SAFETY: the buses hold CoreFoundation strings (the ports' names), immutable objects with
// atomic retain counts, and the tests only read them.
unsafe impl Send for TestUnit {}
// SAFETY: as above.
unsafe impl Sync for TestUnit {}

impl Announce for TestUnit {
    fn latency_changed(&self) {
        self.latency_changes.fetch_add(1, Ordering::Relaxed);
    }
}

impl UnitHost for TestUnit {
    type Render = ();

    fn engine(&self) -> &Engine<()> {
        &self.engine
    }

    fn activate(self: &Arc<Self>) -> Result<(), ActivationError> {
        self.activate_here()
    }

    /// This front end has no lock of its own.
    fn with_host_lock_if_free<T>(&self, call: impl FnOnce() -> T) -> Option<T> {
        Some(call())
    }

    fn params_rescanned(self: &Arc<Self>, _flags: ParamRescanFlags) {}

    fn preset_loaded(&self, _load_key: &str) {}

    fn resize_requested(self: &Arc<Self>, _size: GuiSize) -> PluginResult<()> {
        Err(PluginError::InvalidState)
    }

    fn track_name(&self) -> Option<String> {
        None
    }
}

impl TestUnit {
    fn new() -> (Arc<Self>, Arc<Faults>) {
        Self::with_faults(|_| {})
    }

    /// A unit of a plugin `prepare` set up before it was created.
    fn with_faults(prepare: impl FnOnce(&Faults)) -> (Arc<Self>, Arc<Faults>) {
        let (entry, faults, description) = fault_entry();
        prepare(&faults);
        let proxy = Arc::new(HostProxy::<Self>::new());
        let created = Engine::create(
            "test",
            entry,
            0,
            &description,
            LoadedFormat::Auv2,
            &proxy,
            (),
        )
        .expect("the fault-test plugin");
        let buses = Buses::new(&created.engine.sources);
        let unit = Arc::new(Self {
            engine: created.engine,
            buses,
            latency_changes: AtomicU32::new(0),
            proxy: proxy.clone(),
            dropped_on: Arc::default(),
        });
        proxy.bind(Arc::downgrade(&unit));
        (unit, faults)
    }

    /// Activates on this thread; false when the plugin refused.
    fn up(&self) -> bool {
        self.activate_here().is_ok()
    }

    fn activate_here(&self) -> Result<(), ActivationError> {
        self.engine.activate(
            &Activation {
                sample_rate: RATE,
                min_frames: 1,
                max_frames: FRAMES,
                offline: false,
                double: false,
            },
            || Kernel::new(&self.engine, &self.buses, FRAMES, RATE, false),
            self,
        )
    }

    /// One render of output bus 0 at `time`, as a front end makes it: silence when the
    /// plugin can't run.
    fn render(&self, time: &AudioTimeStamp, list: &mut HostList) -> Result<bool, RenderError> {
        self.render_as(time, list, true)
    }

    fn render_as(
        &self,
        time: &AudioTimeStamp,
        list: &mut HostList,
        stamp_identifies_block: bool,
    ) -> Result<bool, RenderError> {
        // SAFETY: the test's own list.
        let buffers = unsafe { host_buffers(list.as_mut_ptr()) };
        let mut flags = 0;
        let mut proc = self.engine.proc.try_lock().expect("no other thread");
        let Some((processor, kernel, ())) = proc.for_render(&self.engine.fault) else {
            render_silence(&self.engine, buffers, FRAMES, 4, &mut flags);
            return Ok(false);
        };
        let supplied = kernel.check(0, buffers, FRAMES)?;
        let mut call = RenderCall {
            flags: &mut flags,
            time,
            bus: 0,
            frames: FRAMES,
            buffers,
            supplied,
            stamp_identifies_block,
        };
        kernel.render(&self.engine, processor, &mut call, &mut TestHost, self)?;
        Ok(true)
    }
}

/// A host that bypasses the plugin and supplies `0.25` on every input it is pulled for.
struct BypassingHost {
    pulled: Vec<usize>,
}

impl RenderHost for BypassingHost {
    fn transport(&mut self, _transport: &mut TransportEvent, _sample_rate: f64) {}

    fn pull_input(
        &mut self,
        index: usize,
        input: &mut InputBus<'_>,
        _flags: u32,
        _time: &AudioTimeStamp,
        frames: u32,
    ) -> bool {
        self.pulled.push(index);
        input.point_own();
        // SAFETY: the kernel's list for this bus, pointed at its own samples above.
        for buffer in unsafe { host_buffers(input.list()) } {
            assert_eq!(buffer.mDataByteSize, frames * 4);
            // SAFETY: the bus's own channel of `frames` Float32 samples.
            unsafe { std::slice::from_raw_parts_mut(buffer.mData.cast::<f32>(), frames as usize) }
                .fill(0.25);
        }
        true
    }

    fn passes_through(&self) -> bool {
        true
    }

    fn deliver_midi(&mut self, _cable: usize, _output: &MidiOutput, _time: &AudioTimeStamp) {}
}

impl Drop for TestUnit {
    fn drop(&mut self) {
        *self.dropped_on.lock() = Some(std::thread::current().id());
        self.engine.teardown();
    }
}

/// A host with no transport, no input audio and nowhere for MIDI.
struct TestHost;

impl RenderHost for TestHost {
    fn transport(&mut self, _transport: &mut TransportEvent, _sample_rate: f64) {}

    fn pull_input(
        &mut self,
        _index: usize,
        _input: &mut InputBus<'_>,
        _flags: u32,
        _time: &AudioTimeStamp,
        _frames: u32,
    ) -> bool {
        false
    }

    fn deliver_midi(&mut self, _cable: usize, _output: &MidiOutput, _time: &AudioTimeStamp) {}
}

fn all(samples: &[f32], value: f32) -> bool {
    samples.iter().all(|&sample| sample == value)
}

#[test]
fn each_midi_output_is_named_and_a_plugin_without_a_midi_2_input_hears_midi_1() {
    let (unit, _faults) =
        TestUnit::with_faults(|faults| faults.sysex_out.store(true, Ordering::Relaxed));
    assert_eq!(unit.engine.caps.midi_output_names(), ["MIDI Out"]);
    assert_eq!(
        unit.engine.caps.midi_protocol(),
        MIDIProtocolID::Protocol_1_0
    );
}

#[test]
fn a_block_is_rendered_into_the_hosts_buffers() {
    let (unit, faults) = TestUnit::new();
    assert!(unit.up());
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    assert_eq!(unit.render(&time_stamp(0.0, true), &mut list), Ok(true));
    assert!(all(&list.channel(0), MARK) && all(&list.channel(1), MARK));
    assert_eq!(faults.process_calls(), 1);
}

#[test]
fn buffers_the_host_left_out_are_pointed_at_the_units_own() {
    let (unit, _faults) = TestUnit::new();
    assert!(unit.up());
    let mut list = HostList::without_memory(2, FRAMES as usize);
    assert_eq!(unit.render(&time_stamp(0.0, true), &mut list), Ok(true));
    assert!(all(&list.channel(0), MARK) && all(&list.channel(1), MARK));
}

#[test]
fn a_panicking_processor_is_silenced_and_not_called_again_until_reactivated() {
    let (unit, faults) = TestUnit::new();
    assert!(unit.up());
    faults.panic_in_process.store(true, Ordering::Relaxed);
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    assert_eq!(
        unit.render(&time_stamp(0.0, true), &mut list),
        Err(RenderError::Panicked)
    );
    assert!(
        all(&list.channel(0), 0.0) && all(&list.channel(1), 0.0),
        "the half-written block is silenced"
    );
    let calls = faults.process_calls();

    // Later blocks: silence, without entering the processor, whether it would panic
    // again or not.
    faults.panic_in_process.store(false, Ordering::Relaxed);
    for block in 1..4 {
        let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
        let time = time_stamp(f64::from(block * FRAMES), true);
        assert_eq!(unit.render(&time, &mut list), Ok(false));
        assert!(all(&list.channel(0), 0.0));
    }
    assert_eq!(faults.process_calls(), calls);
    unit.engine.flush_idle(unit.as_ref());
    unit.engine.reset();
    assert_eq!(faults.flush_calls(), 0, "nor flushed");
    assert_eq!(faults.reset_calls(), 0, "nor reset");

    // A new activation is a new processor.
    unit.engine.deactivate();
    assert!(unit.up());
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    assert_eq!(unit.render(&time_stamp(1024.0, true), &mut list), Ok(true));
    assert!(all(&list.channel(0), MARK));
}

/// The editor's side of a panic. The instance's fault record holds the panic's text. The
/// plugin's restart request is a flag the front end's idle tick serves with the engine's
/// own restart underneath the host, and the new processor clears the record.
#[test]
fn a_panic_reaches_the_plugins_fault_record_and_the_restart_it_asks_for_clears_it() {
    let (unit, faults) = TestUnit::new();
    assert!(unit.up());
    let fault = faults.fault();
    faults.panic_in_process.store(true, Ordering::Relaxed);
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    assert_eq!(
        unit.render(&time_stamp(0.0, true), &mut list),
        Err(RenderError::Panicked)
    );
    assert!(fault.is_tripped());
    assert_eq!(
        fault.message().as_deref(),
        Some("fault test: process panicked on request")
    );
    faults.panic_in_process.store(false, Ordering::Relaxed);

    faults.request_restart();
    assert!(unit.engine.requests.restart.swap(false, Ordering::AcqRel));
    // What the AU v2 and v3 idle ticks do with it.
    unit.engine.restart(true, || unit.up(), unit.as_ref());
    assert!(!fault.is_tripped());
    assert_eq!(fault.message(), None);
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    assert_eq!(unit.render(&time_stamp(512.0, true), &mut list), Ok(true));
    assert!(all(&list.channel(0), MARK), "the new processor plays");
}

#[test]
fn a_block_the_processor_fails_is_silent_and_the_next_is_rendered() {
    let (unit, faults) = TestUnit::new();
    assert!(unit.up());
    faults.fail_process.store(true, Ordering::Relaxed);
    for block in 0..2 {
        let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
        let time = time_stamp(f64::from(block * FRAMES), true);
        assert_eq!(unit.render(&time, &mut list), Ok(true));
        assert!(
            all(&list.channel(0), 0.0) && all(&list.channel(1), 0.0),
            "what a failed block wrote isn't played"
        );
    }
    assert_eq!(faults.process_calls(), 2, "an error doesn't latch");

    faults.fail_process.store(false, Ordering::Relaxed);
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    let time = time_stamp(f64::from(2 * FRAMES), true);
    assert_eq!(unit.render(&time, &mut list), Ok(true));
    assert!(all(&list.channel(0), MARK) && all(&list.channel(1), MARK));
}

#[test]
fn a_panic_in_a_flush_or_a_reset_silences_the_renders_after_it() {
    for in_flush in [true, false] {
        let (unit, faults) = TestUnit::new();
        assert!(unit.up());
        let fault = if in_flush {
            &faults.panic_in_flush
        } else {
            &faults.panic_in_reset
        };
        fault.store(true, Ordering::Relaxed);
        unit.engine.flush_idle(unit.as_ref());
        unit.engine.reset();
        assert!(unit.engine.fault.is_tripped());
        let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
        assert_eq!(unit.render(&time_stamp(0.0, true), &mut list), Ok(false));
        assert!(all(&list.channel(0), 0.0));
        assert_eq!(faults.process_calls(), 0);
    }
}

#[test]
fn a_render_that_cannot_run_points_empty_buffers_at_zeros() {
    let (unit, faults) = TestUnit::new();
    assert!(unit.up());
    // Restarting: the kernel stands but renders stay out.
    unit.engine.lock_proc().rendering = false;
    let mut list = HostList::without_memory(2, FRAMES as usize);
    assert_eq!(unit.render(&time_stamp(0.0, true), &mut list), Ok(false));
    assert!(all(&list.channel(0), 0.0) && all(&list.channel(1), 0.0));
    assert_eq!(faults.process_calls(), 0);
}

#[test]
fn one_sample_time_is_one_block_whichever_buffers_ask_for_it() {
    let (unit, faults) = TestUnit::new();
    assert!(unit.up());
    let time = time_stamp(512.0, true);
    let mut first = HostList::with_memory(2, FRAMES as usize, 9.0);
    assert_eq!(unit.render(&time, &mut first), Ok(true));
    // The same block asked again, into other buffers and then with none: served from the
    // first render's, not rendered again.
    let mut second = HostList::with_memory(2, FRAMES as usize, 9.0);
    assert_eq!(unit.render(&time, &mut second), Ok(true));
    assert!(all(&second.channel(1), MARK));
    let mut third = HostList::without_memory(2, FRAMES as usize);
    assert_eq!(unit.render(&time, &mut third), Ok(true));
    assert!(all(&third.channel(0), MARK));
    assert_eq!(faults.process_calls(), 1);

    // A new sample time is a new block.
    assert_eq!(unit.render(&time_stamp(576.0, true), &mut first), Ok(true));
    assert_eq!(faults.process_calls(), 2);
}

#[test]
fn a_bypassed_plugin_without_a_bypass_parameter_passes_its_pulled_input_through() {
    let (unit, faults) = TestUnit::new();
    assert!(unit.up());
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    // SAFETY: the test's own list.
    let buffers = unsafe { host_buffers(list.as_mut_ptr()) };
    let mut host = BypassingHost { pulled: Vec::new() };
    let mut flags = 0;
    {
        let mut proc = unit.engine.proc.try_lock().expect("no other thread");
        let (processor, kernel, ()) = proc.for_render(&unit.engine.fault).expect("active");
        let supplied = kernel.check(0, buffers, FRAMES).expect("valid buffers");
        let mut call = RenderCall {
            flags: &mut flags,
            time: &time_stamp(0.0, true),
            bus: 0,
            frames: FRAMES,
            buffers,
            supplied,
            stamp_identifies_block: true,
        };
        kernel
            .render(&unit.engine, processor, &mut call, &mut host, unit.as_ref())
            .expect("a render");
    }
    assert_eq!(host.pulled, [0], "the one input bus, once");
    assert!(all(&list.channel(0), 0.25) && all(&list.channel(1), 0.25));
    assert_eq!(faults.process_calls(), 0, "the plugin isn't run");
}

#[test]
fn a_host_whose_stamps_identify_nothing_gets_every_render_processed() {
    let (unit, faults) = TestUnit::new();
    assert!(unit.up());
    let time = time_stamp(0.0, false);
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    assert_eq!(unit.render_as(&time, &mut list, false), Ok(true));
    assert_eq!(unit.render_as(&time, &mut list, false), Ok(true));
    assert_eq!(faults.process_calls(), 2);
}

#[test]
fn a_host_buffer_too_small_or_a_wrong_channel_count_is_refused_untouched() {
    let (unit, faults) = TestUnit::new();
    assert!(unit.up());
    let mut short = HostList::with_memory(2, FRAMES as usize / 2, 9.0);
    assert_eq!(
        unit.render(&time_stamp(0.0, true), &mut short),
        Err(RenderError::BufferTooSmall)
    );
    assert!(short.own_memory_is(9.0));
    let mut mono = HostList::with_memory(1, FRAMES as usize, 9.0);
    assert_eq!(
        unit.render(&time_stamp(0.0, true), &mut mono),
        Err(RenderError::ChannelCount)
    );
    assert!(mono.own_memory_is(9.0));
    assert_eq!(faults.process_calls(), 0);
}

#[test]
fn a_reset_that_finds_the_processor_busy_runs_with_the_next_render() {
    let (unit, faults) = TestUnit::new();
    assert!(unit.up());
    {
        // Another thread inside the processor, as a flush or a restore would be.
        let _busy = unit.engine.proc.lock();
        unit.engine.reset();
    }
    assert_eq!(faults.reset_calls(), 0, "it didn't wait");
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    assert_eq!(unit.render(&time_stamp(0.0, true), &mut list), Ok(true));
    assert_eq!(faults.reset_calls(), 1);
    assert_eq!(unit.render(&time_stamp(64.0, true), &mut list), Ok(true));
    assert_eq!(faults.reset_calls(), 1, "once");
}

#[test]
fn a_reset_of_a_free_processor_runs_at_once() {
    let (unit, faults) = TestUnit::new();
    assert!(unit.up());
    unit.engine.reset();
    assert_eq!(faults.reset_calls(), 1);
}

fn gesture_begin(param_id: u32) -> OutputEvent<'static> {
    OutputEvent::ParamGestureBegin(ParamGestureEvent { time: 0, param_id })
}

fn gesture_end(param_id: u32) -> OutputEvent<'static> {
    OutputEvent::ParamGestureEnd(ParamGestureEvent { time: 0, param_id })
}

fn param_value(param_id: u32, value: f64) -> OutputEvent<'static> {
    OutputEvent::ParamValue(nova_plugin_api::ParamValueEvent {
        time: 0,
        param_id,
        value,
        note_id: -1,
        port_index: -1,
        channel: -1,
        key: -1,
    })
}

/// The inactive plugin's editor sends `events`; an idle flush passes them on. Returns the
/// edits queued for the host since the last call.
fn idle_flush(unit: &Arc<TestUnit>, faults: &Faults, events: &[OutputEvent<'static>]) -> Vec<Edit> {
    faults.inactive_flush_out.lock().extend_from_slice(events);
    unit.engine.flush_idle(unit.as_ref());
    std::iter::from_fn(|| unit.engine.edits.pop()).collect()
}

#[test]
fn an_inactive_plugins_gesture_spans_idle_flushes_until_it_ends() {
    let (unit, faults) = TestUnit::new();
    faults.param_count.store(1, Ordering::Relaxed);
    rescan(&unit);
    // A drag in the editor over three idle flushes (or edits from an editor thread).
    let mut edits = idle_flush(&unit, &faults, &[gesture_begin(1), param_value(1, 0.25)]);
    edits.extend(idle_flush(&unit, &faults, &[param_value(1, 0.5)]));
    edits.extend(idle_flush(&unit, &faults, &[gesture_end(1)]));
    assert_eq!(
        edits,
        [Edit::Begin(1), Edit::Value(1), Edit::Value(1), Edit::End(1)]
    );
    assert_eq!(unit.engine.open_gestures.load(Ordering::Acquire), 0);
}

#[test]
fn an_idle_gesture_still_open_ends_when_the_plugin_activates() {
    let (unit, faults) = TestUnit::new();
    faults.param_count.store(1, Ordering::Relaxed);
    rescan(&unit);
    assert_eq!(
        idle_flush(&unit, &faults, &[gesture_begin(1)]),
        [Edit::Begin(1)]
    );
    assert!(unit.up());
    assert_eq!(
        unit.engine.edits.pop(),
        Some(Edit::End(1)),
        "the host isn't left in touch"
    );
    assert_eq!(unit.engine.open_gestures.load(Ordering::Acquire), 0);
}

#[test]
fn a_gesture_end_the_queue_has_no_room_for_is_owed_to_a_later_block() {
    let (unit, faults) = TestUnit::new();
    let engine = &unit.engine;
    faults.param_count.store(1, Ordering::Relaxed);
    let params = rescan(&unit);
    let mut gestures = OpenGestures::with_capacity(4);
    kernel::handle_edit(
        engine,
        &params,
        &mut gestures,
        &gesture_begin(1),
        unit.as_ref(),
    );
    assert_eq!(engine.edits.pop(), Some(Edit::Begin(1)));
    assert_eq!(engine.open_gestures.load(Ordering::Acquire), 1);

    while engine.edits.push(Edit::Value(1)) {}
    kernel::handle_edit(
        engine,
        &params,
        &mut gestures,
        &gesture_end(1),
        unit.as_ref(),
    );
    assert_eq!(engine.open_gestures.load(Ordering::Acquire), 0);
    assert_eq!(
        gestures.unfinished().collect::<Vec<_>>(),
        [1],
        "kept to be sent again, not lost"
    );

    // With room, it goes out.
    while engine.edits.pop().is_some() {}
    gestures.retry_owed_ends(|id| engine.edits.push(Edit::End(id)));
    assert_eq!(engine.edits.pop(), Some(Edit::End(1)));
    assert_eq!(gestures.unfinished().count(), 0);
}

#[test]
fn a_gesture_begin_the_queue_has_no_room_for_never_ends_in_the_host() {
    let (unit, faults) = TestUnit::new();
    let engine = &unit.engine;
    faults.param_count.store(1, Ordering::Relaxed);
    let params = rescan(&unit);
    let mut gestures = OpenGestures::with_capacity(4);
    while engine.edits.push(Edit::Value(1)) {}
    kernel::handle_edit(
        engine,
        &params,
        &mut gestures,
        &gesture_begin(1),
        unit.as_ref(),
    );
    assert_eq!(engine.open_gestures.load(Ordering::Acquire), 0);

    while engine.edits.pop().is_some() {}
    kernel::handle_edit(
        engine,
        &params,
        &mut gestures,
        &gesture_end(1),
        unit.as_ref(),
    );
    assert_eq!(
        engine.edits.pop(),
        None,
        "an end without its begin would leave the host with half a gesture"
    );
}

#[test]
fn an_activation_that_panics_leaves_the_unit_silent() {
    let (unit, faults) = TestUnit::new();
    faults.panic_in_activate.store(true, Ordering::Relaxed);
    let activated = nova_format_runtime::guard("test", false, || unit.up());
    assert!(!activated);
    faults.panic_in_activate.store(false, Ordering::Relaxed);
    // The panic unwound out of the core with the inactive processor consumed: the unit
    // stays down and silent.
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    assert_eq!(unit.render(&time_stamp(0.0, true), &mut list), Ok(false));
    assert!(all(&list.channel(0), 0.0));
}

#[test]
fn an_activation_after_one_that_panicked_gets_a_new_processor() {
    let (unit, faults) = TestUnit::new();
    faults.panic_in_activate.store(true, Ordering::Relaxed);
    assert!(!nova_format_runtime::guard("test", false, || unit.up()));
    faults.panic_in_activate.store(false, Ordering::Relaxed);
    assert!(unit.up(), "the lost inactive processor is replaced");
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    assert_eq!(unit.render(&time_stamp(0.0, true), &mut list), Ok(true));
    assert!(all(&list.channel(0), MARK));
}

#[test]
fn a_panic_in_an_inactive_flush_latches_until_the_next_activation() {
    let (unit, faults) = TestUnit::new();
    faults
        .panic_in_inactive_flush
        .store(true, Ordering::Relaxed);
    unit.engine.flush_idle(unit.as_ref());
    assert!(unit.engine.fault.is_tripped());
    assert_eq!(faults.inactive_flush_calls(), 1);
    // Not flushed again while it stays inactive, by a tick or a state save.
    unit.engine.flush_idle(unit.as_ref());
    let _ = unit.engine.save_state(unit.as_ref());
    assert_eq!(faults.inactive_flush_calls(), 1);

    assert!(unit.up());
    assert!(!unit.engine.fault.is_tripped(), "a new processor");
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    assert_eq!(unit.render(&time_stamp(0.0, true), &mut list), Ok(true));
    assert!(all(&list.channel(0), MARK));
}

/// The plugin's parameters read again into a new table, as a front end answers a rescan.
fn rescan(unit: &TestUnit) -> Arc<ParamTable> {
    let engine = &unit.engine;
    engine.replace_params(ParamTable::build(
        engine.caps.params.as_ref(),
        &engine.clumps,
    ))
}

#[test]
fn a_parameter_table_replaced_while_active_is_the_one_the_kernel_writes() {
    let (unit, faults) = TestUnit::new();
    let engine = &unit.engine;
    assert!(unit.up());
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    assert_eq!(unit.render(&time_stamp(0.0, true), &mut list), Ok(true));

    // The plugin grows a parameter and has its host rescan.
    faults.param_count.store(2, Ordering::Relaxed);
    let table = rescan(&unit);
    assert_eq!(table.get(2).map(|param| param.value()), Some(0.0));

    // The plugin edits the new parameter in a block: the host is told, and reads the
    // edited value from the table it now has.
    faults.edit_param.store(2, Ordering::Relaxed);
    assert_eq!(unit.render(&time_stamp(64.0, true), &mut list), Ok(true));
    assert_eq!(engine.edits.pop(), Some(Edit::Value(2)));
    assert_eq!(
        engine.params().get(2).map(|param| param.value()),
        Some(EDITED as f32)
    );
    assert!(Arc::ptr_eq(&table, &engine.table()));
}

#[test]
fn a_replaced_parameter_table_is_freed_once_nothing_renders() {
    let (unit, faults) = TestUnit::new();
    let engine = &unit.engine;
    assert!(unit.up());
    let first = engine.table();
    faults.param_count.store(1, Ordering::Relaxed);
    rescan(&unit);
    // A flush with no render takes the new table too.
    engine.flush_idle(unit.as_ref());
    assert!(
        Arc::strong_count(&first) > 1,
        "kept while a render may still read it"
    );
    engine.deactivate();
    assert_eq!(Arc::strong_count(&first), 1);
}

#[test]
fn the_plugins_requests_raise_flags_and_nothing_else() {
    let (unit, _faults) = TestUnit::new();
    let proxy = unit.proxy.clone();
    // As the plugin's processor makes them, from the render thread.
    nova_alloc_check::assert_no_alloc(|| {
        proxy.request_restart();
        proxy.request_process();
        proxy.request_callback();
        proxy.request_flush();
        proxy.mark_dirty();
    });
    let requests = &unit.engine.requests;
    for flag in [
        &requests.restart,
        &requests.process,
        &requests.callback,
        &requests.flush,
        &requests.mark_dirty,
    ] {
        assert!(flag.load(Ordering::Acquire));
    }
}

#[test]
fn a_request_racing_the_units_end_never_drops_the_unit() {
    for _ in 0..200 {
        let (unit, _faults) = TestUnit::new();
        let (proxy, dropped_on) = (unit.proxy.clone(), unit.dropped_on.clone());
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        // The plugin's audio thread, still asking as the host closes the unit.
        let audio = std::thread::spawn(move || {
            while !stopped.load(Ordering::Acquire) {
                proxy.request_restart();
                proxy.request_process();
                proxy.request_callback();
            }
        });
        std::thread::yield_now();
        drop(unit);
        stop.store(true, Ordering::Release);
        audio.join().unwrap();
        assert_eq!(
            *dropped_on.lock(),
            Some(std::thread::current().id()),
            "the thread that closed the unit tore the plugin down"
        );
    }
}

/// A host that fills the input it is pulled for with `0.25` and then states each buffer
/// half as long as the block.
struct ShortInputHost;

impl RenderHost for ShortInputHost {
    fn transport(&mut self, _transport: &mut TransportEvent, _sample_rate: f64) {}

    fn pull_input(
        &mut self,
        _index: usize,
        input: &mut InputBus<'_>,
        _flags: u32,
        _time: &AudioTimeStamp,
        frames: u32,
    ) -> bool {
        input.point_own();
        // SAFETY: the kernel's list for this bus, pointed at its own samples above.
        for buffer in unsafe { host_buffers(input.list()) } {
            // SAFETY: the bus's own channel of `frames` Float32 samples.
            unsafe { std::slice::from_raw_parts_mut(buffer.mData.cast::<f32>(), frames as usize) }
                .fill(0.25);
            buffer.mDataByteSize = frames * 2;
        }
        true
    }

    fn passes_through(&self) -> bool {
        true
    }

    fn deliver_midi(&mut self, _cable: usize, _output: &MidiOutput, _time: &AudioTimeStamp) {}
}

#[test]
fn an_input_the_host_pulled_too_short_is_read_as_silence() {
    let (unit, _faults) = TestUnit::new();
    assert!(unit.up());
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    // SAFETY: the test's own list.
    let buffers = unsafe { host_buffers(list.as_mut_ptr()) };
    let mut flags = 0;
    {
        let mut proc = unit.engine.proc.try_lock().expect("no other thread");
        let (processor, kernel, ()) = proc.for_render(&unit.engine.fault).expect("active");
        let supplied = kernel.check(0, buffers, FRAMES).expect("valid buffers");
        let mut call = RenderCall {
            flags: &mut flags,
            time: &time_stamp(0.0, true),
            bus: 0,
            frames: FRAMES,
            buffers,
            supplied,
            stamp_identifies_block: true,
        };
        let mut host = ShortInputHost;
        kernel
            .render(&unit.engine, processor, &mut call, &mut host, unit.as_ref())
            .expect("a render");
    }
    assert!(
        all(&list.channel(0), 0.0) && all(&list.channel(1), 0.0),
        "the input passed through is the kernel's silence, not samples past the buffer"
    );
}

#[test]
fn buffers_that_start_to_overlap_are_refused_whatever_passed_before() {
    let (unit, faults) = TestUnit::new();
    assert!(unit.up());
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    for block in 0..3 {
        let time = time_stamp(f64::from(block * FRAMES), true);
        assert_eq!(unit.render(&time, &mut list), Ok(true));
        assert!(all(&list.channel(1), MARK));
    }
    assert_eq!(faults.process_calls(), 3);

    // Both channels on one buffer: two `&mut` slices over the same samples if it ran.
    // SAFETY: the test's own list.
    let buffers = unsafe { host_buffers(list.as_mut_ptr()) };
    let separate = buffers[1].mData;
    buffers[1].mData = buffers[0].mData;
    assert_eq!(unit.render(&time_stamp(1024.0, true), &mut list), Ok(true));
    assert_eq!(faults.process_calls(), 3, "the plugin isn't run");
    assert!(all(&list.channel(0), 0.0), "and the block is silent");

    // Apart again, the plugin runs again.
    // SAFETY: as above.
    let buffers = unsafe { host_buffers(list.as_mut_ptr()) };
    buffers[1].mData = separate;
    assert_eq!(unit.render(&time_stamp(2048.0, true), &mut list), Ok(true));
    assert_eq!(faults.process_calls(), 4);
    assert!(all(&list.channel(1), MARK));
}

#[test]
fn a_render_longer_than_the_unit_was_set_up_for_is_refused() {
    let (unit, _faults) = TestUnit::new();
    assert!(unit.up());
    let mut list = HostList::with_memory(2, FRAMES as usize * 2, 9.0);
    // SAFETY: the test's own list.
    let buffers = unsafe { host_buffers(list.as_mut_ptr()) };
    let mut proc = unit.engine.proc.try_lock().expect("no other thread");
    let (_, kernel, ()) = proc.for_render(&unit.engine.fault).expect("active");
    assert_eq!(
        kernel.check(0, buffers, FRAMES + 1),
        Err(RenderError::TooManyFrames)
    );
    assert_eq!(
        kernel.check(1, buffers, FRAMES),
        Err(RenderError::NoSuchBus)
    );
}

#[test]
fn a_render_that_finds_the_event_queue_busy_still_runs() {
    let (unit, faults) = TestUnit::new();
    assert!(unit.up());
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    {
        // Another thread copying events in, as a host's parameter set does.
        let _copying = unit.engine.pending.lock();
        assert_eq!(unit.render(&time_stamp(0.0, true), &mut list), Ok(true));
    }
    assert_eq!(faults.process_calls(), 1);
    assert!(all(&list.channel(0), MARK));
}
