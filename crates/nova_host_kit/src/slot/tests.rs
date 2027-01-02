//! The slot against Nova's own plugins: swaps, reloads, latency, crashes, hooks, MIDI.
//! `builds`: against a plugin that changes everything but its type between builds.

mod builds;
mod rewire;
mod tails;

use std::sync::Arc;
use std::time::Duration;

use nova_graph::{Event, EventBuffer, EventKind, GraphProcessor, NoteTarget};
use nova_plugin_host::PluginDescription;

use super::*;
use crate::hooks::{GateDecision, GateRequest, OutputPolicy, PeriodicSilence};
use crate::matrix::MatrixError;
use crate::plugin::{Isolation, LoadOptions};
use crate::source::Resolved;
use crate::testing::{GAIN, PROBE, SYNTH, example, helper, scratch, shapes};

const BLOCK: usize = 256;
/// Nova Gain's `gain` (params.lock). Its CLAP value runs 0..1 over its taper.
const GAIN_DB: u32 = 0x1b54_26fe;
/// A gain well below unity.
const QUIET: f64 = 0.25;
/// Nova Latency Probe's `latency_frames`.
const PROBE_LATENCY: u32 = 0x4f4c_0eb0;

fn resolved(description: &PluginDescription) -> Resolved {
    Resolved {
        description: description.clone(),
        version: description.version.clone(),
    }
}

fn effect_slot(isolation: Isolation, latency: LatencyMode) -> Slot {
    Slot::new(
        SlotConfig {
            inputs: shapes(&[2, 2]),
            outputs: shapes(&[2]),
            crossfade: Duration::from_millis(10),
            latency,
        },
        LoadOptions {
            isolation,
            helper: Ok(helper()),
            ..LoadOptions::default()
        },
    )
}

/// Runs `blocks` blocks of `main` on the main input and `side` on the sidechain; returns
/// the left output.
fn run(
    processor: &mut GraphProcessor,
    blocks: usize,
    main: f32,
    side: f32,
    events: &EventBuffer,
) -> Vec<f32> {
    let inputs = vec![
        vec![main; BLOCK],
        vec![main; BLOCK],
        vec![side; BLOCK],
        vec![side; BLOCK],
    ];
    let mut outputs = vec![vec![0.0; BLOCK]; 2];
    let mut left = Vec::new();
    for _ in 0..blocks {
        let mut out_events = EventBuffer::default();
        processor.process_block(
            BLOCK,
            &inputs,
            &mut outputs,
            (events, &mut out_events),
            None,
        );
        left.extend_from_slice(&outputs[0]);
    }
    left
}

fn quiet() -> EventBuffer {
    EventBuffer::default()
}

#[test]
fn a_swap_crossfades_while_running_and_asks_for_a_restart_for_new_latency() {
    let dir = scratch("swap");
    let gain = example(&dir, &GAIN);
    let probe = example(&dir, &PROBE);
    // A probe state with 64 samples of latency.
    let mut source = effect_slot(Isolation::InProcess, LatencyMode::Exact);
    source
        .load(&resolved(&probe), "test", StartState::Fresh)
        .unwrap();
    source
        .plugin_mut()
        .unwrap()
        .set_param(PROBE_LATENCY, 64.0)
        .unwrap();
    let probe_state = source.plugin_state();

    let mut slot = effect_slot(Isolation::InProcess, LatencyMode::Exact);
    slot.load(&resolved(&gain), "test", StartState::Fresh)
        .unwrap();
    let (mut processor, latency) = slot.activate(48_000.0, BLOCK as u32);
    assert_eq!(latency, 0);
    let before = run(&mut processor, 4, 0.5, 0.0, &quiet());
    assert!(
        (before[BLOCK * 3] - 0.5).abs() < 1e-3,
        "{}",
        before[BLOCK * 3]
    );

    slot.load(&resolved(&probe), "test", StartState::Bytes(probe_state))
        .unwrap();
    assert_eq!(slot.plugin().unwrap().name(), "Nova Latency Probe");
    let during = run(&mut processor, 8, 0.5, 0.0, &quiet());
    // The old chain fades out as the new one (64 samples late) fades in: never above the
    // input, never a hard cut to zero after the new chain's first samples arrive.
    assert!(during.iter().all(|s| s.is_finite() && *s <= 0.5 + 1e-3));
    assert!(
        (during[BLOCK * 7] - 0.5).abs() < 1e-3,
        "settled on the new plugin"
    );
    let events = slot.poll();
    assert!(
        events.contains(&SlotEvent::LatencyChanged(64)),
        "{events:?}"
    );
    // The restart the host makes: deactivate, activate.
    drop(processor);
    slot.deactivate();
    let (_processor, latency) = slot.activate(48_000.0, BLOCK as u32);
    assert_eq!(latency, 64);
    assert_eq!(slot.diagnostics().latency, 64);
}

