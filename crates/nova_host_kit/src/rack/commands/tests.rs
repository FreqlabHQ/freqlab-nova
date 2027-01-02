use serde_json::{Value, json};

use super::*;
use crate::rack::RackNetwork;
use crate::rack::testing::{Host, ONLINE_SPEC, SPEC, rack};
use crate::slot_graph::SlotId;
use crate::snapshot::MAX_LATENCY_BUDGET;

/// The rack's first slot, the one it starts with.
const FIRST: SlotId = SlotId::FIRST;

/// Runs `name` on a rack's main side, as the editor does.
fn run_on(shared: &Shared, name: &str, args: Value) -> Result<Value, String> {
    shared
        .with_main(|main, shared| run(main, shared, name, &args))
        .expect("on the main thread")
}

#[test]
fn an_editor_with_network_access_cannot_choose_code_or_trust() {
    let online = RackNetwork {
        connect: &["https://store.example"],
        images: &[],
    };
    let pictures = RackNetwork {
        connect: &[],
        images: &["https://cdn.example"],
    };
    for name in LOCAL_USER_ONLY {
        assert!(COMMANDS.contains(name), "{name}");
        assert!(allowed(&online, name).is_err(), "{name}");
        assert!(allowed(&pictures, name).is_ok(), "{name}");
        assert!(allowed(&RackNetwork::OFFLINE, name).is_ok());
    }
    // Everything else works online: the browser, loads from registered sources.
    for name in ["rack.load", "rack.catalog.query", "rack.macros.map"] {
        assert!(allowed(&online, name).is_ok(), "{name}");
    }
}

#[test]
fn the_commands_that_change_the_saved_state_are_commands() {
    for name in CHANGES_SAVED_STATE {
        assert!(COMMANDS.contains(name), "{name}");
    }
    // The edits a user makes in the editor.
    for name in [
        "rack.macros.map",
        "rack.macros.auto",
        "rack.pin",
        "rack.watch",
        "rack.latency",
        "rack.editorWindow",
        "rack.bypass",
    ] {
        assert!(CHANGES_SAVED_STATE.contains(&name), "{name}");
    }
}

#[test]
fn hello_describes_the_rack() {
    let (shared, _, _) = rack(&SPEC, "commands-hello");
    let stereo =
        |name: &str| json!({ "name": name, "channels": 2, "kind": "stereo", "positions": null });
    assert_eq!(
        run_on(&shared, "rack.hello", json!({})),
        Ok(json!({
            "name": "Rack Unit",
            "kind": "effect",
            "audio": true,
            "macros": 2,
            "badge": null,
            "inputs": [stereo("Input"), stereo("Sidechain")],
            "outputs": [stereo("Output")],
        }))
    );
    assert_eq!(
        run_on(&shared, "rack.nope", json!({})),
        Err("no command rack.nope".into())
    );
}

#[test]
fn an_argument_of_the_wrong_type_is_an_error_even_when_optional() {
    let (shared, _, _) = rack(&SPEC, "commands-arguments");
    let error = |name: &str, args: Value| run_on(&shared, name, args).unwrap_err();

    assert!(error("rack.catalog.query", json!({ "query": 5 })).starts_with("argument `query`"));
    assert!(error("rack.catalog.rescan", json!({ "full": "yes" })).starts_with("argument `full`"));
    assert!(error("rack.catalog.rescan", json!({ "retry": 1 })).starts_with("argument `retry`"));
    assert!(error("rack.catalog.skip", json!({})).starts_with("argument `path`"));
    // With no scan running there is nothing to stop or skip.
    assert_eq!(
        run_on(&shared, "rack.catalog.stop", json!({})),
        Ok(json!({ "ok": true }))
    );
    let skip = json!({ "path": "/nowhere/Plugin.clap" });
    assert_eq!(
        run_on(&shared, "rack.catalog.skip", skip),
        Ok(json!({ "ok": true }))
    );
    let load = json!({ "identifier": "clap:com.example.none", "source": 7 });
    assert!(error("rack.load", load).starts_with("argument `source`"));
    assert!(error("rack.bypass", json!({})).starts_with("argument `on`"));

    // Left out, or null, they take their defaults.
    let all = run_on(&shared, "rack.catalog.query", json!({})).expect("a query for everything");
    assert!(all["entries"].is_array());
    assert_eq!(all["sources"], json!(["Installed"]));
    let null = run_on(&shared, "rack.catalog.query", json!({ "query": null }));
    assert_eq!(
        null.map(|found| found["entries"].clone()),
        Ok(all["entries"].clone())
    );
}

