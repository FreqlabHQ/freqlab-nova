//! A host that does what the examples' bundles never see: refuses aux output stems, asks
//! for a chunk twice or without its size, renders while it saves, automates a bypassed
//! plug-in, sends values that aren't numbers, initialises twice, and runs a plug-in whose
//! processor or meter panics. The plug-in is the stub in this test binary, so these
//! tests need the AAX SDK but no built bundle. `timing` covers when the host's values
//! reach the plug-in; `plugin_to_host` what the plug-in tells the host.

mod plugin_to_host;
mod timing;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use nova_aax::sys::*;

use crate::fake_host::{Automation, HostConfig, Instance, Options, Plugin, STALE};
use crate::stub_plugin::{AUX_LEVELS, CONTROL, EDITOR_SIZE, ENTRY, ID};

const FRAMES: usize = 64;
/// The backend's bypass (the stub has none of its own) and the stub's one parameter.
const BYPASS: &str = nova_aax::sys::cDefaultMasterBypassID;
const LEVEL: &str = "00000001";

/// The stub described to a host that accepts `aux_stems_accepted` aux output stems, and
/// one instance of its stereo component.
fn stub(aux_stems_accepted: usize) -> (Plugin, Instance) {
    stub_in(HostConfig {
        aux_stems_accepted,
        ..HostConfig::default()
    })
}

/// The stub described to a host configured as `config`, and one instance of its stereo
/// component.
fn stub_in(config: HostConfig) -> (Plugin, Instance) {
    let plugin = Plugin::in_process(&ENTRY, config);
    // Under the plug-in's lock, so the stub's counters are this test's alone.
    CONTROL.reset();
    let instance = plugin.instantiate(ID, plugin.stereo(ID), Options::default());
    (plugin, instance)
}

fn input() -> Vec<Vec<f32>> {
    vec![vec![0.75; FRAMES], vec![-0.75; FRAMES]]
}

fn level(channel: &[f32]) -> f32 {
    assert!(
        channel.iter().all(|&sample| sample == channel[0]),
        "a channel the stub writes is constant"
    );
    channel[0]
}

fn assert_silent(outputs: &[Vec<f32>], why: &str) {
    for (index, channel) in outputs.iter().enumerate() {
        assert!(
            channel.iter().all(|&sample| sample == 0.0),
            "output channel {index} is not silent ({}) {why}",
            if channel.contains(&STALE) {
                "it was left unwritten"
            } else {
                "it holds part of a block"
            }
        );
    }
}

#[test]
fn accepted_aux_stems_get_their_ports_after_the_main_stem() {
    let (_plugin, mut instance) = stub(usize::MAX);
    assert_eq!(instance.component.aux_outputs.len(), 2);
    let outputs = instance.process(&input(), None);
    let levels: Vec<f32> = outputs.iter().map(|channel| level(channel)).collect();
    assert_eq!(
        levels,
        [
            0.75,
            -0.75,
            AUX_LEVELS[0],
            AUX_LEVELS[0],
            AUX_LEVELS[1],
            AUX_LEVELS[1]
        ]
    );
}

#[test]
fn a_refused_aux_stem_gets_no_output_channels() {
    // The host takes the first aux stem and refuses the second: its output array has the
    // main stem's two channels and that stem's two, which `process` follows with canaries.
    let (_plugin, mut instance) = stub(1);
    assert_eq!(instance.component.aux_outputs.len(), 1);
    let outputs = instance.process(&input(), None);
    let levels: Vec<f32> = outputs.iter().map(|channel| level(channel)).collect();
    assert_eq!(levels, [0.75, -0.75, AUX_LEVELS[0], AUX_LEVELS[0]]);
    // A block that isn't processed silences the same channels and no others.
    CONTROL.fail_process.store(true, Ordering::Release);
    assert_silent(&instance.process(&input(), None), "after a failed block");
}

#[test]
fn a_host_without_aux_stems_gets_the_main_stem_only() {
    let (_plugin, mut instance) = stub(0);
    assert!(instance.component.aux_outputs.is_empty());
    let outputs = instance.process(&input(), None);
    assert_eq!(outputs.len(), 2);
    assert_eq!((level(&outputs[0]), level(&outputs[1])), (0.75, -0.75));
}