/// The old plugin's main half goes when its node has left the audio thread, not after a
/// time: while the host's audio is paused the fade hasn't run, and dropping the half of
/// an out-of-process plugin would end the helper its node still needs.
#[test]
fn a_replaced_plugin_is_kept_until_its_node_has_faded_out_however_long_that_takes() {
    let dir = scratch("retiring");
    let gain = example(&dir, &GAIN);
    let probe = example(&dir, &PROBE);
    let mut slot = effect_slot(Isolation::InProcess, LatencyMode::Exact);
    slot.load(&resolved(&gain), "test", StartState::Fresh)
        .unwrap();
    let (mut processor, _) = slot.activate(48_000.0, BLOCK as u32);
    run(&mut processor, 2, 0.5, 0.0, &quiet());

    slot.load(&resolved(&probe), "test", StartState::Fresh)
        .unwrap();
    // No audio runs for far longer than the 10 ms crossfade.
    std::thread::sleep(Duration::from_millis(700));
    slot.poll();
    assert_eq!(slot.retiring.len(), 1, "the fade hasn't run yet");

    // The fade, the commit after it, and the removal each take a block and a poll.
    for _ in 0..4 {
        run(&mut processor, 4, 0.5, 0.0, &quiet());
        slot.poll();
    }
    assert!(slot.retiring.is_empty());

    // Without a running graph there is no node to wait for.
    drop(processor);
    slot.deactivate();
    slot.load(&resolved(&gain), "test", StartState::Fresh)
        .unwrap();
    assert_eq!(slot.retiring.len(), 1);
    slot.poll();
    assert!(slot.retiring.is_empty());
}

#[test]
fn a_fixed_latency_budget_pads_and_never_asks_for_a_restart() {
    let dir = scratch("budget");
    let gain = example(&dir, &GAIN);
    let probe = example(&dir, &PROBE);
    let mut slot = effect_slot(Isolation::InProcess, LatencyMode::Fixed { samples: 256 });
    slot.load(&resolved(&gain), "test", StartState::Fresh)
        .unwrap();
    let (mut processor, latency) = slot.activate(48_000.0, BLOCK as u32);
    assert_eq!(latency, 256);
    let out = run(&mut processor, 4, 0.5, 0.0, &quiet());
    assert_eq!(out[255], 0.0, "padded to the budget");
    // After the pad and the activation's fade-in.
    assert!((out[900] - 0.5).abs() < 1e-3, "{}", out[900]);
    slot.load(&resolved(&probe), "test", StartState::Fresh)
        .unwrap();
    run(&mut processor, 4, 0.5, 0.0, &quiet());
    assert!(
        !slot
            .poll()
            .iter()
            .any(|e| matches!(e, SlotEvent::LatencyChanged(_)))
    );
}