#[test]
fn only_a_command_that_succeeds_marks_the_project_changed() {
    let (shared, host, _) = rack(&SPEC, "commands-dirty");
    let missing = json!({ "identifier": "clap:com.example.none" });
    assert!(run_on(&shared, "rack.load", missing).is_err());
    assert_eq!(Host::count(&host.dirty), 0);

    assert_eq!(run_on(&shared, "rack.pin", json!({ "on": true })), Ok(ok()));
    assert_eq!(Host::count(&host.dirty), 1);
    assert_eq!(
        shared.with_main(|main, _| main.slots[&FIRST].binding.pinned),
        Some(true)
    );

    // A query changes nothing a project saves.
    run_on(&shared, "rack.status", json!({})).expect("status");
    assert_eq!(Host::count(&host.dirty), 1);
}

#[test]
fn bypass_sets_the_parameter() {
    let (shared, _, _) = rack(&SPEC, "commands-bypass");
    assert_eq!(
        run_on(&shared, "rack.bypass", json!({ "on": true })),
        Ok(ok())
    );
    assert!(shared.bypass.load(Ordering::Acquire));
    let status = run_on(&shared, "rack.status", json!({})).expect("status");
    assert_eq!(status["bypass"], json!(true));
    assert_eq!(status["state"], json!("empty"));
}

#[test]
fn a_macro_maps_only_to_a_parameter_the_hosted_plugin_has() {
    let (shared, _, _) = rack(&SPEC, "commands-macros");
    let map = |args: Value| run_on(&shared, "rack.macros.map", args);
    assert_eq!(
        map(json!({ "index": 2, "paramId": null })),
        Err("no macro 2".into())
    );
    assert_eq!(
        map(json!({ "index": 0, "paramId": 3 })),
        Err("no plugin loaded".into())
    );
    assert!(map(json!({ "index": -1, "paramId": null })).is_err());
    assert_eq!(map(json!({ "index": 1, "paramId": null })), Ok(ok()));

    let macros = run_on(&shared, "rack.macros", json!({})).expect("macros");
    assert_eq!(macros["macros"].as_array().map(Vec::len), Some(2));
    assert_eq!(macros["macros"][1]["paramId"], Value::Null);
    assert_eq!(macros["params"], json!([]));
    // The rack's items for a parameter, as a plugin's context menu has them.
    let menu = macros["paramMenu"].as_array().cloned().unwrap_or_default();
    assert_eq!(menu.len(), 3, "{menu:?}");
    assert_eq!(menu[0]["Submenu"]["label"], "Map to Macro");
    let action = |args: Value| run_on(&shared, "rack.params.action", args);
    let map_to_first = menu[0]["Submenu"]["items"][0]["Entry"]["action"].clone();
    assert!(
        action(json!({ "paramId": 3, "action": map_to_first }))
            .is_err_and(|error| error.contains("no plugin loaded")),
        "nothing to map"
    );
    assert_eq!(
        action(json!({ "paramId": 3, "action": 7 })),
        Err("the rack has no action 7".into())
    );
}

#[test]
fn the_editor_window_choice_is_kept_and_reported() {
    let (shared, _, _) = rack(&SPEC, "commands-editor-window");
    let set = |mode: &str| run_on(&shared, "rack.editorWindow", json!({ "mode": mode }));
    assert!(set("docked").is_err());
    assert_eq!(set("separate"), Ok(ok()));
    assert_eq!(
        shared.with_main(|main, _| main.settings.editor_window),
        Some(EditorWindow::Separate)
    );
    let status = run_on(&shared, "rack.status", json!({})).unwrap();
    assert_eq!(status["editorWindow"], "separate");
}

#[test]
fn a_latency_budget_has_a_limit() {
    let (shared, _, _) = rack(&SPEC, "commands-latency");
    let set = |mode: Value| run_on(&shared, "rack.latency", json!({ "mode": mode }));
    assert_eq!(
        set(json!({ "mode": "fixed", "samples": MAX_LATENCY_BUDGET + 1 })),
        Err("a latency budget of at most 192000 samples".into())
    );
    assert!(set(json!({ "mode": "sometimes" })).is_err());
    assert_eq!(set(json!({ "mode": "fixed", "samples": 64 })), Ok(ok()));
    assert_eq!(
        shared.with_main(|main, _| main.settings.latency),
        Some(LatencyMode::Fixed { samples: 64 })
    );
}