#[test]
fn a_panicking_processor_is_silenced_and_never_called_again() {
    let (_plugin, mut instance) = stub(usize::MAX);
    assert_eq!(level(&instance.process(&input(), None)[0]), 0.75);
    assert_eq!(CONTROL.process_calls.load(Ordering::Acquire), 1);

    // The stub panics after it has written the main output: none of that block may
    // reach the host.
    CONTROL.panic_in_process.store(true, Ordering::Release);
    assert_silent(
        &instance.process(&input(), None),
        "in the block that panicked",
    );
    assert_eq!(CONTROL.process_calls.load(Ordering::Acquire), 2);

    for _ in 0..3 {
        assert_silent(&instance.process(&input(), None), "after the panic");
    }
    assert_eq!(
        CONTROL.process_calls.load(Ordering::Acquire),
        2,
        "the processor was called again after it panicked"
    );

    // Nor does the main thread flush parameters into it, as it does for a healthy
    // processor while nothing processes.
    instance.timer();
    instance.automate(LEVEL, 0.25);
    instance.timer();
    instance.timer();
    assert_eq!(CONTROL.flush_calls.load(Ordering::Acquire), 0);
    // The data model still answers.
    assert_eq!(instance.param_value(LEVEL), 0.25);
}

/// The editor's Reload after a panic: AAX has no host restart, so the backend deactivates
/// the processor and activates a new one at its next timer tick, which clears the fault
/// the plug-in's editor shows.
#[test]
fn a_panicked_processor_is_rebuilt_by_the_restart_the_plugin_asks_for() {
    let (_plugin, mut instance) = stub(usize::MAX);
    let (fault, lifecycle) = CONTROL.instance();
    assert_eq!(CONTROL.activations.load(Ordering::Acquire), 1);
    CONTROL.panic_in_process.store(true, Ordering::Release);
    assert_silent(
        &instance.process(&input(), None),
        "in the block that panicked",
    );
    assert!(fault.is_tripped());
    assert_eq!(
        fault.message().as_deref(),
        Some("the stub's processor panics on request")
    );

    lifecycle.request_restart();
    assert!(fault.is_tripped(), "until the timer tick restarts it");
    instance.timer();
    assert!(!fault.is_tripped());
    assert_eq!(CONTROL.activations.load(Ordering::Acquire), 2);
    assert_eq!(
        level(&instance.process(&input(), None)[0]),
        0.75,
        "the new processor plays"
    );
}

/// A latency change: the plug-in asks for a restart, and the backend's timer tick rebuilds
/// the processor and tells the host the new latency.
#[test]
fn a_latency_change_reaches_the_host_through_the_restart() {
    let (_plugin, mut instance) = stub(usize::MAX);
    let (_fault, lifecycle) = CONTROL.instance();
    assert_eq!(instance.state.lock().latency, Some(0));
    CONTROL.latency.store(64, Ordering::Release);
    lifecycle.request_restart();
    instance.timer();
    assert_eq!(instance.state.lock().latency, Some(64));
    assert_eq!(CONTROL.activations.load(Ordering::Acquire), 2);
    assert_eq!(
        level(&instance.process(&input(), None)[0]),
        0.75,
        "the new processor plays"
    );
}

#[test]
fn a_panic_outside_the_processor_silences_the_block_and_every_later_one() {
    let (_plugin, mut instance) = stub(usize::MAX);
    assert_eq!(level(&instance.process(&input(), None)[0]), 0.75);

    // The meter's value is read after the processor has written every output: the whole
    // block is in the host's buffers when the panic comes.
    CONTROL.panic_in_meter.store(true, Ordering::Release);
    assert_silent(
        &instance.process(&input(), None),
        "in the block whose meter panicked",
    );
    assert!(!CONTROL.panic_in_meter.load(Ordering::Acquire));
    let calls = CONTROL.process_calls.load(Ordering::Acquire);

    for _ in 0..3 {
        assert_silent(&instance.process(&input(), None), "after the panic");
    }
    assert_eq!(
        CONTROL.process_calls.load(Ordering::Acquire),
        calls,
        "the processor was called again after its block panicked"
    );
}