#[test]
fn a_reload_carries_the_state_and_a_new_identity_starts_fresh() {
    let dir = scratch("reload");
    let gain = example(&dir, &GAIN);
    let probe = example(&dir, &PROBE);
    let mut slot = effect_slot(Isolation::InProcess, LatencyMode::Exact);
    slot.options_mut().shadow_dir = Some(dir.join("shadow"));
    slot.load(&resolved(&gain), "test", StartState::Fresh)
        .unwrap();
    slot.plugin_mut()
        .unwrap()
        .set_param(GAIN_DB, QUIET)
        .unwrap();
    let default = slot.plugin().unwrap().params()[0].default;
    slot.load(&resolved(&gain), "test", StartState::Carry)
        .unwrap();
    assert_eq!(slot.plugin().unwrap().param_value(GAIN_DB), Some(QUIET));
    let log = slot.diagnostics().log;
    assert!(
        log.iter()
            .filter(|e| e.message.starts_with("loaded Nova Gain"))
            .count()
            == 2
    );
    slot.load(&resolved(&probe), "test", StartState::Carry)
        .unwrap();
    slot.load(&resolved(&gain), "test", StartState::Carry)
        .unwrap();
    assert_eq!(
        slot.plugin().unwrap().param_value(GAIN_DB),
        Some(default),
        "fresh"
    );
    // Each reload of a bundle loaded before ran from a copy of its own, and each copy
    // went with its plugin: only the running one's is left, until the slot goes too. A
    // library is never unloaded, and Windows can't delete a loaded one: there the copies
    // go with the process (`BundleCopy`).
    #[cfg(not(windows))]
    {
        let copies = || std::fs::read_dir(dir.join("shadow")).unwrap().count();
        for _ in 0..200 {
            slot.poll();
            if copies() == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(copies(), 1);
        drop(slot);
        assert_eq!(copies(), 0);
    }
}

/// The main input's left channel as an impulse at `at` (past the activation's fade-in),
/// over `blocks` blocks; the left output.
fn impulse_through(processor: &mut GraphProcessor, blocks: usize, at: usize) -> Vec<f32> {
    let mut left = Vec::new();
    let mut outputs = vec![vec![0.0; BLOCK]; 2];
    for block in 0..blocks {
        let mut inputs = vec![vec![0.0; BLOCK]; 4];
        if at / BLOCK == block {
            inputs[0][at % BLOCK] = 1.0;
        }
        let mut out_events = EventBuffer::default();
        processor.process_block(
            BLOCK,
            &inputs,
            &mut outputs,
            (&quiet(), &mut out_events),
            None,
        );
        left.extend_from_slice(&outputs[0]);
    }
    left
}

#[test]
fn a_mix_adds_the_dry_input_in_time_with_the_plugin_and_bypass_stays_dry() {
    let dir = scratch("mix");
    let probe = example(&dir, &PROBE);
    let mut slot = effect_slot(Isolation::InProcess, LatencyMode::Exact);
    slot.load(&resolved(&probe), "test", StartState::Fresh)
        .unwrap();
    slot.plugin_mut()
        .unwrap()
        .set_param(PROBE_LATENCY, 64.0)
        .unwrap();
    slot.set_mix(0.5);
    let (mut processor, latency) = slot.activate(48_000.0, BLOCK as u32);
    assert_eq!(latency, 64, "the probe is late");
    let at = 4 * BLOCK;
    let out = impulse_through(&mut processor, 8, at);
    let heard: Vec<_> = out
        .iter()
        .enumerate()
        .filter(|(_, x)| x.abs() > 1e-4)
        .map(|(i, x)| (i, (x * 1000.0).round() / 1000.0))
        .collect();
    assert_eq!(
        heard,
        [(at + latency as usize, 1.0)],
        "half dry and half wet, as one impulse: the dry half waited for the plugin"
    );
    assert_eq!(slot.mix(), 0.5);
    slot.set_mix(0.0);
    let out = impulse_through(&mut processor, 8, at);
    assert_eq!(out[at + latency as usize], 1.0, "dry alone, still in time");
    slot.set_mix(0.25);
    slot.set_bypassed(true);
    // Past the bypass crossfade.
    impulse_through(&mut processor, 8, usize::MAX);
    let out = impulse_through(&mut processor, 8, at);
    assert_eq!(
        out[at + latency as usize],
        1.0,
        "bypassed: the input whatever the mix, on time"
    );
}

#[test]
fn a_bundle_rebuilt_since_another_slot_loaded_it_loads_from_a_copy() {
    let dir = scratch("second-slot");
    let gain = example(&dir, &GAIN);
    let mut first = effect_slot(Isolation::InProcess, LatencyMode::Exact);
    first.options_mut().shadow_dir = Some(dir.join("first"));
    first
        .load(&resolved(&gain), "test", StartState::Fresh)
        .unwrap();
    let load = |name: &str| {
        let mut slot = effect_slot(Isolation::InProcess, LatencyMode::Exact);
        slot.options_mut().shadow_dir = Some(dir.join(name));
        slot.load(&resolved(&gain), "test", StartState::Fresh)
            .unwrap();
        slot
    };
    let copies = |name: &str| std::fs::read_dir(dir.join(name)).map_or(0, Iterator::count);
    let _second = load("second");
    assert_eq!(copies("first"), 0, "the first load uses the bundle itself");
    assert_eq!(
        copies("second"),
        0,
        "unchanged: the library loaded already is the same"
    );
    // A rebuild: the bundle's files are newer. Windows doesn't let a loaded library be
    // written, so there a rebuild can't replace it while it is loaded.
    #[cfg(not(windows))]
    {
        let newest = std::time::SystemTime::now() + Duration::from_secs(60);
        for file in bundle_files(&gain.path) {
            std::fs::File::options()
                .write(true)
                .open(&file)
                .unwrap()
                .set_modified(newest)
                .unwrap();
        }
        let _third = load("third");
        assert_eq!(
            copies("third"),
            1,
            "the library at its path is the old build: the new one loads from a copy"
        );
    }
}

/// Every file in a bundle (a file, or a folder of them).
#[cfg(not(windows))]
fn bundle_files(path: &std::path::Path) -> Vec<std::path::PathBuf> {
    if !path.is_dir() {
        return vec![path.to_path_buf()];
    }
    std::fs::read_dir(path)
        .unwrap()
        .flat_map(|entry| bundle_files(&entry.unwrap().path()))
        .collect()
}

#[test]
fn a_missing_plugin_is_kept_as_a_placeholder_with_its_state() {
    let dir = scratch("missing");
    let mut gone = example(&dir, &GAIN);
    gone.path = dir.join("Deleted.clap");
    let mut slot = effect_slot(Isolation::InProcess, LatencyMode::Exact);
    let error = slot
        .load(&resolved(&gone), "test", StartState::Bytes(vec![1, 2, 3]))
        .unwrap_err();
    assert!(
        matches!(&error, SlotError::Load { plugin, .. } if plugin == "Nova Gain"),
        "{error}"
    );
    assert!(error.to_string().starts_with("couldn't load Nova Gain: "));
    let placeholder = slot.placeholder().unwrap();
    assert_eq!(placeholder.state, vec![1, 2, 3]);
    assert_eq!(slot.plugin_state(), vec![1, 2, 3], "saved again unchanged");
    assert_eq!(slot.identity().unwrap().0.id, "com.freqlab.nova-gain");
    // Activating with only a placeholder passes nothing (no plugin): silence, no panic.
    let (mut processor, _) = slot.activate(48_000.0, BLOCK as u32);
    assert!(
        run(&mut processor, 1, 0.5, 0.0, &quiet())
            .iter()
            .all(|s| *s == 0.0)
    );
}

#[test]
fn an_empty_slot_passes_its_main_input_through_until_a_plugin_arrives() {
    let dir = scratch("empty");
    let gain = example(&dir, &GAIN);
    let mut slot = effect_slot(Isolation::InProcess, LatencyMode::Exact);
    let (mut processor, latency) = slot.activate(48_000.0, BLOCK as u32);
    assert_eq!(latency, 0);
    let out = run(&mut processor, 4, 0.5, 0.25, &quiet());
    assert!(
        (out[out.len() - 1] - 0.5).abs() < 1e-6,
        "main in to main out, sidechain dropped"
    );
    slot.load(&resolved(&gain), "test", StartState::Fresh)
        .unwrap();
    slot.plugin_mut()
        .unwrap()
        .set_param(GAIN_DB, QUIET)
        .unwrap();
    let out = run(&mut processor, 12, 0.5, 0.0, &quiet());
    assert!(
        out[out.len() - 1] < 0.45,
        "the dry path faded out: {}",
        out[out.len() - 1]
    );
    slot.unload();
    let out = run(&mut processor, 12, 0.5, 0.0, &quiet());
    assert!(
        (out[out.len() - 1] - 0.5).abs() < 1e-3,
        "through again once unloaded"
    );
}

#[test]
fn a_gate_refuses_and_the_running_plugin_stays() {
    let dir = scratch("gate");
    let gain = example(&dir, &GAIN);
    let probe = example(&dir, &PROBE);
    let mut slot = effect_slot(Isolation::InProcess, LatencyMode::Exact);
    slot.load(&resolved(&gain), "test", StartState::Fresh)
        .unwrap();
    slot.set_gate(Some(Arc::new(|request: &GateRequest<'_>| {
        if request.description.name.contains("Probe") {
            GateDecision::Refuse("no licence".into())
        } else {
            GateDecision::Allow
        }
    })));
    let error = slot
        .load(&resolved(&probe), "Store", StartState::Fresh)
        .unwrap_err();
    assert!(
        matches!(&error, SlotError::Refused { reason, .. } if reason.contains("no licence")),
        "{error}"
    );
    assert_eq!(slot.plugin().unwrap().name(), "Nova Gain");
    assert!(slot.placeholder().is_none());
}

