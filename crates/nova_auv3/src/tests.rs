//! The unit driven through the calls its `AUAudioUnit` makes, over the fault-test plugin.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova_au_common::testing::{HostList, fault_entry, time_stamp};
use nova_format_runtime::testing::{Faults, MARK};

use crate::render::HostBlocks;
use crate::sys::*;
use crate::unit::Unit;

mod parity;

const FRAMES: u32 = 64;

fn allocated() -> (Arc<Unit>, Arc<Faults>) {
    let (entry, faults, description) = fault_entry();
    let unit = Unit::create(entry, 0, description).expect("the fault-test plugin");
    assert_eq!(unit.allocate(FRAMES, HostBlocks::default()), NO_ERR);
    (unit, faults)
}

fn render(unit: &Unit, sample_time: f64, valid: bool, list: &mut HostList) -> (OSStatus, u32) {
    let mut flags = 0;
    // SAFETY: the test's own list, alive for the call; no events and no pull block.
    let status = unsafe {
        unit.render(
            &mut flags,
            &time_stamp(sample_time, valid),
            FRAMES,
            0,
            list.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null_mut(),
        )
    };
    (status, flags)
}

fn all(samples: &[f32], value: f32) -> bool {
    samples.iter().all(|&sample| sample == value)
}

#[test]
fn a_panic_in_process_fails_that_render_silently_and_later_ones_stay_silent() {
    let (unit, faults) = allocated();
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    assert_eq!(render(&unit, 0.0, true, &mut list).0, NO_ERR);
    assert!(all(&list.channel(0), MARK));

    faults.panic_in_process.store(true, Ordering::Relaxed);
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    let (status, flags) = render(&unit, 64.0, true, &mut list);
    assert_ne!(status, NO_ERR, "the host is told the render failed");
    assert!(all(&list.channel(0), 0.0) && all(&list.channel(1), 0.0));
    assert_ne!(flags & (1 << 4), 0, "and that its output is silence");

    let calls = faults.process_calls();
    faults.panic_in_process.store(false, Ordering::Relaxed);
    // With the host's buffers, and with none (the unit lends zeros).
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    assert_eq!(render(&unit, 128.0, true, &mut list).0, NO_ERR);
    assert!(all(&list.channel(0), 0.0));
    let mut list = HostList::without_memory(2, FRAMES as usize);
    assert_eq!(render(&unit, 192.0, true, &mut list).0, NO_ERR);
    assert!(all(&list.channel(1), 0.0));
    assert_eq!(faults.process_calls(), calls, "the processor isn't entered");

    // Allocating again activates a new processor.
    unit.deallocate();
    assert_eq!(unit.allocate(FRAMES, HostBlocks::default()), NO_ERR);
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    assert_eq!(render(&unit, 256.0, true, &mut list).0, NO_ERR);
    assert!(all(&list.channel(0), MARK));
    unit.close();
}

#[test]
fn one_sample_time_is_processed_once_unless_the_stamp_has_none() {
    let (unit, faults) = allocated();
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    assert_eq!(render(&unit, 512.0, true, &mut list).0, NO_ERR);
    assert_eq!(render(&unit, 512.0, true, &mut list).0, NO_ERR);
    assert_eq!(faults.process_calls(), 1, "the same block, asked twice");
    assert!(all(&list.channel(0), MARK));

    // Stamps without a sample time can't say so: every render is a block.
    assert_eq!(render(&unit, 0.0, false, &mut list).0, NO_ERR);
    assert_eq!(render(&unit, 0.0, false, &mut list).0, NO_ERR);
    assert_eq!(faults.process_calls(), 3);
    unit.close();
}

#[test]
fn a_host_buffer_smaller_than_the_render_is_refused_untouched() {
    let (unit, faults) = allocated();
    let mut short = HostList::with_memory(2, FRAMES as usize / 2, 9.0);
    assert_eq!(render(&unit, 0.0, true, &mut short).0, PARAM_ERR);
    assert!(short.own_memory_is(9.0));
    assert_eq!(faults.process_calls(), 0);
    unit.close();
}

#[test]
fn an_allocation_for_no_frames_or_an_absurd_count_is_refused() {
    let (entry, _faults, description) = fault_entry();
    let unit = Unit::create(entry, 0, description).expect("the fault-test plugin");
    for frames in [0, u32::MAX] {
        assert_eq!(
            unit.allocate(frames, HostBlocks::default()),
            kAudioUnitErr_InvalidPropertyValue
        );
        assert!(!unit.allocated.load(Ordering::Acquire));
    }
    unit.close();
}

