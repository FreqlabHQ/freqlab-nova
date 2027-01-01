//! The slot against Nova Mutant (`examples/mutant_plugin.rs`), whose every build changes
//! its parameters, ranges, buses, note ports and dialects, latency, tail and state format.

use nova_graph::{Event, EventBuffer, EventKind, GraphProcessor, NoteTarget};
use nova_plugin_host::{ParamInfo, PluginDescription};

use super::{BLOCK, effect_slot, quiet, resolved, run};
use crate::changes::ChangeSummary;
use crate::macros::{MacroBank, MacroFlag};
use crate::plugin::Isolation;
use crate::rematch::ParamShape;
use crate::slot::{LatencyMode, SlotError, SlotEvent, StartState, StateOutcome};
use crate::slot_graph::SlotId;
use crate::testing::{mutant, scratch};

/// The hosted plugin's buses' channel counts.
fn plugin_counts(slot: &crate::slot::Slot) -> (Vec<u32>, Vec<u32>) {
    let (inputs, outputs) = slot.plugin_buses().unwrap();
    (crate::slot::counts(inputs), crate::slot::counts(outputs))
}

const GAIN: u32 = 0;
const CUTOFF: u32 = 1;
/// "Mode" in build 1, "Character" after.
const MODE: u32 = 2;

fn builds(dir: &std::path::Path) -> [PluginDescription; 3] {
    [mutant(dir, 1), mutant(dir, 2), mutant(dir, 3)]
}

fn new_build() -> StartState {
    StartState::NewBuild { hint: None }
}

/// One block with `events` in; the events that came out.
fn run_events(processor: &mut GraphProcessor, events: &EventBuffer) -> Vec<EventKind> {
    let inputs = vec![vec![0.0; BLOCK]; 4];
    let mut outputs = vec![vec![0.0; BLOCK]; 2];
    let mut out = EventBuffer::default();
    processor.process_block(BLOCK, &inputs, &mut outputs, (events, &mut out), None);
    out.iter().map(|event| event.kind).collect()
}

fn one(kind: EventKind) -> EventBuffer {
    let mut events = EventBuffer::default();
    events.push(Event { time: 0, kind });
    events
}

fn last(samples: &[f32]) -> f32 {
    samples[samples.len() - 1]
}