#[test]
fn a_bypassed_plugin_still_takes_the_values_the_host_sets() {
    let (_plugin, mut instance) = stub(usize::MAX);
    instance.automate(BYPASS, 1.0);
    finish_bypass_fade(&mut instance);
    let calls = CONTROL.process_calls.load(Ordering::Acquire);
    instance.automate(LEVEL, 0.25);
    instance.automate(LEVEL, 0.75);
    // The block is bypassed, and hands the processor both values on its way.
    let outputs = instance.process(&input(), None);
    assert_eq!(outputs[..2], input()[..]);
    assert_eq!(CONTROL.process_calls.load(Ordering::Acquire), calls);
    assert_eq!(CONTROL.flush_calls.load(Ordering::Acquire), 1);
    assert_eq!(CONTROL.flushed_values.load(Ordering::Acquire), 2);

    // Nothing is left queued: later blocks flush nothing, and neither does the timer.
    instance.process(&input(), None);
    instance.timer();
    instance.timer();
    assert_eq!(CONTROL.flush_calls.load(Ordering::Acquire), 1);
}

/// Blocks of [`FRAMES`] until the backend's bypass crossfade (10 ms at the fake host's
/// 48 kHz) is over.
fn finish_bypass_fade(instance: &mut Instance) {
    for _ in 0..480usize.div_ceil(FRAMES) {
        instance.process(&input(), None);
    }
}

#[test]
fn a_value_that_is_not_a_number_is_refused() {
    let (_plugin, mut instance) = stub(usize::MAX);
    instance.automate(LEVEL, 0.25);
    let host = MainThread::of(&instance);
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            host.update_level(value),
            AAX_ERROR_INVALID_ARGUMENT as AAX_Result,
            "UpdateParameterNormalizedValue({value})"
        );
        assert_eq!(
            host.update_level_relative(value),
            AAX_ERROR_INVALID_ARGUMENT as AAX_Result,
            "UpdateParameterNormalizedRelative({value})"
        );
        assert_eq!(
            host.set_level_through_the_model(value),
            AAX_ERROR_INVALID_ARGUMENT as AAX_Result,
            "SetParameterNormalizedValue({value})"
        );
    }
    assert_eq!(instance.param_value(LEVEL), 0.25);
    // Text the plug-in parses to a value that isn't a number converts to nothing.
    assert_eq!(instance.text_to_value(LEVEL, "NaN"), None);
    assert_eq!(instance.text_to_value(LEVEL, "0.5"), Some(0.5));

    // Only the one finite value reaches the processor.
    instance.timer();
    assert_eq!(CONTROL.flushed_values.load(Ordering::Acquire), 1);
}

#[test]
fn a_default_set_through_the_data_model_is_the_one_read_back() {
    let (_plugin, instance) = stub(usize::MAX);
    let host = MainThread::of(&instance);
    assert_eq!(host.level_default(), 0.5, "the plug-in's");
    assert_eq!(host.set_level_default(0.25), AAX_SUCCESS);
    assert_eq!(host.level_default(), 0.25);
    assert_eq!(host.set_level_default(4.0), AAX_SUCCESS);
    assert_eq!(host.level_default(), 1.0, "kept in range");
    assert_eq!(
        host.set_level_default(f64::NAN),
        AAX_ERROR_INVALID_ARGUMENT as AAX_Result
    );
    assert_eq!(host.level_default(), 1.0);
    assert_eq!(instance.param_value(LEVEL), 0.5, "the value stays");
}

#[test]
fn initialize_fails_when_the_host_gives_no_sample_rate() {
    let plugin = Plugin::in_process(
        &ENTRY,
        HostConfig {
            aux_stems_accepted: 0,
            ..HostConfig::default()
        },
    );
    CONTROL.reset();
    let options = Options {
        sample_rate: 0.0,
        ..Options::default()
    };
    let result = plugin.try_instantiate(ID, plugin.stereo(ID), options).err();
    assert_eq!(result, Some(AAX_ERROR_NOT_INITIALIZED));
    assert_eq!(CONTROL.live_instances.load(Ordering::Acquire), 0);
}

#[test]
fn a_second_initialize_is_refused_and_keeps_the_instance() {
    let (_plugin, mut instance) = stub(usize::MAX);
    assert_eq!(CONTROL.live_instances.load(Ordering::Acquire), 1);
    assert_eq!(
        instance.initialize_again(),
        ACF_E_UNEXPECTED as AAX_Result,
        "a second Initialize"
    );
    assert_eq!(CONTROL.live_instances.load(Ordering::Acquire), 1);
    // The instance the algorithm's context points at is still the live one.
    assert_eq!(level(&instance.process(&input(), None)[0]), 0.75);
    drop(instance);
    assert_eq!(
        CONTROL.live_instances.load(Ordering::Acquire),
        0,
        "Uninitialize destroys the one instance there was"
    );
}

