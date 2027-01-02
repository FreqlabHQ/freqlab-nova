//! The chain's commands on a rack hosting Nova Gain in several slots.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::*;
use crate::rack::RackNetwork;
use crate::rack::shared::Start;
use crate::rack::testing::{Host, SPEC, rack};
use crate::slot_graph::{SlotId, Terminal};
use crate::snapshot::RackSnapshot;
use crate::testing::{GAIN, example, helper, scratch};

/// Nova Gain's `gain`.
const GAIN_DB: u32 = 0x1b54_26fe;

fn s(id: u32) -> SlotId {
    SlotId(id)
}

fn run_on(shared: &Shared, name: &str, args: Value) -> Result<Value, String> {
    shared
        .with_main(|main, shared| run(main, shared, name, &args))
        .expect("on the main thread")
}

/// A rack that knows Nova Gain, hosting it in its first slot; and Gain's identifier.
fn gain_rack(test: &str) -> (Arc<Shared>, Arc<Host>, String) {
    gain_rack_of(&SPEC, test)
}

fn gain_rack_of(
    spec: &'static crate::rack::RackSpec,
    test: &str,
) -> (Arc<Shared>, Arc<Host>, String) {
    let (shared, host, _) = rack(spec, test);
    let gain = example(&scratch(&format!("{test}-bundle")), &GAIN);
    let identifier = gain.identifier();
    shared
        .with_main(|main, shared| {
            main.template.options.helper = Ok(helper());
            main.installed.catalog_mut().add(gain.clone());
            main.load(
                shared,
                SlotId::FIRST,
                Wanted::plugin(&identifier, None),
                Start::Pick,
            )
            .expect("Gain loads");
        })
        .unwrap();
    (shared, host, identifier)
}