#[test]
fn each_build_keeps_what_still_applies_and_the_last_good_one_comes_back() {
    let dir = scratch("mutant-builds");
    let [one_, two, three] = builds(&dir);
    let mut slot = effect_slot(Isolation::InProcess, LatencyMode::Exact);
    slot.set_build_copies(Some(dir.join("builds")));
    slot.load(&resolved(&one_), "test", StartState::Fresh)
        .unwrap();
    let plugin = slot.plugin_mut().unwrap();
    plugin.set_param(GAIN, 0.5).unwrap();
    plugin.set_param(CUTOFF, 15_000.0).unwrap();
    plugin.set_param(MODE, 2.0).unwrap();
    // The user's routing: the sidechain's left into the plugin's right too.
    let mut routing = slot.input_matrix().unwrap();
    routing.set(2, 1, 1.0).unwrap();
    slot.set_matrix(true, Some(routing)).unwrap();
    let (mut processor, latency) = slot.activate(48_000.0, BLOCK as u32);
    assert_eq!(latency, 0);
    assert!((last(&run(&mut processor, 4, 0.5, 0.0, &quiet())) - 0.25).abs() < 1e-3);
    let first = slot.profile().unwrap();

    // Build 2 refuses build 1's state: the values that still mean something carry over.
    slot.load(&resolved(&two), "test", new_build()).unwrap();
    assert_eq!(slot.state_outcome(), StateOutcome::Rebuilt { values: 3 });
    let plugin = slot.plugin().unwrap();
    assert_eq!(plugin.param_value(GAIN), Some(0.5));
    assert_eq!(plugin.param_value(CUTOFF), Some(10_000.0), "clamped");
    assert_eq!(plugin.param_value(MODE), Some(2.0), "renamed, kept");
    assert!(slot.previous_state().unwrap().starts_with(b"M1"));
    let good = slot.last_good().unwrap();
    assert!(slot.is_build_copy(&good.resolved.description.path));
    assert_eq!(plugin_counts(&slot), (vec![2, 2], vec![2, 1]));
    assert_eq!(
        slot.user_matrices().0.unwrap().gain(2, 1),
        1.0,
        "routing kept"
    );
    assert!(slot.poll().contains(&SlotEvent::LatencyChanged(64)));
    assert!((last(&run(&mut processor, 8, 0.5, 0.0, &quiet())) - 0.25).abs() < 1e-3);
    // It takes only MIDI: a note arrives as MIDI (and is echoed back out).
    let note = EventKind::NoteOn {
        note: NoteTarget::key(60),
        velocity: 1.0,
    };
    let echoed = run_events(&mut processor, &one(note));
    let as_midi = EventKind::Midi {
        port: 0,
        data: [0x90, 60, 127],
    };
    assert!(echoed.contains(&as_midi), "{echoed:?}");

    let summary =
        ChangeSummary::between(&first, &slot.profile().unwrap(), None, slot.state_outcome());
    assert_eq!(summary.added, ["Drive", "Width"]);
    assert_eq!(summary.removed, ["Mix"]);
    assert_eq!(
        (
            summary.renamed[0].from.as_str(),
            summary.renamed[0].to.as_str()
        ),
        ("Mode", "Character")
    );
    assert_eq!(summary.ranges[0].name, "Cutoff");
    assert_eq!(summary.buses.as_ref().unwrap().to, [vec![2, 2], vec![2, 1]]);
    assert_eq!(summary.notes.as_ref().unwrap().to.dialects_in, ["midi"]);
    assert_eq!(summary.notes.as_ref().unwrap().to.outputs, 1);
    assert_eq!(summary.latency.as_ref().unwrap().to, Some(64));
    assert_eq!(summary.tail.as_ref().unwrap().to, Some(1000));

    // Build 3 reads build 2's state; mono now, so the right-input edit no longer applies.
    slot.load(&resolved(&three), "test", new_build()).unwrap();
    assert_eq!(slot.state_outcome(), StateOutcome::Restored);
    assert_eq!(slot.plugin().unwrap().param_value(CUTOFF), Some(10_000.0));
    assert_eq!(plugin_counts(&slot), (vec![1], vec![1]));
    assert!(slot.user_matrices().0.is_none());
    run(&mut processor, 8, 0.5, 0.0, &quiet());
    // CLAP notes and MIDI 2.0: MIDI 1.0 arrives as MIDI 2.0.
    let echoed = run_events(
        &mut processor,
        &one(EventKind::Midi {
            port: 0,
            data: [0x90, 62, 100],
        }),
    );
    assert!(
        echoed
            .iter()
            .any(|e| matches!(e, EventKind::Midi2 { data, .. } if data[0] >> 28 == 4)),
        "{echoed:?}"
    );

    // One click back to build 2, with the state it had.
    slot.roll_back().unwrap();
    assert_eq!(plugin_counts(&slot).0, [2, 2]);
    assert_eq!(slot.plugin().unwrap().param_value(CUTOFF), Some(10_000.0));
    assert!(slot.last_good().is_none());
    assert!(
        matches!(slot.roll_back(), Err(SlotError::NoEarlierBuild)),
        "nothing further back"
    );
    // The copies the slot made go with it, the running build's (it was unloaded first)
    // among them.
    drop(processor);
    drop(slot);
    // A library is never unloaded, and Windows can't delete a loaded one: there the
    // copies go with the process (`BundleCopy`).
    #[cfg(not(windows))]
    assert_eq!(std::fs::read_dir(dir.join("builds")).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn a_crashed_build_is_never_the_one_to_roll_back_to() {
    let dir = scratch("mutant-crash");
    let [one_, two, three] = builds(&dir);
    let mut slot = effect_slot(Isolation::OutOfProcess, LatencyMode::Exact);
    slot.load(&resolved(&one_), "test", StartState::Fresh)
        .unwrap();
    slot.load(&resolved(&two), "test", new_build()).unwrap();
    assert_eq!(slot.last_good().unwrap().resolved.version, one_.version);
    assert!(matches!(slot.state_outcome(), StateOutcome::Rebuilt { .. }));
    slot.plugin_mut().unwrap().kill();
    let started = std::time::Instant::now();
    while slot.crash().is_none() && started.elapsed().as_secs() < 10 {
        slot.poll();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(slot.crash().is_some());
    // Build 3 replaces the crashed build 2: build 1 stays the one to go back to.
    slot.load(&resolved(&three), "test", new_build()).unwrap();
    assert_eq!(
        slot.last_good().unwrap().resolved.description.path,
        one_.path
    );
}

fn params_of(description: &PluginDescription) -> Vec<ParamInfo> {
    let mut slot = effect_slot(Isolation::InProcess, LatencyMode::Exact);
    slot.load(&resolved(description), "test", StartState::Fresh)
        .unwrap();
    slot.plugin().unwrap().params()
}

#[test]
fn macros_follow_every_build_without_moving_automation() {
    let dir = scratch("mutant-macros");
    let [one_, two, three] = builds(&dir).map(|build| params_of(&build));
    let shapes = |params: &[ParamInfo]| params.iter().map(ParamShape::of).collect::<Vec<_>>();
    let mut bank = MacroBank::new(&[11, 12, 13, 14, 15, 16]);
    bank.auto_map(SlotId::FIRST, &one_, |_| None);
    // Cutoff at 15 kHz: build 2 only goes to 10 kHz.
    let cutoff = one_.iter().find(|p| p.id == CUTOFF).unwrap();
    bank.map(1, SlotId::FIRST, cutoff, Some(15_000.0));

    let report = bank.rebind(SlotId::FIRST, &two, None);
    assert_eq!((report.kept, report.renamed, report.missing), (2, 1, 1));
    assert_eq!(
        bank.adopt_new(SlotId::FIRST, &two, &shapes(&one_), None, |_| None),
        [4, 5]
    );
    let names: Vec<String> = (0..6).map(|i| bank.name(i)).collect();
    assert_eq!(
        names,
        [
            "1: Gain",
            "2: Cutoff",
            "3: Character",
            "Macro 4",
            "5: Drive",
            "6: Width"
        ]
    );
    assert!(matches!(
        bank.flagged().next(),
        Some((1, MacroFlag::Clamped { .. }))
    ));

    // Mix comes back under a new ID, to the macro it always had.
    bank.rebind(SlotId::FIRST, &three, None);
    assert!(
        bank.adopt_new(SlotId::FIRST, &three, &shapes(&two), None, |_| None)
            .is_empty()
    );
    assert_eq!(bank.name(3), "4: Mix");
    assert_eq!(bank.set_value(3, 1.0), Some((SlotId::FIRST, 30, 1.0)));
}
