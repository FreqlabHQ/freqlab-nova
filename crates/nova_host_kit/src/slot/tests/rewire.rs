//! A plugin that changes its ports is wired again without being reloaded, and what its
//! note ports say now decides whether notes go in and come out.

use super::*;

#[test]
fn new_ports_rewire_the_running_chain_and_keep_the_plugin() {
    let gain = example(&scratch("rewire"), &GAIN);
    let mut slot = effect_slot(Isolation::InProcess, LatencyMode::Exact);
    slot.load(&resolved(&gain), "test", StartState::Fresh)
        .unwrap();
    slot.plugin_mut()
        .unwrap()
        .set_param(GAIN_DB, QUIET)
        .unwrap();
    let (mut processor, _) = slot.activate(48_000.0, BLOCK as u32);
    let before = *run(&mut processor, 8, 0.5, 0.0, &quiet()).last().unwrap();
    assert!(before < 0.45, "Gain turned down: {before}");

    slot.rewire();
    assert!(slot.is_rewiring());
    for _ in 0..100 {
        run(&mut processor, 1, 0.5, 0.0, &quiet());
        slot.poll();
        if !slot.is_rewiring() {
            break;
        }
    }
    assert!(!slot.is_rewiring(), "wired again once the old node left");
    let after = *run(&mut processor, 8, 0.5, 0.0, &quiet()).last().unwrap();
    assert!((after - before).abs() < 1e-4, "{before} then {after}");
    // The same instance, with its parameter where it was.
    assert_eq!(slot.plugin().unwrap().param_value(GAIN_DB), Some(QUIET));
    let log = slot.diagnostics().log;
    assert!(
        log.iter().any(|entry| entry.message.contains("rewired")),
        "{log:?}"
    );
}

#[test]
fn an_inactive_slot_takes_new_ports_at_its_next_activation() {
    let gain = example(&scratch("rewire-inactive"), &GAIN);
    let mut slot = effect_slot(Isolation::InProcess, LatencyMode::Exact);
    slot.load(&resolved(&gain), "test", StartState::Fresh)
        .unwrap();
    slot.rewire();
    assert!(!slot.is_rewiring());
    let (mut processor, _) = slot.activate(48_000.0, BLOCK as u32);
    let out = run(&mut processor, 8, 0.5, 0.0, &quiet());
    assert!(out.last().unwrap().abs() > 0.1, "plays");
}

#[test]
fn a_note_port_rescan_decides_whether_the_slot_takes_and_sends_notes() {
    let mutant = crate::testing::mutant(&scratch("rewire-notes"), 1);
    let mut slot = effect_slot(Isolation::InProcess, LatencyMode::Exact);
    slot.load(&resolved(&mutant), "test", StartState::Fresh)
        .unwrap();
    // Build 1 takes CLAP notes and sends none.
    assert!(slot.takes_notes());
    assert!(!slot.sends_events());
    let (mut processor, _) = slot.activate(48_000.0, BLOCK as u32);
    let mut rewired = |slot: &mut Slot| {
        for _ in 0..100 {
            run(&mut processor, 1, 0.5, 0.0, &quiet());
            slot.poll();
            if !slot.is_rewiring() {
                return true;
            }
        }
        false
    };

    // The running plugin swaps its note ports and asks for a rescan.
    slot.plugin_mut().unwrap().load_state(b"MN").unwrap();
    slot.poll();
    assert!(rewired(&mut slot), "wired again");
    assert!(!slot.takes_notes(), "no note input now");
    assert!(slot.sends_events(), "a note output now");
    assert!(!slot.diagnostics().midi_input);
    let profile = slot.profile().unwrap();
    assert_eq!((profile.note_inputs, profile.note_outputs), (0, 1));
    assert_eq!(profile.dialects_out, crate::dialect::CLAP);
    // And back.
    slot.plugin_mut().unwrap().load_state(b"MN").unwrap();
    slot.poll();
    assert!(rewired(&mut slot));
    assert!(slot.takes_notes());
    assert!(!slot.sends_events());
}
