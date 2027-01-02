use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova_plugin_api::OutputEvent;
use nova_plugin_host::ParamInfo;

use super::{Refused, Shared};
use crate::hooks::{GateDecision, GateRequest, LoadGate};
use crate::plugin::Isolation;
use crate::rack::automation::{AutomationSender, MacroEdit};
use crate::rack::testing::{Host, MACROS, SPEC, rack};
use crate::slot::SlotEvent;
use crate::slot_graph::SlotId;
use crate::testing::{helper, mutant, scratch};

/// The rack's first slot, the one it starts with.
const FIRST: SlotId = SlotId::FIRST;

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
    shared
        .with_main(|main, _| main.slot().unwrap().is_active())
        .unwrap()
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
            main.slot_mut().unwrap().options_mut().helper = Ok(helper());
            main.slot_mut().unwrap().set_gate(Some(gate.clone()));

            let refused = main.watch_bundle(shared, FIRST, bundle.clone());
            assert!(refused.unwrap_err().contains("not today"));
            assert!(main.slots[&FIRST].dev.is_none());
            assert!(!main.slots[&FIRST].settings.watch);
            assert!(!main.trust.is_approved_bundle(&bundle));

            gate.0.store(false, Ordering::Release);
            main.watch_bundle(shared, FIRST, bundle.clone())
                .expect("loads");
            assert_eq!(
                main.slots[&FIRST].dev.as_ref().map(|dev| dev.path()),
                Some(&*bundle)
            );
            assert!(main.slots[&FIRST].settings.watch);
            assert!(main.trust.is_approved_bundle(&bundle));

            gate.0.store(true, Ordering::Release);
            let refused = main.set_isolation(shared, FIRST, Isolation::OutOfProcess);
            assert!(refused.unwrap_err().contains("not today"));
            assert_eq!(main.slots[&FIRST].settings.isolation, Isolation::InProcess);
            assert_eq!(
                main.slot().unwrap().options().isolation,
                Isolation::InProcess
            );
        })
        .unwrap();
}

/// What the rack's status says is loading.
fn loading(shared: &Shared) -> serde_json::Value {
    shared
        .with_main(|main, _| main.loading_status(FIRST))
        .unwrap()
}

