//! A replaced, unloaded or bypassed plugin that rings on is heard out; one without a tail
//! goes at once.

use super::*;
use crate::testing::mutant;

/// Nova Mutant's Gain (0 to 1). Build 2 reports a tail of 1000 samples.
const MUTANT_GAIN: u32 = 0;

fn last(samples: &[f32]) -> f32 {
    samples[samples.len() - 1]
}

/// Runs blocks of `level` and polls `slot` until `done`, for at most about two seconds of
/// audio; whether it was done.
fn run_until(
    slot: &mut Slot,
    processor: &mut GraphProcessor,
    level: f32,
    done: impl Fn(&Slot) -> bool,
) -> bool {
    for _ in 0..400 {
        run(processor, 1, level, 0.0, &quiet());
        slot.poll();
        if done(slot) {
            return true;
        }
    }
    false
}

#[test]
fn a_replaced_plugin_that_rings_on_is_heard_out_with_its_input_cut() {
    let dir = scratch("tails-swap");
    let (ringing, gain) = (mutant(&dir, 2), example(&dir, &GAIN));
    let mut slot = effect_slot(Isolation::InProcess, LatencyMode::Exact);
    slot.load(&resolved(&ringing), "test", StartState::Fresh)
        .unwrap();
    let (mut processor, _) = slot.activate(48_000.0, BLOCK as u32);
    run(&mut processor, 8, 0.5, 0.0, &quiet());

    slot.load(&resolved(&gain), "test", StartState::Fresh)
        .unwrap();
    assert!(slot.is_tailing(), "Mutant 2 reports a tail");
    // Its input is cut: what comes out is Gain's alone, not the two added up.
    let out = run(&mut processor, 16, 0.5, 0.0, &quiet());
    assert!((last(&out) - 0.5).abs() < 0.01, "{}", last(&out));
    // Its output went quiet past its tail: it goes.
    assert!(run_until(&mut slot, &mut processor, 0.5, |slot| !slot.is_tailing()));

    // Gain reports no tail: replaced, it goes at once.
    slot.load(&resolved(&ringing), "test", StartState::Fresh)
        .unwrap();
    assert!(!slot.is_tailing());
    // Unloaded, Mutant 2 is heard out too.
    slot.unload();
    assert!(slot.is_tailing());
    assert!(run_until(&mut slot, &mut processor, 0.5, |slot| !slot.is_tailing()));
}

#[test]
fn a_bypassed_plugin_that_rings_on_is_heard_out_before_the_chain_is_bypassed() {
    let dir = scratch("tails-bypass");
    let mut slot = effect_slot(Isolation::InProcess, LatencyMode::Exact);
    slot.load(&resolved(&mutant(&dir, 2)), "test", StartState::Fresh)
        .unwrap();
    // Silent, so the dry signal is told from the plugin's.
    slot.plugin_mut()
        .unwrap()
        .set_param(MUTANT_GAIN, 0.0)
        .unwrap();
    let (mut processor, _) = slot.activate(48_000.0, BLOCK as u32);
    let playing = run(&mut processor, 8, 0.5, 0.0, &quiet());
    assert!(last(&playing).abs() < 1e-3, "{}", last(&playing));

    slot.set_bypassed(true);
    assert!(slot.is_ringing_out());
    // The dry signal passes at full level beside what the plugin still plays.
    let ringing = run(&mut processor, 16, 0.5, 0.0, &quiet());
    assert!((last(&ringing) - 0.5).abs() < 0.01, "{}", last(&ringing));
    assert!(run_until(&mut slot, &mut processor, 0.5, |slot| !slot
        .is_ringing_out()));
    let bypassed = run(&mut processor, 16, 0.5, 0.0, &quiet());
    assert!((last(&bypassed) - 0.5).abs() < 0.01, "{}", last(&bypassed));

    // Back on: the plugin hears its input again.
    slot.set_bypassed(false);
    let back = run(&mut processor, 16, 0.5, 0.0, &quiet());
    assert!(last(&back).abs() < 0.01, "{}", last(&back));
    // Bypassed and back before the ring is over: the same.
    slot.set_bypassed(true);
    slot.set_bypassed(false);
    assert!(!slot.is_ringing_out());
    let again = run(&mut processor, 16, 0.5, 0.0, &quiet());
    assert!(last(&again).abs() < 0.01, "{}", last(&again));
}

#[test]
fn a_plugin_without_a_tail_is_bypassed_at_once_and_the_host_hears_a_default_for_none() {
    let gain = example(&scratch("tails-none"), &GAIN);
    let mut slot = effect_slot(Isolation::InProcess, LatencyMode::Exact);
    slot.load(&resolved(&gain), "test", StartState::Fresh)
        .unwrap();
    let _processor = slot.activate(48_000.0, BLOCK as u32);
    assert_eq!(slot.tail(48_000.0), 0, "Gain reports none");
    slot.set_bypassed(true);
    assert!(!slot.is_ringing_out());
}