#[test]
fn an_audiosuite_instance_writes_the_main_stem_only() {
    let plugin = Plugin::in_process(
        &ENTRY,
        HostConfig {
            aux_stems_accepted: usize::MAX,
            ..HostConfig::default()
        },
    );
    CONTROL.reset();
    let options = Options {
        audiosuite: true,
        ..Options::default()
    };
    let mut instance = plugin.instantiate(ID, plugin.stereo(ID), options);
    // The component is the one whose aux stems the host accepted, so this host's output
    // array has their channels; an AudioSuite host's has not. Nothing may be written to
    // them, not even silence.
    let outputs = instance.process(&input(), None);
    assert_eq!(outputs[..2], input()[..]);
    assert!(
        outputs[2..].iter().flatten().all(|&sample| sample == STALE),
        "an AudioSuite instance wrote to an aux channel"
    );
    CONTROL.fail_process.store(true, Ordering::Release);
    let outputs = instance.process(&input(), None);
    assert_silent(&outputs[..2], "after a failed block");
    assert!(outputs[2..].iter().flatten().all(|&sample| sample == STALE));
}

#[test]
fn the_view_size_is_answered_before_the_view_has_a_container() {
    let (_plugin, instance) = stub(usize::MAX);
    let gui = instance.create_gui().expect("the stub has an editor");
    // The stub's editor has a size only once it is created, and the host asks first.
    assert!(!CONTROL.editor_created.load(Ordering::Acquire));
    assert_eq!(
        gui.view_size(),
        Some((EDITOR_SIZE.width as f32, EDITOR_SIZE.height as f32))
    );
    assert!(CONTROL.editor_created.load(Ordering::Acquire));
    // The editor created for its size goes with the GUI.
    drop(gui);
    assert!(!CONTROL.editor_created.load(Ordering::Acquire));
}

/// Only with an SDK that has the GUI scale factor (2.10 and later).
#[cfg(nova_aax_gui_scaling)]
#[test]
fn the_gui_takes_the_hosts_scale_factor_and_refuses_a_nonsense_one() {
    let (_plugin, instance) = stub(usize::MAX);
    let gui = instance.create_gui().expect("the stub has an editor");
    assert_eq!(gui.update_scaling_factor(1.5), AAX_SUCCESS);
    assert_eq!(gui.update_scaling_factor(0.0), AAX_ERROR_INVALID_ARGUMENT);
    assert_eq!(
        gui.update_scaling_factor(f32::NAN),
        AAX_ERROR_INVALID_ARGUMENT
    );
}

#[test]
fn an_editor_still_open_when_the_data_model_goes_is_destroyed_with_it() {
    let (_plugin, instance) = stub(usize::MAX);
    let gui = instance.create_gui().expect("the stub has an editor");
    assert!(gui.view_size().is_some());
    assert!(CONTROL.editor_created.load(Ordering::Acquire));
    // The host tears the data model down first, the GUI after.
    drop(instance);
    assert!(
        !CONTROL.editor_created.load(Ordering::Acquire),
        "the editor went before the plug-in it belongs to"
    );
    assert_eq!(CONTROL.live_instances.load(Ordering::Acquire), 0);
    assert_eq!(
        gui.view_size(),
        None,
        "nothing is asked of a destroyed plug-in"
    );
    drop(gui);
}

#[test]
fn a_value_set_while_nothing_processes_is_flushed_at_the_next_timer_tick() {
    let (_plugin, mut instance) = stub(usize::MAX);
    instance.automate(LEVEL, 0.25);
    instance.timer();
    assert_eq!(CONTROL.flush_calls.load(Ordering::Acquire), 1);
}

#[test]
fn a_value_set_before_a_restore_reaches_the_plugin_before_it_not_after() {
    let (_plugin, mut instance) = stub(usize::MAX);
    let (id, saved) = instance.save_chunk();
    instance.automate(LEVEL, 0.25);
    assert_eq!(CONTROL.flushed_values.load(Ordering::Acquire), 0, "queued");

    assert_eq!(instance.load_chunk(id, &saved), AAX_SUCCESS);
    assert_eq!(
        CONTROL.flushed_before_restore.load(Ordering::Acquire),
        1,
        "the value was still queued when the state was restored, to land on top of it"
    );
    instance.timer();
    assert_eq!(CONTROL.flushed_values.load(Ordering::Acquire), 1);
}