/// A policy whose node takes one channel where the chain has two: wiring it fails, after
/// the plugin's node went into the graph.
struct Narrow;

impl OutputPolicy for Narrow {
    fn node(&self, _: u32, _: &PluginDescription) -> Option<Box<dyn nova_graph::Node>> {
        Some(Box::new(PeriodicSilence::new(1, 512, 256, 0)))
    }
}

/// The same contract as for a replaced plugin: its node, taken out of the graph again,
/// may still be on the audio thread, and an out-of-process plugin dropped then would end
/// the helper that node talks to.
#[test]
fn a_plugin_whose_swap_failed_is_kept_until_its_node_has_left_the_audio_thread() {
    let dir = scratch("failed-swap");
    let gain = example(&dir, &GAIN);
    let probe = example(&dir, &PROBE);
    let mut slot = effect_slot(Isolation::InProcess, LatencyMode::Exact);
    slot.load(&resolved(&gain), "test", StartState::Fresh)
        .unwrap();
    let (mut processor, _) = slot.activate(48_000.0, BLOCK as u32);
    run(&mut processor, 2, 0.5, 0.0, &quiet());

    slot.set_policy(Some(Arc::new(Narrow)));
    let error = slot
        .load(&resolved(&probe), "test", StartState::Fresh)
        .unwrap_err();
    assert!(
        matches!(error, SlotError::Start { ref plugin, error: StartError::Graph(_) } if plugin == "Nova Latency Probe"),
        "{error}"
    );
    assert_eq!(
        slot.plugin().unwrap().name(),
        "Nova Gain",
        "the old one stays"
    );
    assert_eq!(
        slot.retiring.len(),
        1,
        "the refused plugin waits for its node"
    );
    let out = run(&mut processor, 4, 0.5, 0.0, &quiet());
    assert!((out[out.len() - 1] - 0.5).abs() < 1e-3, "still sounding");
    for _ in 0..4 {
        run(&mut processor, 4, 0.5, 0.0, &quiet());
        slot.poll();
    }
    assert!(slot.retiring.is_empty());
}