/// Runs main-thread callbacks until nothing is loading.
fn settle(shared: &Shared) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !loading(shared).is_null() {
        assert!(
            std::time::Instant::now() < deadline,
            "the load never finished"
        );
        shared.on_main_thread();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn a_pick_shows_it_loads_and_out_of_process_loads_in_the_background() {
    use crate::plugin::EditorState;
    use crate::source::PluginSource;

    let (shared, _, _) = rack(&SPEC, "background-pick");
    let bundle = mutant(&scratch("background-pick-bundle"), 1).path;
    let (identifier, source) = shared
        .with_main(|main, shared| {
            main.slot_mut().unwrap().options_mut().helper = Ok(helper());
            main.watch_bundle(shared, FIRST, bundle.clone())
                .expect("loads");
            let (description, _) = main.slot().unwrap().identity().expect("loaded");
            let dev = main.slots[&FIRST].dev.as_ref().expect("watched");
            (description.identifier(), dev.name().to_owned())
        })
        .unwrap();
    let pick = |shared: &Shared| {
        shared
            .with_main(|main, shared| {
                main.pick(
                    shared,
                    FIRST,
                    super::Wanted::plugin(&identifier, Some(&source)),
                )
            })
            .unwrap()
    };
    let isolation = |shared: &Shared| {
        shared
            .with_main(|main, _| {
                main.slot()
                    .unwrap()
                    .plugin()
                    .map(|plugin| plugin.isolation())
            })
            .unwrap()
    };

    // In process the pick waits for the editor to draw that it loads, then loads.
    pick(&shared).expect("queued");
    assert_eq!(loading(&shared)["background"], false);
    settle(&shared);
    assert_eq!(isolation(&shared), Some(Isolation::InProcess));

    // Out of process it loads in the background; given up, the plugin in process stays.
    shared
        .with_main(|main, _| {
            if let Some(slot) = main.slots.get_mut(&FIRST) {
                slot.settings.isolation = Isolation::OutOfProcess;
            }
        })
        .unwrap();
    pick(&shared).expect("started");
    let status = loading(&shared);
    assert_eq!(status["background"], true, "{status}");
    assert!(status["name"].is_string(), "{status}");
    assert_eq!(
        isolation(&shared),
        Some(Isolation::InProcess),
        "still playing"
    );
    assert_eq!(
        shared.with_main(|main, shared| main.cancel_load(shared, FIRST)),
        Some(true)
    );
    assert!(loading(&shared).is_null());
    assert_eq!(isolation(&shared), Some(Isolation::InProcess));

    // Left to finish, it is swapped in at a later callback.
    pick(&shared).expect("started");
    settle(&shared);
    assert_eq!(isolation(&shared), Some(Isolation::OutOfProcess));
    shared
        .with_main(|main, _| {
            assert_eq!(main.slots[&FIRST].error, None);
            let plugin = main.slot().unwrap().plugin().expect("loaded");
            assert_eq!(plugin.editor_state(), EditorState::Closed);
        })
        .unwrap();
}

#[test]
fn a_hosting_policy_decides_where_plugins_run_and_windows_show() {
    use crate::hooks::FixedHosting;
    use crate::plugin::EditorWindow;

    let (shared, _, _) = rack(&SPEC, "hosting-policy");
    let bundle = mutant(&scratch("hosting-policy-bundle"), 1).path;
    shared
        .with_main(|main, shared| {
            main.slot_mut().unwrap().options_mut().helper = Ok(helper());
            // Out of process for every plugin, attached windows: neither is offered.
            main.hosting = Some(Arc::new(FixedHosting {
                isolation: Some(Isolation::OutOfProcess),
                editor_window: Some(EditorWindow::Attached),
            }));
            assert!(main.isolation_is_a_choice(FIRST), "nothing hosted yet");
            main.watch_bundle(shared, FIRST, bundle.clone())
                .expect("loads");
            let plugin = main.slot().unwrap().plugin().expect("loaded");
            assert_eq!(
                plugin.isolation(),
                Isolation::OutOfProcess,
                "despite the spec"
            );
            assert!(!main.isolation_is_a_choice(FIRST));
            let refused = main.set_isolation(shared, FIRST, Isolation::InProcess);
            assert!(
                refused
                    .unwrap_err()
                    .contains("decides where this plugin runs")
            );
            assert!(!main.editor_window_is_a_choice());
            assert!(
                main.set_editor_window(shared, EditorWindow::Separate)
                    .is_err()
            );
            // A session's choice gives way to the policy's.
            main.show_editor_window(shared, EditorWindow::Separate);
            assert_eq!(main.settings.editor_window, EditorWindow::Attached);

            // Per plugin: this one is left to the user, who keeps it in process.
            main.hosting = Some(Arc::new(|_: &nova_plugin_host::PluginDescription| None));
            assert!(main.isolation_is_a_choice(FIRST));
            assert!(main.editor_window_is_a_choice());
            main.set_isolation(shared, FIRST, Isolation::InProcess)
                .expect("the user's choice");
            let plugin = main.slot().unwrap().plugin().expect("reloaded");
            assert_eq!(plugin.isolation(), Isolation::InProcess);
        })
        .unwrap();
}

#[test]
fn a_roll_back_runs_where_the_hosting_policy_says() {
    use crate::hooks::FixedHosting;

    let (shared, _, _) = rack(&SPEC, "policy-rollback");
    let dir = scratch("policy-rollback-bundle");
    let first = mutant(&dir, 1).path;
    let second = mutant(&dir, 2).path;
    shared
        .with_main(|main, shared| {
            main.slot_mut().unwrap().options_mut().helper = Ok(helper());
            main.watch_bundle(shared, FIRST, first)
                .expect("build 1 loads");
            main.watch_bundle(shared, FIRST, second)
                .expect("build 2 loads");
            assert!(
                main.slot().unwrap().last_good().is_some(),
                "build 1 to roll back to"
            );
            assert_eq!(
                main.slot()
                    .unwrap()
                    .plugin()
                    .map(|plugin| plugin.isolation()),
                Some(Isolation::InProcess)
            );
            main.hosting = Some(Arc::new(FixedHosting {
                isolation: Some(Isolation::OutOfProcess),
                editor_window: None,
            }));
            main.roll_back(shared, FIRST).expect("rolled back");
            assert_eq!(
                main.slot()
                    .unwrap()
                    .plugin()
                    .map(|plugin| plugin.isolation()),
                Some(Isolation::OutOfProcess),
                "the policy, not the setting the slot had"
            );
        })
        .unwrap();
}

#[test]
fn a_placeholder_runs_in_process_only_as_the_plugin_scanned_at_its_path() {
    use crate::slot::Placeholder;

    let (shared, _, _) = rack(&SPEC, "claimed-placeholder");
    let scanned = mutant(&scratch("claimed-placeholder-bundle"), 1);
    let placeholder = |description: nova_plugin_host::PluginDescription| Placeholder {
        description,
        version: "1".into(),
        state: Vec::new(),
        reason: "missing".into(),
    };
    shared
        .with_main(|main, shared| {
            main.slot_mut().unwrap().options_mut().helper = Ok(helper());
            main.trust.approve_bundle(&scanned.path);
            assert_eq!(
                main.slots[&FIRST].settings.isolation,
                Isolation::InProcess,
                "the spec's"
            );

            // A project's claim the plugin list doesn't back runs out of process.
            main.slot_mut()
                .unwrap()
                .set_placeholder(Some(placeholder(scanned.clone())));
            let approved_before = main.trust.is_approved_bundle(&scanned.path);
            main.load_placeholder_path(shared, FIRST).expect("loads");
            assert_eq!(
                main.slot()
                    .unwrap()
                    .plugin()
                    .map(|plugin| plugin.isolation()),
                Some(Isolation::OutOfProcess)
            );
            assert_eq!(
                main.trust.is_approved_bundle(&scanned.path),
                approved_before,
                "no approval from an unbacked claim"
            );

            // The plugin scanned at that path, as claimed, runs where the setting says.
            main.unload(shared, FIRST);
            main.installed.catalog_mut().add(scanned.clone());
            main.slot_mut()
                .unwrap()
                .set_placeholder(Some(placeholder(scanned.clone())));
            main.load_placeholder_path(shared, FIRST).expect("loads");
            assert_eq!(
                main.slot()
                    .unwrap()
                    .plugin()
                    .map(|plugin| plugin.isolation()),
                Some(Isolation::InProcess)
            );
        })
        .unwrap();
}

/// What the audio thread would tell the host of the macros now.
fn automation_sent(shared: &Shared) -> Vec<(u32, MacroEdit)> {
    let mut buffer = nova_plugin_api::EventBuffer::with_capacity(64, 0);
    AutomationSender::default().send(
        &shared.automation,
        shared.spec.macro_ids,
        &mut nova_plugin_api::OutputEvents::from_buffer(&mut buffer),
    );
    buffer
        .iter()
        .filter_map(|event| match event {
            OutputEvent::ParamGestureBegin(g) => Some((g.param_id, MacroEdit::Begin)),
            OutputEvent::ParamGestureEnd(g) => Some((g.param_id, MacroEdit::End)),
            OutputEvent::ParamValue(v) => Some((v.param_id, MacroEdit::Value(v.value))),
            _ => None,
        })
        .collect()
}

/// A rack with macro 0 mapped to parameter 10 (0..100) of its first slot's plugin.
fn mapped_rack(test: &str) -> (Arc<Shared>, Arc<Host>) {
    let (shared, host, _) = rack(&SPEC, test);
    let cutoff = ParamInfo {
        id: 10,
        name: "Cutoff".into(),
        module: String::new(),
        min: 0.0,
        max: 100.0,
        default: 0.0,
        flags: 0,
    };
    shared
        .with_main(|main, _| main.macros.map(0, FIRST, &cutoff, Some(0.0)))
        .unwrap();
    (shared, host)
}

fn event(shared: &Shared, event: SlotEvent) {
    shared
        .with_main(|main, shared| main.slot_event(shared, FIRST, event))
        .unwrap();
}

#[test]
fn a_mapped_parameter_moved_in_its_editor_is_a_gesture_on_the_macro() {
    let (shared, host) = mapped_rack("editor-gesture");
    let gesture = |begin| SlotEvent::ParamGesture { id: 10, begin };
    let moved = |value| SlotEvent::ParamChanged { id: 10, value };
    event(&shared, gesture(true));
    event(&shared, moved(25.0));
    event(&shared, moved(50.0));
    event(&shared, gesture(false));
    let macro_0 = MACROS[0];
    assert_eq!(
        automation_sent(&shared),
        [
            (macro_0, MacroEdit::Begin),
            (macro_0, MacroEdit::Value(0.25)),
            (macro_0, MacroEdit::Value(0.5)),
            (macro_0, MacroEdit::End),
        ]
    );
    assert_eq!(shared.macros[0].value.get(), 0.5);
    assert!(
        Host::count(&host.flushes) >= 1,
        "the host is asked to flush"
    );
    // A change outside a gesture (a plugin that reports none) is a gesture of its own.
    event(&shared, moved(100.0));
    assert_eq!(
        automation_sent(&shared),
        [
            (macro_0, MacroEdit::Begin),
            (macro_0, MacroEdit::Value(1.0)),
            (macro_0, MacroEdit::End),
        ]
    );
    // A parameter no macro drives tells the host nothing.
    event(
        &shared,
        SlotEvent::ParamGesture {
            id: 11,
            begin: true,
        },
    );
    event(&shared, SlotEvent::ParamChanged { id: 11, value: 3.0 });
    assert!(automation_sent(&shared).is_empty());
}

#[test]
fn a_plugin_leaving_in_the_middle_of_a_gesture_ends_it() {
    let (shared, _) = mapped_rack("gesture-unload");
    event(
        &shared,
        SlotEvent::ParamGesture {
            id: 10,
            begin: true,
        },
    );
    // A second begin without an end doesn't begin twice.
    event(
        &shared,
        SlotEvent::ParamGesture {
            id: 10,
            begin: true,
        },
    );
    shared
        .with_main(|main, shared| main.unload(shared, FIRST))
        .unwrap();
    assert_eq!(
        automation_sent(&shared),
        [(MACROS[0], MacroEdit::Begin), (MACROS[0], MacroEdit::End)]
    );
    // Its late end has nothing left to end.
    event(
        &shared,
        SlotEvent::ParamGesture {
            id: 10,
            begin: false,
        },
    );
    assert!(automation_sent(&shared).is_empty());
}

#[test]
fn the_strip_names_a_preset_the_plugin_loaded_by_itself() {
    let (shared, _, _) = rack(&SPEC, "preset-loaded");
    event(
        &shared,
        SlotEvent::PresetLoaded {
            location: nova_plugin_host::PresetLocation::Plugin,
            load_key: "Glass Pad".into(),
        },
    );
    let current = shared
        .with_main(|main, _| {
            main.slots
                .get(&FIRST)
                .and_then(|slot| slot.presets.current().map(str::to_owned))
        })
        .unwrap();
    assert_eq!(current.as_deref(), Some("Glass Pad"));
}
