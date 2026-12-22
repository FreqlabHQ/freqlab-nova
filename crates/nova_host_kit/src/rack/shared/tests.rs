use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::{Refused, Shared};
use crate::hooks::{GateDecision, GateRequest, LoadGate};
use crate::plugin::Isolation;
use crate::rack::testing::{Host, SPEC, rack};
use crate::testing::{helper, mutant, scratch};

fn activate(shared: &Shared) {
    shared
        .try_main(|main, shared| {
            let layout = shared.layout().clone();
            drop(main.activate(shared, &layout, 48_000.0, 256));
        })
        .expect("on the main thread");
    shared.active.store(true, Ordering::Release);
}

fn slot_is_active(shared: &Shared) -> bool {
    shared.with_main(|main, _| main.slot.is_active()).unwrap()
}

#[test]
fn the_main_side_says_why_it_is_refused() {
    let (shared, _, _) = rack(&SPEC, "refusals");
    assert_eq!(shared.try_main(|_, _| 7), Ok(7));
    let nested = shared.try_main(|_, shared| shared.try_main(|_, _| ()));
    assert_eq!(nested, Ok(Err(Refused::Busy)));
    let elsewhere = std::thread::scope(|scope| {
        scope
            .spawn(|| shared.try_main(|_, _| ()))
            .join()
            .expect("the thread ran")
    });
    assert_eq!(elsewhere, Err(Refused::OffMainThread));
}

#[test]
fn a_deactivation_off_the_main_thread_happens_at_the_next_callback() {
    let (shared, host, _) = rack(&SPEC, "deferred-deactivate");
    activate(&shared);
    assert!(slot_is_active(&shared));

    std::thread::scope(|scope| {
        scope.spawn(|| shared.deactivate());
    });
    assert!(!shared.active.load(Ordering::Acquire));
    assert!(slot_is_active(&shared), "the slot is the main thread's");
    assert_eq!(Host::count(&host.callbacks), 1);

    shared.on_main_thread();
    assert!(!slot_is_active(&shared));
}

#[test]
fn a_deactivation_from_inside_a_rack_call_happens_at_the_next_callback() {
    let (shared, _, _) = rack(&SPEC, "busy-deactivate");
    activate(&shared);
    shared.with_main(|_, shared| shared.deactivate()).unwrap();
    assert!(slot_is_active(&shared));
    shared.on_main_thread();
    assert!(!slot_is_active(&shared));
}

#[test]
fn an_activation_cancels_a_deactivation_still_waiting() {
    let (shared, _, _) = rack(&SPEC, "reactivated");
    activate(&shared);
    std::thread::scope(|scope| {
        scope.spawn(|| shared.deactivate());
    });
    activate(&shared);
    shared.on_main_thread();
    assert!(slot_is_active(&shared));
}

#[test]
fn an_editor_closed_off_the_main_thread_closes_at_the_next_callback() {
    let (shared, host, _) = rack(&SPEC, "deferred-close");
    let area = Some([300.0, 6.0, 24.0, 24.0]);
    shared.with_main(|main, _| main.bypass_box = area).unwrap();

    std::thread::scope(|scope| {
        scope.spawn(|| shared.close_editor());
    });
    assert_eq!(shared.with_main(|main, _| main.bypass_box), Some(area));
    assert_eq!(Host::count(&host.callbacks), 1);

    shared.on_main_thread();
    assert_eq!(shared.with_main(|main, _| main.bypass_box), Some(None));
}

/// Refuses every load once `closed`.
struct Gate(std::sync::atomic::AtomicBool);

impl LoadGate for Gate {
    fn check(&self, _request: &GateRequest<'_>) -> GateDecision {
        if self.0.load(Ordering::Acquire) {
            GateDecision::Refuse("not today".into())
        } else {
            GateDecision::Allow
        }
    }
}

#[test]
fn a_bundle_or_isolation_that_fails_to_load_changes_nothing() {
    let (shared, _, _) = rack(&SPEC, "failed-loads");
    let bundle = mutant(&scratch("failed-loads-bundle"), 1).path;
    let gate = Arc::new(Gate(true.into()));
    shared
        .with_main(|main, shared| {
            main.slot.options_mut().helper = Ok(helper());
            main.slot.set_gate(Some(gate.clone()));

            let refused = main.watch_bundle(shared, bundle.clone());
            assert!(refused.unwrap_err().contains("not today"));
            assert!(main.dev.is_none());
            assert!(!main.settings.watch);
            assert!(!main.trust.is_approved_bundle(&bundle));

            gate.0.store(false, Ordering::Release);
            main.watch_bundle(shared, bundle.clone()).expect("loads");
            assert_eq!(main.dev.as_ref().map(|dev| dev.path()), Some(&*bundle));
            assert!(main.settings.watch);
            assert!(main.trust.is_approved_bundle(&bundle));

            gate.0.store(true, Ordering::Release);
            let refused = main.set_isolation(shared, Isolation::OutOfProcess);
            assert!(refused.unwrap_err().contains("not today"));
            assert_eq!(main.settings.isolation, Isolation::InProcess);
            assert_eq!(main.slot.options_mut().isolation, Isolation::InProcess);
        })
        .unwrap();
}