#[test]
fn a_gesture_whose_end_met_a_full_edit_ring_is_still_released() {
    let (_plugin, mut instance) = stub(usize::MAX);
    let touches = |instance: &Instance| -> Vec<bool> {
        let state = instance.state.lock();
        state
            .automation
            .iter()
            .filter_map(|call| match call {
                Automation::Touch(id) if id == LEVEL => Some(true),
                Automation::Release(id) if id == LEVEL => Some(false),
                _ => None,
            })
            .collect()
    };
    // More edits than the ring to the main thread holds, with nothing draining it.
    CONTROL
        .begin_gesture_with_values
        .store(nova_format_runtime::MAX_BLOCK_EVENTS, Ordering::Release);
    instance.process(&input(), None);
    CONTROL.end_gesture.store(true, Ordering::Release);
    instance.process(&input(), None);
    instance.timer();
    assert_eq!(touches(&instance), [true], "the end did not fit");

    // The next block sends the end it owes.
    instance.process(&input(), None);
    instance.timer();
    assert_eq!(touches(&instance), [true, false]);
}

#[test]
fn a_curve_the_plugin_answers_gets_the_usual_axes() {
    let (_plugin, instance) = stub(usize::MAX);
    assert_eq!(
        instance.curve_display_range(AAX_eCurveType_EQ),
        Ok([20.0, 20_000.0, -24.0, 24.0])
    );
    assert_eq!(
        instance.curve_display_range(AAX_eCurveType_Dynamics),
        Err(AAX_ERROR_UNIMPLEMENTED),
        "the stub has no dynamics curve"
    );
}

#[test]
fn the_chunk_and_transport_properties_are_set_on_the_effect_and_its_components() {
    let (plugin, instance) = stub(usize::MAX);
    let effect = plugin.effect(ID);
    for properties in [&effect.properties, &instance.component.properties] {
        assert_eq!(
            properties.get(AAX_eProperty_RequiresChunkCallsOnMainThread),
            Some(1)
        );
        assert_eq!(
            properties.get(AAX_eProperty_ObservesTransportState),
            Some(1)
        );
        // The stub asks to be processed through silence.
        assert_eq!(
            properties.get(AAX_eProperty_Constraint_AlwaysProcess),
            Some(1)
        );
    }
    // Its latency at creation, where hosts read process-level properties.
    assert_eq!(
        instance
            .component
            .properties
            .get(AAX_eProperty_LatencyContribution),
        Some(64)
    );
}

#[test]
fn a_block_that_cannot_run_leaves_silence_not_stale_buffers() {
    let (_plugin, mut instance) = stub(usize::MAX);
    CONTROL.fail_process.store(true, Ordering::Release);
    assert_silent(
        &instance.process(&input(), None),
        "after the processor failed",
    );
    CONTROL.fail_process.store(false, Ordering::Release);

    // Longer than AAX's largest buffer: refused whole, and silenced over its whole length.
    let frames = (1usize << AAX_eAudioBufferLength_Max) + 1;
    let long = vec![vec![0.5; frames]; 2];
    let calls = CONTROL.process_calls.load(Ordering::Acquire);
    assert_silent(&instance.process(&long, None), "for an oversized block");
    assert_eq!(CONTROL.process_calls.load(Ordering::Acquire), calls);
}

#[test]
fn the_backend_bypass_passes_the_main_input_and_silences_the_aux_outputs() {
    let (_plugin, mut instance) = stub(usize::MAX);
    assert_eq!(instance.master_bypass(), BYPASS);
    instance.automate(BYPASS, 1.0);
    // The first block fades: neither the processed output nor the input alone.
    let fading = instance.process(&input(), None);
    let aux = &fading[2];
    assert!(
        aux[0] > 0.0 && aux[FRAMES - 1] < aux[0],
        "the aux outputs fade out"
    );
    finish_bypass_fade(&mut instance);
    let calls = CONTROL.process_calls.load(Ordering::Acquire);
    let outputs = instance.process(&input(), None);
    assert_eq!(outputs[..2], input()[..]);
    assert_silent(&outputs[2..], "while bypassed");
    assert_eq!(CONTROL.process_calls.load(Ordering::Acquire), calls);
    instance.automate(BYPASS, 0.0);
    finish_bypass_fade(&mut instance);
    assert_eq!(level(&instance.process(&input(), None)[2]), AUX_LEVELS[0]);
}