#[test]
fn a_matrix_is_checked_before_it_is_set() {
    let (shared, _, _) = rack(&SPEC, "commands-matrix");
    let set = |matrix: Value| {
        run_on(
            &shared,
            "rack.matrix.set",
            json!({ "input": true, "matrix": matrix }),
        )
    };
    // Two gains for a two by two matrix.
    let short = json!({ "inputs": 2, "outputs": 2, "gains": [1.0, 0.0] });
    assert!(set(short).is_err());
    assert!(set(json!("stereo")).is_err());
    assert_eq!(set(Value::Null), Ok(ok()));

    let matrix = run_on(&shared, "rack.matrix", json!({})).expect("matrix");
    assert_eq!(matrix["inputCustom"], json!(false));
    let stereo =
        |name: &str| json!({ "name": name, "channels": 2, "kind": "stereo", "positions": null });
    assert_eq!(
        matrix["rackInputs"],
        json!([stereo("Input"), stereo("Sidechain")])
    );
    assert_eq!(matrix["rackOutputs"], json!([stereo("Output")]));
    assert_eq!(matrix["pluginInputs"], json!([]));
}

#[test]
fn a_rack_with_network_access_refuses_the_local_users_commands() {
    let (shared, host, _) = rack(&ONLINE_SPEC, "commands-online");
    for name in LOCAL_USER_ONLY {
        assert_eq!(
            run_on(
                &shared,
                name,
                json!({ "mode": "in-process", "path": "/tmp/x.clap" })
            ),
            Err(format!(
                "{name} isn't available in an editor with network access"
            ))
        );
    }
    assert_eq!(Host::count(&host.dirty), 0);
    // Online, the rack starts out of process whatever the product's default, and the
    // refused command changed nothing.
    assert_eq!(
        shared.with_main(|main, _| main.slots[&FIRST].settings.isolation),
        Some(crate::plugin::Isolation::OutOfProcess)
    );
}

#[test]
fn presets_are_saved_listed_loaded_and_deleted_and_only_listed_ones_load() {
    use crate::testing::{helper, mutant, scratch};

    let (shared, _, _) = rack(&SPEC, "commands-presets");
    let bundle = mutant(&scratch("commands-presets-bundle"), 1).path;
    assert!(
        run_on(&shared, "rack.presets", json!({})).is_err(),
        "no plugin"
    );
    shared
        .with_main(|main, shared| {
            main.slot_mut().unwrap().options_mut().helper = Ok(helper());
            main.watch_bundle(shared, FIRST, bundle).expect("loads");
        })
        .unwrap();
    let list = |shared: &Shared| run_on(shared, "rack.presets", json!({})).unwrap();
    let listed = list(&shared);
    assert_eq!(listed["plugin"], json!([]), "{listed}");
    assert_eq!(listed["user"], json!([]));
    assert_eq!(listed["canSave"], true);
    // A CLAP keeps no presets saved through it: the rack's own are the way.
    assert_eq!(listed["canSaveToPlugin"], false);
    let refused = run_on(
        &shared,
        "rack.presets.saveToPlugin",
        json!({ "name": "Warm" }),
    )
    .unwrap_err();
    assert!(refused.contains("keeps no presets"), "{refused}");
    let unnamed = run_on(&shared, "rack.presets.saveToPlugin", json!({ "name": " " }));
    assert!(unnamed.unwrap_err().contains("needs a name"));
    let unlisted = json!({ "preset": { "kind": "au-user", "number": -1 } });
    let refused = run_on(&shared, "rack.presets.deleteFromPlugin", unlisted).unwrap_err();
    assert!(refused.contains("isn't one the user saved"), "{refused}");

    assert_eq!(
        run_on(&shared, "rack.presets.save", json!({ "name": "Bright" })),
        Ok(ok())
    );
    assert!(run_on(&shared, "rack.presets.save", json!({ "name": "../up" })).is_err());
    assert_eq!(list(&shared)["user"], json!(["Bright"]));
    let status = run_on(&shared, "rack.status", json!({})).unwrap();
    assert_eq!(status["preset"], "Bright");
    assert_eq!(
        run_on(
            &shared,
            "rack.presets.loadUser",
            json!({ "name": "Bright" })
        ),
        Ok(ok())
    );
    assert!(run_on(&shared, "rack.presets.loadUser", json!({ "name": "Dull" })).is_err());

    // A file the list didn't give is never handed to the plugin.
    let foreign = json!({ "preset": { "kind": "file", "path": "/etc/hosts" } });
    let refused = run_on(&shared, "rack.presets.load", foreign).unwrap_err();
    assert!(refused.contains("isn't one of this plugin's"), "{refused}");

    assert_eq!(
        run_on(&shared, "rack.presets.delete", json!({ "name": "Bright" })),
        Ok(ok())
    );
    assert_eq!(list(&shared)["user"], json!([]));
    assert_eq!(list(&shared)["current"], json!(null));
}