/// A unit whose plugin has one parameter (ID 1), with render resources allocated.
fn allocated_with_a_parameter() -> (Arc<Unit>, Arc<Faults>) {
    let (entry, faults, description) = fault_entry();
    faults.param_count.store(1, Ordering::Relaxed);
    let unit = Unit::create(entry, 0, description).expect("the fault-test plugin");
    assert_eq!(unit.allocate(FRAMES, HostBlocks::default()), NO_ERR);
    (unit, faults)
}

/// A render event that sets parameter 1 at the start of the block at `sample_time`.
fn parameter_event(sample_time: f64, value: f32) -> ParameterEvent {
    ParameterEvent {
        next: std::ptr::null(),
        event_sample_time: sample_time as i64,
        event_type: AURenderEventType::Parameter,
        reserved: [0; 3],
        ramp_duration_sample_frames: 0,
        parameter_address: 1,
        value,
    }
}

fn render_with(unit: &Unit, sample_time: f64, event: &ParameterEvent) -> OSStatus {
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    let mut flags = 0;
    // SAFETY: the test's own list and its one event, alive for the call; no pull block.
    unsafe {
        unit.render(
            &mut flags,
            &time_stamp(sample_time, true),
            FRAMES,
            0,
            list.as_mut_ptr(),
            std::ptr::from_ref(event).cast(),
            std::ptr::null_mut(),
        )
    }
}

#[test]
fn a_renders_events_reach_the_plugin_in_that_block_when_the_queue_is_busy() {
    let (unit, faults) = allocated_with_a_parameter();
    {
        // Another thread copying events in, as a parameter set through the tree does.
        let _copying = unit.engine.pending.lock();
        assert_eq!(render_with(&unit, 0.0, &parameter_event(0.0, 0.5)), NO_ERR);
    }
    assert_eq!(
        faults.process_calls(),
        1,
        "the render didn't wait for the queue"
    );
    assert_eq!(faults.values_received(), 1, "and its event arrived with it");
    assert_eq!(
        render_with(&unit, 64.0, &parameter_event(64.0, 0.25)),
        NO_ERR
    );
    assert_eq!(faults.values_received(), 2, "once each");
    unit.close();
}

#[test]
fn events_of_a_render_that_cannot_run_the_plugin_wait_for_one_that_can() {
    let (unit, faults) = allocated_with_a_parameter();
    // Restarting: the kernel stands but renders stay out.
    unit.engine.lock_proc().rendering = false;
    assert_eq!(render_with(&unit, 0.0, &parameter_event(0.0, 0.5)), NO_ERR);
    assert_eq!(faults.process_calls(), 0);
    assert_eq!(
        unit.engine.params().get(1).map(|param| param.value()),
        Some(0.5),
        "the host reads the value it set at once"
    );
    unit.engine.lock_proc().rendering = true;
    assert_eq!(
        render_with(&unit, 64.0, &parameter_event(64.0, 0.25)),
        NO_ERR
    );
    assert_eq!(
        faults.values_received(),
        2,
        "the held event and the new one"
    );
    unit.close();
}

#[test]
fn a_value_set_through_the_tree_waits_for_the_tick_to_reach_an_inactive_plugin() {
    let (entry, faults, description) = fault_entry();
    faults.param_count.store(1, Ordering::Relaxed);
    let unit = Unit::create(entry, 0, description).expect("the fault-test plugin");
    // The host's thread: the plugin isn't entered from it.
    unit.host_set_param(1, 0.5);
    assert_eq!(
        unit.engine.params().get(1).map(|param| param.value()),
        Some(0.5),
        "the host reads the value it set at once"
    );
    assert_eq!(faults.inactive_flush_calls(), 0);
    // The tick: nothing is allocated, so the flush doesn't wait for a render.
    assert!(unit.engine.flush_due(false));
    unit.engine.flush_idle(unit.as_ref());
    assert_eq!(faults.inactive_flush_calls(), 1);
    unit.close();
}

#[test]
fn closing_a_unit_does_not_wait_for_a_main_thread_that_never_closes_its_editor() {
    use nova_format_runtime::testing::EditorCall;

    let (entry, faults, description) = fault_entry();
    faults.has_editor.store(true, Ordering::Relaxed);
    let unit = Unit::create(entry, 0, description).expect("the fault-test plugin");
    // An editor the host opened and never closed. The test harness's main thread runs no
    // run loop, as a host's doesn't while it waits for the thread releasing the unit.
    unit.editor_open.store(true, Ordering::Release);
    unit.close();
    assert!(!unit.editor_open.load(Ordering::Acquire));
    assert_eq!(faults.editor.calls(), [EditorCall::Destroy]);
}