#[test]
fn the_backend_bypass_delays_the_input_by_the_reported_latency() {
    const LATENCY: usize = 100;
    let plugin = Plugin::in_process(
        &ENTRY,
        HostConfig {
            aux_stems_accepted: 0,
            ..HostConfig::default()
        },
    );
    CONTROL.reset();
    CONTROL.latency.store(LATENCY as u32, Ordering::Release);
    let mut instance = plugin.instantiate(ID, plugin.stereo(ID), Options::default());
    instance.automate(BYPASS, 1.0);
    finish_bypass_fade(&mut instance);
    // Two blocks of a ramp: the output is the same ramp, LATENCY samples later.
    let ramp = |block: usize| -> Vec<Vec<f32>> {
        let samples: Vec<f32> = (0..FRAMES)
            .map(|index| (1 + block * FRAMES + index) as f32)
            .collect();
        vec![samples.clone(), samples]
    };
    let mut heard = Vec::new();
    for block in 0..4 {
        heard.extend_from_slice(&instance.process(&ramp(block), None)[0]);
    }
    let input = &input()[0];
    for (index, &sample) in heard.iter().enumerate() {
        let expected = match index.checked_sub(LATENCY) {
            Some(delayed) => (1 + delayed) as f32,
            // What entered before the ramp: the constant blocks of the fade.
            None => input[0],
        };
        assert_eq!(sample, expected, "sample {index}");
    }
}

#[test]
fn get_chunk_never_writes_more_than_the_size_the_host_was_told() {
    let (_plugin, instance) = stub(usize::MAX);
    // No size was asked for yet: there is no chunk whose size the host knows.
    assert_eq!(
        instance.get_chunk(16),
        Err(AAX_ERROR_INCORRECT_CHUNK_SIZE as AAX_Result)
    );

    let size = instance.chunk_size().unwrap();
    assert_eq!(size, 16);
    assert_eq!(instance.get_chunk(size).unwrap(), [16u8; 16]);

    // The state grows. A second `GetChunk` into a chunk of the size reported still
    // writes that size: the bytes the host was told about (`get_chunk` checks the
    // canary behind them).
    CONTROL.state_len.store(4096, Ordering::Release);
    assert_eq!(instance.get_chunk(size).unwrap(), [16u8; 16]);

    // A new `GetChunkSize` reports the new state.
    let size = instance.chunk_size().unwrap();
    assert_eq!(size, 4096);
    assert_eq!(instance.get_chunk(size).unwrap().len(), 4096);
}

#[test]
fn comparing_does_not_save_the_state_again_until_something_changes_it() {
    let (_plugin, mut instance) = stub(usize::MAX);
    let (id, saved) = instance.save_chunk();
    assert_eq!(CONTROL.save_calls.load(Ordering::Acquire), 1);
    for _ in 0..5 {
        assert!(instance.compare_chunk(id, &saved));
    }
    assert_eq!(
        CONTROL.save_calls.load(Ordering::Acquire),
        1,
        "a compare poll saved the state again though nothing had changed"
    );

    // A value the host sets may change the state: the next compare saves again.
    instance.automate(LEVEL, 0.25);
    assert!(instance.compare_chunk(id, &saved));
    assert_eq!(CONTROL.save_calls.load(Ordering::Acquire), 2);
    assert!(!instance.compare_chunk(id, &[0u8; 16]));
    assert_eq!(CONTROL.save_calls.load(Ordering::Acquire), 2);

    // So may a restore.
    assert_eq!(instance.load_chunk(id, &[7u8; 32]), AAX_SUCCESS);
    assert!(instance.compare_chunk(id, &[32u8; 32]));
    assert_eq!(CONTROL.save_calls.load(Ordering::Acquire), 3);
}

#[test]
fn a_panic_in_a_data_model_call_is_answered_as_an_error() {
    let (_plugin, instance) = stub(usize::MAX);
    CONTROL.panic_in_save.store(true, Ordering::Release);
    assert_eq!(
        instance.chunk_size(),
        Err(AAX_ERROR_UNKNOWN_EXCEPTION as AAX_Result)
    );
    // The instance is still usable.
    assert_eq!(instance.chunk_size(), Ok(16));
}