struct Trial;

impl OutputPolicy for Trial {
    fn node(&self, channels: u32, _: &PluginDescription) -> Option<Box<dyn nova_graph::Node>> {
        Some(Box::new(PeriodicSilence::new(channels, 512, 256, 0)))
    }
}

#[test]
fn an_output_policy_runs_after_the_plugin() {
    let dir = scratch("policy");
    let gain = example(&dir, &GAIN);
    let mut slot = effect_slot(Isolation::InProcess, LatencyMode::Exact);
    slot.set_policy(Some(Arc::new(Trial)));
    slot.load(&resolved(&gain), "test", StartState::Fresh)
        .unwrap();
    let (mut processor, _) = slot.activate(48_000.0, BLOCK as u32);
    let out = run(&mut processor, 6, 0.5, 0.0, &quiet());
    // Past the activation's fade-in: on, then the policy's gap.
    assert!((out[1100] - 0.5).abs() < 1e-3, "{}", out[1100]);
    assert_eq!(out[1300], 0.0, "the policy's gap");
}

#[test]
fn the_sidechain_reaches_only_plugins_that_take_one() {
    let dir = scratch("sidechain");
    let gain = example(&dir, &GAIN);
    let mut slot = effect_slot(Isolation::InProcess, LatencyMode::Exact);
    slot.load(&resolved(&gain), "test", StartState::Fresh)
        .unwrap();
    let (mut processor, _) = slot.activate(48_000.0, BLOCK as u32);
    let out = run(&mut processor, 2, 0.0, 0.5, &quiet());
    assert!(
        out.iter().all(|s| *s == 0.0),
        "Gain has no sidechain: dropped"
    );
    // A user matrix sends the sidechain into the main input instead.
    let mut matrix = ChannelMatrix::zeros(4, 2).unwrap();
    matrix.set(2, 0, 1.0).unwrap();
    matrix.set(3, 1, 1.0).unwrap();
    slot.set_matrix(true, Some(matrix)).unwrap();
    let out = run(&mut processor, 3, 0.0, 0.5, &quiet());
    assert!((out[BLOCK * 2] - 0.5).abs() < 1e-3, "{}", out[BLOCK * 2]);
    assert!(matches!(
        slot.set_matrix(true, Some(ChannelMatrix::identity(2, 2).unwrap())),
        Err(SlotError::Matrix(MatrixError::Shape {
            expected: (4, 2),
            got: (2, 2)
        }))
    ));
}