/// Adds Gain at `at` and waits until it is in the chain.
fn add(shared: &Shared, at: Value, identifier: &str) -> SlotId {
    let reply = run_on(
        shared,
        "rack.chain.add",
        json!({ "at": at, "identifier": identifier }),
    )
    .expect("adding");
    let id: SlotId = serde_json::from_value(reply["slot"].clone()).expect("a slot");
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let placed = shared
            .with_main(|main, _| main.slots.get(&id).map(|slot| slot.is_placed()))
            .unwrap();
        match placed {
            Some(true) => return id,
            Some(false) => {}
            None => panic!("{id} went: {:?}", status(shared)["chainError"]),
        }
        assert!(Instant::now() < deadline, "the load never finished");
        shared.on_main_thread();
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn status(shared: &Shared) -> Value {
    run_on(shared, "rack.status", json!({})).expect("status")
}

/// The status of slot `id` among the status's slots.
fn slot_status(status: &Value, id: u32) -> Value {
    status["slots"]
        .as_array()
        .and_then(|slots| slots.iter().find(|slot| slot["id"] == id))
        .cloned()
        .unwrap_or(Value::Null)
}

/// Whether the graph's routing has a link into or out of slot `id`.
fn wired(shared: &Shared, id: u32) -> bool {
    shared
        .with_main(|main, _| {
            let at = Terminal::Slot(s(id));
            let routing = main.graph.routing();
            routing
                .audio
                .iter()
                .any(|link| link.from.at == at || link.to.at == at)
        })
        .unwrap()
}

#[test]
fn the_chain_commands_are_commands_and_all_but_select_change_the_saved_state() {
    let chain = [
        "rack.chain.add",
        "rack.chain.remove",
        "rack.chain.move",
        "rack.slot.select",
        "rack.slot.bypass",
        "rack.slot.solo",
        "rack.slot.mix",
    ];
    for name in chain {
        assert!(COMMANDS.contains(&name), "{name}");
        assert_eq!(
            CHANGES_SAVED_STATE.contains(&name),
            name != "rack.slot.select",
            "{name}"
        );
        // Adding loads from the registered sources, as `rack.load` does: an editor with
        // network access may.
        let online = RackNetwork {
            connect: &["https://store.example"],
            images: &[],
        };
        assert!(allowed(&online, name).is_ok(), "{name}");
    }
}

#[test]
fn a_slot_an_online_editor_adds_runs_out_of_process() {
    // The rack's default is in process; its editor may reach the network.
    let (shared, _, gain) = gain_rack_of(&crate::rack::testing::ONLINE_SPEC, "chain-online");
    let added = add(&shared, json!({ "step": 1 }), &gain);
    let now = status(&shared);
    assert_eq!(slot_status(&now, added.0)["isolation"], "out-of-process");
    // So does the first slot's, whoever asked for the load.
    assert_eq!(slot_status(&now, 1)["isolation"], "out-of-process");
    let running = shared
        .with_main(|main, _| {
            main.graph
                .slot(SlotId::FIRST)
                .and_then(|slot| slot.plugin())
                .map(|plugin| plugin.isolation())
        })
        .unwrap();
    assert_eq!(running, Some(crate::plugin::Isolation::OutOfProcess));
}

/// The rack's main-thread callback with four out-of-process slots, at a host's pace: it
/// asks each helper and reads what it answered before, waiting on none of them.
#[test]
fn the_main_thread_callback_with_four_out_of_process_slots_waits_on_no_helper() {
    let (shared, _, gain) =
        gain_rack_of(&crate::rack::testing::ONLINE_SPEC, "chain-main-thread-cost");
    for step in 1..4 {
        add(&shared, json!({ "step": step }), &gain);
    }
    let mut times = Vec::new();
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(600) {
        let callback = Instant::now();
        shared.on_main_thread();
        times.push(callback.elapsed());
        std::thread::sleep(Duration::from_millis(10));
    }
    times.sort();
    let median = times[times.len() / 2];
    let worst = times.last().copied().unwrap_or_default();
    println!(
        "{} callbacks: median {:.2} ms, worst {:.2} ms",
        times.len(),
        median.as_secs_f64() * 1e3,
        worst.as_secs_f64() * 1e3
    );
    assert!(median < Duration::from_millis(5), "median {median:?}");
    assert!(worst < Duration::from_millis(50), "worst {worst:?}");
}

#[test]
fn slots_are_added_moved_selected_and_removed() {
    let (shared, host, gain) = gain_rack("chain-edits");
    let before = status(&shared);
    assert_eq!(before["topology"], json!([{ "slot": 1 }]));
    assert_eq!(before["selected"], 1);
    assert_eq!(before["slots"].as_array().map(Vec::len), Some(1));
    assert_eq!(slot_status(&before, 1)["role"], "processor");
    let dirty = Host::count(&host.dirty);

    // Once loaded, an added slot is in the chain and shown.
    let second = add(&shared, json!({ "step": 1 }), &gain);
    assert_eq!(second, s(2));
    let now = status(&shared);
    assert_eq!(now["topology"], json!([{ "slot": 1 }, { "slot": 2 }]));
    assert_eq!(now["selected"], 2);
    assert_eq!(
        now["plugin"]["name"],
        slot_status(&now, 2)["plugin"]["name"]
    );
    assert!(Host::count(&host.dirty) > dirty);

    let third = add(&shared, json!({ "parallelTo": 1 }), &gain);
    assert_eq!(
        status(&shared)["topology"],
        json!([{ "split": [[1], [3]] }, { "slot": 2 }])
    );
    assert!(wired(&shared, 3));

    let dirty = Host::count(&host.dirty);
    let moved = json!({ "slot": 2, "to": { "step": 0 } });
    assert_eq!(run_on(&shared, "rack.chain.move", moved), Ok(ok()));
    assert_eq!(
        status(&shared)["topology"],
        json!([{ "slot": 2 }, { "split": [[1], [3]] }])
    );
    let into_lane = json!({ "slot": 2, "to": { "lane": { "split": 0, "lane": 1, "index": 1 } } });
    assert_eq!(run_on(&shared, "rack.chain.move", into_lane), Ok(ok()));
    assert_eq!(
        status(&shared)["topology"],
        json!([{ "split": [[1], [3, 2]] }])
    );
    assert_eq!(Host::count(&host.dirty), dirty + 2);

    // Selecting changes nothing a project saves.
    assert_eq!(
        run_on(&shared, "rack.slot.select", json!({ "slot": 1 })),
        Ok(ok())
    );
    assert_eq!(status(&shared)["selected"], 1);
    assert_eq!(Host::count(&host.dirty), dirty + 2);
    assert_eq!(
        run_on(&shared, "rack.slot.select", json!({ "slot": 9 })),
        Err("the rack has no slot 9".into())
    );

    // Removing the selected slot selects the one after it, and unmaps its macros.
    shared
        .with_main(|main, shared| {
            let param = main
                .graph
                .slot(s(1))
                .and_then(crate::slot::Slot::plugin)
                .and_then(|plugin| plugin.params().into_iter().find(|p| p.id == GAIN_DB))
                .expect("Gain's gain");
            main.macros.clear();
            main.macros.map(0, s(1), &param, None);
            main.sync_macros(shared);
        })
        .unwrap();
    assert_eq!(
        run_on(&shared, "rack.chain.remove", json!({ "slot": 1 })),
        Ok(ok())
    );
    let now = status(&shared);
    // A split left with one lane becomes that lane's steps.
    assert_eq!(now["topology"], json!([{ "slot": 3 }, { "slot": 2 }]));
    assert_eq!(now["selected"], 3);
    assert!(!wired(&shared, 1));
    assert_eq!(
        shared.with_main(|main, _| main.macros.mappings().len()),
        Some(0)
    );
    assert_eq!(third, s(3));
    assert!(run_on(&shared, "rack.chain.remove", json!({ "slot": 1 })).is_err());

    // The last slot is emptied rather than removed.
    for id in [3, 2] {
        assert_eq!(
            run_on(&shared, "rack.chain.remove", json!({ "slot": id })),
            Ok(ok())
        );
    }
    let now = status(&shared);
    assert_eq!(now["topology"], json!([{ "slot": 2 }]));
    assert_eq!(now["state"], "empty");

    // A plugin no source has adds nothing, and neither does a place the chain hasn't.
    let dirty = Host::count(&host.dirty);
    let missing = json!({ "at": { "step": 1 }, "identifier": "clap:com.example.none" });
    assert!(run_on(&shared, "rack.chain.add", missing).is_err());
    let nowhere = json!({ "at": { "step": 9 }, "identifier": gain });
    assert!(run_on(&shared, "rack.chain.add", nowhere).is_err());
    assert_eq!(status(&shared)["slots"].as_array().map(Vec::len), Some(1));
    assert_eq!(Host::count(&host.dirty), dirty);
}

#[test]
fn bypass_solo_and_mix_switch_slots_and_lanes() {
    let (shared, host, gain) = gain_rack("chain-switches");
    add(&shared, json!({ "parallelTo": 1 }), &gain);
    add(&shared, json!({ "step": 1 }), &gain);
    // [1 | 2] then 3.
    assert_eq!(
        status(&shared)["topology"],
        json!([{ "split": [[1], [2]] }, { "slot": 3 }])
    );
    let switches = |status: &Value, id: u32| {
        let slot = slot_status(status, id);
        (
            slot["bypass"].as_bool(),
            slot["bypassed"].as_bool(),
            slot["muted"].as_bool(),
        )
    };
    let dirty = Host::count(&host.dirty);

    let bypass = json!({ "slot": 2, "on": true });
    assert_eq!(run_on(&shared, "rack.slot.bypass", bypass), Ok(ok()));
    let now = status(&shared);
    assert_eq!(switches(&now, 2), (Some(true), Some(true), Some(false)));
    assert_eq!(switches(&now, 1), (Some(false), Some(false), Some(false)));
    assert!(wired(&shared, 2), "a bypassed lane passes its input");

    // Solo bypasses every other slot and mutes the lanes beside it.
    let solo = json!({ "slot": 1, "on": true });
    assert_eq!(run_on(&shared, "rack.slot.solo", solo), Ok(ok()));
    let now = status(&shared);
    assert_eq!(slot_status(&now, 1)["solo"], true);
    assert_eq!(switches(&now, 1), (Some(false), Some(false), Some(false)));
    assert_eq!(switches(&now, 2), (Some(true), Some(true), Some(true)));
    assert_eq!(switches(&now, 3), (Some(false), Some(true), Some(false)));
    assert!(!wired(&shared, 2), "a muted lane is left out");
    assert!(wired(&shared, 1) && wired(&shared, 3));

    let solo_off = json!({ "slot": 1, "on": false });
    assert_eq!(run_on(&shared, "rack.slot.solo", solo_off), Ok(ok()));
    assert!(wired(&shared, 2));

    // The rack's bypass bypasses every slot and keeps the first lane only.
    assert_eq!(
        run_on(&shared, "rack.bypass", json!({ "on": true })),
        Ok(ok())
    );
    let now = status(&shared);
    for id in 1..=3 {
        assert_eq!(slot_status(&now, id)["bypassed"], true, "{id}");
    }
    assert_eq!(slot_status(&now, 2)["muted"], true);
    assert!(!wired(&shared, 2));
    assert_eq!(
        run_on(&shared, "rack.bypass", json!({ "on": false })),
        Ok(ok())
    );
    assert!(wired(&shared, 2));

    let mix = json!({ "slot": 3, "mix": 0.25 });
    assert_eq!(run_on(&shared, "rack.slot.mix", mix), Ok(ok()));
    assert_eq!(slot_status(&status(&shared), 3)["mix"], 0.25);
    assert!(
        run_on(
            &shared,
            "rack.slot.mix",
            json!({ "slot": 3, "mix": "half" })
        )
        .is_err()
    );
    assert!(run_on(&shared, "rack.slot.solo", json!({ "slot": 3 })).is_err());
    // Bypass, solo, solo off, bypass on and off, mix.
    assert_eq!(Host::count(&host.dirty), dirty + 6);
}

#[test]
fn per_slot_commands_take_a_slot_or_the_selected_one() {
    let (shared, _, gain) = gain_rack("chain-per-slot");
    add(&shared, json!({ "step": 1 }), &gain);
    let pin = json!({ "on": true, "slot": 1 });
    assert_eq!(run_on(&shared, "rack.pin", pin), Ok(ok()));
    assert_eq!(slot_status(&status(&shared), 1)["pinned"], true);
    assert_eq!(slot_status(&status(&shared), 2)["pinned"], false);
    // Without one, the selected slot (the one just added).
    assert_eq!(
        run_on(&shared, "rack.watch", json!({ "on": true })),
        Ok(ok())
    );
    let now = status(&shared);
    assert_eq!(slot_status(&now, 2)["watch"], true);
    assert_eq!(slot_status(&now, 1)["watch"], false);
    assert_eq!(now["watch"], true, "the top level is the selected slot's");
    assert_eq!(
        run_on(&shared, "rack.unload", json!({ "slot": 7 })),
        Err("the rack has no slot 7".into())
    );
    assert!(run_on(&shared, "rack.unload", json!({ "slot": "one" })).is_err());
}

#[test]
fn two_slots_with_the_same_plugin_keep_their_own_macros() {
    let (shared, _, gain) = gain_rack("chain-macros");
    add(&shared, json!({ "step": 1 }), &gain);
    let map = |index: usize, slot: u32| {
        run_on(
            &shared,
            "rack.macros.map",
            json!({ "index": index, "slot": slot, "paramId": GAIN_DB }),
        )
    };
    assert_eq!(map(0, 1), Ok(ok()));
    assert_eq!(map(1, 2), Ok(ok()));
    let macros = run_on(&shared, "rack.macros", json!({ "slot": 1 })).expect("macros");
    assert_eq!(macros["macros"][0]["slot"], 1);
    assert_eq!(macros["macros"][1]["slot"], 2);
    assert_eq!(macros["macros"][0]["paramId"], GAIN_DB);
    assert_eq!(macros["macros"][1]["paramId"], GAIN_DB);
    // Each macro drives its own slot's plugin.
    let targets: Vec<Option<SlotId>> = shared.macros[..2]
        .iter()
        .map(|cell| cell.plain().map(|plain| plain.to.slot()))
        .collect();
    assert_eq!(targets, [Some(s(1)), Some(s(2))]);
    // Moving one slot's parameter moves its macro only.
    let changed = shared
        .with_main(|main, _| main.macros.follow_hosted(s(2), GAIN_DB, 0.123))
        .unwrap();
    assert_eq!(
        changed.iter().map(|(index, _)| *index).collect::<Vec<_>>(),
        [1]
    );

    // Auto-mapping one slot leaves the other's mapping alone.
    assert_eq!(
        run_on(&shared, "rack.macros.auto", json!({ "slot": 2 })),
        Ok(ok())
    );
    let macros = run_on(&shared, "rack.macros", json!({})).expect("macros");
    assert_eq!(macros["macros"][0]["slot"], 1);

    // Unloading one slot unmaps its macros only.
    assert_eq!(
        run_on(&shared, "rack.unload", json!({ "slot": 2 })),
        Ok(ok())
    );
    let macros = run_on(&shared, "rack.macros", json!({})).expect("macros");
    assert_eq!(macros["macros"][0]["slot"], 1);
    assert_eq!(macros["macros"][1]["slot"], Value::Null);
}

#[test]
fn every_slot_is_saved_and_restored() {
    let (shared, _, gain) = gain_rack("chain-state");
    add(&shared, json!({ "parallelTo": 1 }), &gain);
    for (name, args) in [
        ("rack.slot.bypass", json!({ "slot": 2, "on": true })),
        ("rack.slot.solo", json!({ "slot": 1, "on": true })),
        ("rack.slot.mix", json!({ "slot": 2, "mix": 0.25 })),
        ("rack.pin", json!({ "slot": 2, "on": true })),
        (
            "rack.macros.map",
            json!({ "index": 1, "slot": 2, "paramId": GAIN_DB }),
        ),
        ("rack.slot.select", json!({ "slot": 1 })),
    ] {
        assert_eq!(run_on(&shared, name, args), Ok(ok()), "{name}");
    }
    let bytes = shared.save();
    let saved = RackSnapshot::decode(&bytes).expect("a rack state");
    let ids: Vec<SlotId> = saved.settings.slots.iter().map(|slot| slot.id).collect();
    assert_eq!(ids, [s(1), s(2)]);
    assert_eq!(saved.states.len(), 2);
    assert!(saved.states.iter().all(|state| !state.is_empty()));

    // Another rack, where Gain may run in process too.
    let (other, _, _) = rack(&SPEC, "chain-state-restored");
    let described = example(&scratch("chain-state-restored-bundle"), &GAIN);
    other
        .with_main(|main, _| {
            main.template.options.helper = Ok(helper());
            main.installed.catalog_mut().add(described.clone());
            main.trust.set_in_process(&gain, true);
        })
        .unwrap();
    other.restore(bytes).expect("restores");
    let restored = status(&other);
    assert_eq!(restored["topology"], json!([{ "split": [[1], [2]] }]));
    assert_eq!(restored["selected"], 1);
    let first = slot_status(&restored, 1);
    let second = slot_status(&restored, 2);
    assert_eq!(first["state"], "live", "{first}");
    assert_eq!(second["state"], "live", "{second}");
    assert_eq!(first["solo"], true);
    assert_eq!(second["bypass"], true);
    assert_eq!(second["mix"], 0.25);
    assert_eq!(second["pinned"], true);
    assert_eq!(second["muted"], true, "beside the soloed lane");
    assert_eq!(second["isolation"], "in-process");
    let macros = run_on(&other, "rack.macros", json!({})).expect("macros");
    assert_eq!(macros["macros"][1]["slot"], 2);
    assert_eq!(macros["macros"][1]["present"], true);
    // And saved again as it was.
    let again = RackSnapshot::decode(&other.save()).expect("a rack state");
    assert_eq!(again.settings.topology, saved.settings.topology);
    assert_eq!(again.settings.slots.len(), 2);
    assert_eq!(again.settings.slots[1].mix, 0.25);

    // A state without slots leaves one empty slot.
    let single = RackSnapshot::decode(&[]).expect("empty").encode();
    other.restore(single).expect("restores");
    let now = status(&other);
    assert_eq!(now["slots"].as_array().map(Vec::len), Some(1));
    assert_eq!(now["state"], "empty");
}