#[test]
fn saving_the_state_while_blocks_run_silences_none_of_them() {
    let (_plugin, mut instance) = stub(usize::MAX);
    let (id, saved) = instance.save_chunk();
    let host = MainThread::of(&instance);
    let stop = AtomicBool::new(false);
    let rendered = AtomicU32::new(0);
    let (blocks, silent) = std::thread::scope(|scope| {
        let audio = scope.spawn(|| {
            let mut silent = 0u32;
            while !stop.load(Ordering::Acquire) {
                let outputs = instance.process(&input(), None);
                silent += u32::from(outputs[2].iter().all(|&sample| sample == 0.0));
                rendered.fetch_add(1, Ordering::AcqRel);
            }
            (rendered.load(Ordering::Acquire), silent)
        });
        // Playback is under way before the host saves: a block that starts in the very
        // moment a save finds nothing processing is another matter.
        while rendered.load(Ordering::Acquire) < 8 {
            std::thread::yield_now();
        }
        // What a host does when the user edits while it polls the compare light: a
        // value, then a compare, over and over, each needing a fresh state.
        for round in 0..200 {
            host.set_level(if round % 2 == 0 { 0.25 } else { 0.75 });
            host.compare(id, &saved);
        }
        stop.store(true, Ordering::Release);
        audio.join().unwrap()
    });
    assert_eq!(
        silent, 0,
        "{silent} of {blocks} blocks were silent because a state save held the processing state"
    );
}

/// The data model as the host's main thread calls it while its audio thread renders
/// through the same instance.
struct MainThread {
    model: *mut std::ffi::c_void,
    vtbl: &'static AAX_IACFEffectParameters_V4Vtbl,
}

// SAFETY: the pointer is the data model's, which hosts call from their main thread
// while another thread runs the algorithm; the scope in the test above ends before the
// instance goes.
unsafe impl Sync for MainThread {}

impl MainThread {
    fn of(instance: &Instance) -> Self {
        Self {
            model: instance.model(),
            vtbl: instance.vtbl(),
        }
    }

    /// A new value for the stub's parameter: it is queued for the algorithm and makes
    /// the saved state stale.
    fn set_level(&self, value: f64) {
        assert_eq!(self.update_level(value), AAX_SUCCESS);
    }

    fn update_level(&self, value: f64) -> AAX_Result {
        // SAFETY: the host's side of the contract: a live data model and a
        // NUL-terminated ID.
        unsafe {
            (self.vtbl.UpdateParameterNormalizedValue)(
                self.model,
                c"00000001".as_ptr(),
                value,
                AAX_eUpdateSource_Parameter,
            )
        }
    }

    fn update_level_relative(&self, delta: f64) -> AAX_Result {
        // SAFETY: as `update_level`.
        unsafe {
            (self.vtbl.UpdateParameterNormalizedRelative)(self.model, c"00000001".as_ptr(), delta)
        }
    }

    fn set_level_default(&self, value: f64) -> AAX_Result {
        // SAFETY: as `update_level`.
        unsafe {
            (self.vtbl.SetParameterDefaultNormalizedValue)(self.model, c"00000001".as_ptr(), value)
        }
    }

    fn level_default(&self) -> f64 {
        let mut value = -1.0;
        // SAFETY: as `update_level`, with a local out value.
        let result = unsafe {
            (self.vtbl.GetParameterDefaultNormalizedValue)(
                self.model,
                c"00000001".as_ptr(),
                &mut value,
            )
        };
        assert_eq!(result, AAX_SUCCESS);
        value
    }

    fn set_level_through_the_model(&self, value: f64) -> AAX_Result {
        // SAFETY: as `update_level`.
        unsafe { (self.vtbl.SetParameterNormalizedValue)(self.model, c"00000001".as_ptr(), value) }
    }

    fn compare(&self, id: AAX_CTypeID, data: &[u8]) {
        let mut chunk = crate::fake_host::Chunk::holding(id, data);
        let mut equal = 0;
        // SAFETY: the host's side of the contract: a live data model, a chunk holding
        // `data`, and a local out value.
        let result =
            unsafe { (self.vtbl.CompareActiveChunk)(self.model, chunk.as_mut_ptr(), &mut equal) };
        assert_eq!(result, AAX_SUCCESS);
    }
}