#[test]
fn notes_reach_a_hosted_instrument() {
    let dir = scratch("instrument");
    let synth = example(&dir, &SYNTH);
    let mut slot = Slot::new(
        SlotConfig {
            inputs: shapes(&[]),
            outputs: shapes(&[2]),
            crossfade: Duration::from_millis(5),
            latency: LatencyMode::Exact,
        },
        LoadOptions {
            isolation: Isolation::InProcess,
            ..LoadOptions::default()
        },
    );
    slot.load(&resolved(&synth), "test", StartState::Fresh)
        .unwrap();
    let (mut processor, _) = slot.activate(48_000.0, BLOCK as u32);
    let silent = run_instrument(&mut processor, &quiet());
    assert!(silent.iter().all(|s| *s == 0.0));
    let mut notes = EventBuffer::default();
    notes.push(Event {
        time: 0,
        kind: EventKind::NoteOn {
            note: NoteTarget::key(60),
            velocity: 0.8,
        },
    });
    let played = run_instrument(&mut processor, &notes);
    let rest = run_instrument(&mut processor, &quiet());
    assert!(
        played.iter().chain(&rest).any(|s| s.abs() > 1e-3),
        "the synth played"
    );
}

#[test]
fn an_empty_slot_set_silent_passes_neither_audio_nor_notes() {
    let mut notes = EventBuffer::default();
    notes.push(Event {
        time: 0,
        kind: EventKind::NoteOn {
            note: NoteTarget::key(60),
            velocity: 0.8,
        },
    });
    let inputs = vec![vec![0.5; BLOCK]; 4];
    for through in [true, false] {
        let mut slot = effect_slot(Isolation::InProcess, LatencyMode::Exact);
        slot.set_through_when_empty(through);
        assert_eq!(slot.sends_events(), through, "before activation");
        let (mut processor, _) = slot.activate(48_000.0, BLOCK as u32);
        assert_eq!(slot.sends_events(), through);
        let mut outputs = vec![vec![0.0; BLOCK]; 2];
        let mut out_events = EventBuffer::default();
        processor.process_block(
            BLOCK,
            &inputs,
            &mut outputs,
            (&notes, &mut out_events),
            None,
        );
        assert_eq!(out_events.iter().count(), usize::from(through));
        // Past the fade the graph's first commit starts with.
        let left = run(&mut processor, 4, 0.5, 0.5, &quiet());
        let heard = if through { 0.5 } else { 0.0 };
        assert!((left[left.len() - 1] - heard).abs() < 1e-6);
        if !through {
            assert!(outputs[0].iter().chain(&left).all(|s| *s == 0.0));
        }
        slot.unload();
        assert_eq!(slot.sends_events(), through, "as it was once unloaded");
    }
}

#[test]
fn standby_leaves_an_effect_dry_and_an_instrument_silent() {
    let dir = scratch("standby");
    let gain = example(&dir, &GAIN);
    let mut effect = effect_slot(Isolation::InProcess, LatencyMode::Exact);
    effect
        .load(&resolved(&gain), "test", StartState::Fresh)
        .unwrap();
    effect
        .plugin_mut()
        .unwrap()
        .set_param(GAIN_DB, QUIET)
        .unwrap();
    let (mut processor, _) = effect.activate(48_000.0, BLOCK as u32);
    let level = |out: &[f32]| out[out.len() - 1];
    let processed = level(&run(&mut processor, 8, 0.5, 0.0, &quiet()));
    assert!(processed < 0.45, "the gain is turned down: {processed}");
    effect.set_standby(true);
    let dry = level(&run(&mut processor, 8, 0.5, 0.0, &quiet()));
    assert!((dry - 0.5).abs() < 1e-3, "dry in standby: {dry}");
    effect.set_standby(false);
    assert!((level(&run(&mut processor, 8, 0.5, 0.0, &quiet())) - processed).abs() < 1e-3);
    // The user's bypass and standby don't undo each other.
    effect.set_bypassed(true);
    effect.set_standby(true);
    effect.set_standby(false);
    let bypassed = level(&run(&mut processor, 8, 0.5, 0.0, &quiet()));
    assert!((bypassed - 0.5).abs() < 1e-3, "still bypassed: {bypassed}");

    let synth = example(&dir, &SYNTH);
    let mut instrument = Slot::new(
        SlotConfig {
            inputs: shapes(&[]),
            outputs: shapes(&[2]),
            crossfade: Duration::from_millis(5),
            latency: LatencyMode::Exact,
        },
        LoadOptions {
            isolation: Isolation::InProcess,
            ..LoadOptions::default()
        },
    );
    instrument
        .load(&resolved(&synth), "test", StartState::Fresh)
        .unwrap();
    let (mut processor, _) = instrument.activate(48_000.0, BLOCK as u32);
    instrument.set_standby(true);
    // Past the bypass crossfade.
    run_instrument(&mut processor, &quiet());
    let mut notes = EventBuffer::default();
    notes.push(Event {
        time: 0,
        kind: EventKind::NoteOn {
            note: NoteTarget::key(60),
            velocity: 0.8,
        },
    });
    let mut heard = run_instrument(&mut processor, &notes);
    for _ in 0..8 {
        heard.extend(run_instrument(&mut processor, &quiet()));
    }
    assert!(heard.iter().all(|s| *s == 0.0), "silent in standby");
}

fn run_instrument(processor: &mut GraphProcessor, events: &EventBuffer) -> Vec<f32> {
    let inputs: Vec<Vec<f32>> = Vec::new();
    let mut outputs = vec![vec![0.0; BLOCK]; 2];
    let mut out_events = EventBuffer::default();
    processor.process_block(
        BLOCK,
        &inputs,
        &mut outputs,
        (events, &mut out_events),
        None,
    );
    outputs[0].clone()
}

#[cfg(unix)]
#[test]
fn an_out_of_process_crash_is_reported_and_a_reload_recovers_its_state() {
    let dir = scratch("crash");
    let gain = example(&dir, &GAIN);
    let mut slot = effect_slot(Isolation::OutOfProcess, LatencyMode::Exact);
    slot.load(&resolved(&gain), "test", StartState::Fresh)
        .unwrap();
    slot.plugin_mut()
        .unwrap()
        .set_param(GAIN_DB, QUIET)
        .unwrap();
    let saved = slot.plugin_state();
    assert!(!saved.is_empty());
    let (mut processor, _) = slot.activate(48_000.0, BLOCK as u32);
    let level = run(&mut processor, 8, 0.5, 0.0, &quiet())[BLOCK * 7];
    assert!(level > 0.0 && level < 0.4, "{level}");
    slot.plugin_mut().unwrap().kill();
    let mut crashed = false;
    for _ in 0..100 {
        run(&mut processor, 1, 0.5, 0.0, &quiet());
        if slot
            .poll()
            .iter()
            .any(|e| matches!(e, SlotEvent::Crashed(_)))
        {
            crashed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(crashed, "the crash is reported");
    assert!(slot.crash().is_some());
    // Its state is still there to save, and a reload brings it back with it.
    assert_eq!(slot.plugin_state(), saved);
    slot.load(&resolved(&gain), "test", StartState::Carry)
        .unwrap();
    assert!(slot.crash().is_none());
    assert_eq!(slot.plugin().unwrap().param_value(GAIN_DB), Some(QUIET));
    let out = run(&mut processor, 8, 0.5, 0.0, &quiet());
    assert!(
        (out[BLOCK * 7] - level).abs() < 1e-3,
        "{} vs {level}",
        out[BLOCK * 7]
    );
}

/// Every connection into the graph's output comes out of the policy's node.
#[cfg(unix)]
fn assert_output_only_through_policy(slot: &Slot) {
    let graph = &slot.active.as_ref().expect("active").graph;
    let into_output: Vec<_> = graph
        .connections()
        .filter(|c| c.destination.node == NodeId::OUTPUT)
        .collect();
    assert!(!into_output.is_empty(), "something reaches the output");
    for connection in into_output {
        let name = &graph.node_info(connection.source.node).unwrap().name;
        assert_eq!(name, "periodic silence", "{connection:?} skips the policy");
    }
}

/// The policy's gaps are in the output: both silence and signal in the last blocks.
#[cfg(unix)]
fn has_gaps(out: &[f32]) -> bool {
    let tail = &out[out.len() - 2048..];
    let silent = tail.iter().filter(|s| **s == 0.0).count();
    let open = tail.iter().filter(|s| **s > 0.05).count();
    silent >= 200 && open >= 200
}

#[cfg(unix)]
#[test]
fn the_policy_follows_every_swap_reload_and_crash_restart() {
    let dir = scratch("policy-swaps");
    let gain = example(&dir, &GAIN);
    let probe = example(&dir, &PROBE);
    let mut slot = effect_slot(Isolation::OutOfProcess, LatencyMode::Exact);
    slot.options_mut().restarts_after_crash = 3;
    slot.set_policy(Some(Arc::new(Trial)));
    slot.load(&resolved(&gain), "test", StartState::Fresh)
        .unwrap();
    let (mut processor, _) = slot.activate(48_000.0, BLOCK as u32);
    assert_output_only_through_policy(&slot);
    assert!(has_gaps(&run(&mut processor, 12, 0.5, 0.0, &quiet())));

    slot.load(&resolved(&probe), "test", StartState::Fresh)
        .unwrap();
    assert_output_only_through_policy(&slot);
    assert!(
        has_gaps(&run(&mut processor, 12, 0.5, 0.0, &quiet())),
        "after a swap"
    );
    slot.poll();

    slot.load(&resolved(&probe), "test", StartState::Carry)
        .unwrap();
    assert_output_only_through_policy(&slot);
    assert!(
        has_gaps(&run(&mut processor, 12, 0.5, 0.0, &quiet())),
        "after a reload"
    );

    slot.plugin_mut().unwrap().kill();
    let mut restarted = false;
    for _ in 0..200 {
        run(&mut processor, 1, 0.5, 0.0, &quiet());
        slot.poll();
        if slot
            .diagnostics()
            .log
            .iter()
            .any(|e| e.message.contains("restarted"))
        {
            restarted = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(restarted, "the helper came back by itself");
    assert_output_only_through_policy(&slot);
    assert!(
        has_gaps(&run(&mut processor, 12, 0.5, 0.0, &quiet())),
        "after a crash restart"
    );
}

#[test]
fn without_a_policy_the_chain_reaches_the_output_directly() {
    let dir = scratch("no-policy");
    let gain = example(&dir, &GAIN);
    let mut slot = effect_slot(Isolation::InProcess, LatencyMode::Exact);
    slot.load(&resolved(&gain), "test", StartState::Fresh)
        .unwrap();
    let (_processor, _) = slot.activate(48_000.0, BLOCK as u32);
    let graph = &slot.active.as_ref().unwrap().graph;
    assert!(
        graph
            .connections()
            .any(|c| c.destination.node == NodeId::OUTPUT
                && graph.node_info(c.source.node).unwrap().name == "channel matrix")
    );
}

/// The policy's node is never bypassed, whatever the rack's bypass.
#[cfg(unix)]
fn assert_policy_not_bypassed(slot: &Slot) {
    let active = slot.active.as_ref().expect("active");
    let policy = active
        .chain
        .as_ref()
        .and_then(|chain| chain.policy)
        .expect("a policy node");
    assert!(!active.graph.is_bypassed(policy));
}

#[cfg(unix)]
#[test]
fn bypassing_the_rack_never_bypasses_the_policy() {
    let dir = scratch("policy-bypass");
    let gain = example(&dir, &GAIN);
    let probe = example(&dir, &PROBE);
    let mut slot = effect_slot(Isolation::OutOfProcess, LatencyMode::Exact);
    slot.set_policy(Some(Arc::new(Trial)));
    slot.load(&resolved(&gain), "test", StartState::Fresh)
        .unwrap();
    let (mut processor, _) = slot.activate(48_000.0, BLOCK as u32);
    slot.set_bypassed(true);
    let check = |slot: &Slot, processor: &mut GraphProcessor, when: &str| {
        assert_output_only_through_policy(slot);
        assert_policy_not_bypassed(slot);
        assert!(
            has_gaps(&run(processor, 12, 0.5, 0.0, &quiet())),
            "the policy runs while bypassed, {when}"
        );
    };
    check(&slot, &mut processor, "after bypassing");

    slot.load(&resolved(&probe), "test", StartState::Fresh)
        .unwrap();
    // Mid-swap: both chains are fading, each through its own policy.
    assert_output_only_through_policy(&slot);
    check(&slot, &mut processor, "after a swap");

    slot.load(&resolved(&probe), "test", StartState::Carry)
        .unwrap();
    check(&slot, &mut processor, "after a reload");

    slot.plugin_mut().unwrap().kill();
    for _ in 0..200 {
        run(&mut processor, 1, 0.5, 0.0, &quiet());
        if slot
            .poll()
            .iter()
            .any(|e| matches!(e, SlotEvent::Crashed(_)))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(slot.crash().is_some());
    check(&slot, &mut processor, "with the plugin crashed");

    slot.set_bypassed(false);
    assert_policy_not_bypassed(&slot);
}
