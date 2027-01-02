//! The user presets Nova's LV2 backend mirrors into the user's LV2 folder: a preset the
//! user saved is listed by an LV2 host and loads the plugin's own file, a new one joins
//! the mirror, and the mirror goes with the last one.
//!
//! The process's home, user preset and LV2 folders are the test's own, set before
//! anything else runs: this test has no harness, so no other thread reads them.

#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]
#![expect(
    clippy::unwrap_used,
    clippy::print_stdout,
    reason = "a test without a harness fails by panicking and reports by printing"
)]

mod common;

use std::path::{Path, PathBuf};

use nova_plugin_host::{FormatInstance, HostedPlugin, PluginPreset, PresetRef, scan_file};

const PLUGIN_ID: &str = "com.freqlab.nova-gain";
const BUNDLE: &str = "freqlab-nova-gain-user-presets.lv2";

/// The user's LV2 folder under `home`, as the backend finds it.
fn lv2_folder(home: &Path) -> PathBuf {
    if cfg!(windows) {
        home.join("AppData").join("LV2")
    } else if cfg!(target_os = "macos") {
        home.join("Library/Audio/Plug-Ins/LV2")
    } else {
        home.join(".lv2")
    }
}

/// A user preset file as the plugin saves one: a factory preset's state with the gain
/// set to `gain`.
fn write_user_preset(folder: &Path, name: &str, gain: f64) {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/gain/src-plugin");
    let plugin = nova_export::PluginExport::load(&crate_dir)
        .unwrap()
        .remove(0);
    let mut state: serde_json::Value = serde_json::from_slice(&plugin.presets[0].state).unwrap();
    state["params"]["gain"] = gain.into();
    let file = serde_json::json!({
        "format": "nova-preset",
        "version": 1,
        "plugin": PLUGIN_ID,
        "name": name,
        "category": "",
        "state": state,
    });
    std::fs::create_dir_all(folder).unwrap();
    std::fs::write(
        folder.join(format!("{name}.novapreset")),
        serde_json::to_vec_pretty(&file).unwrap(),
    )
    .unwrap();
}

/// A new instance of the gain (which mirrors the user's presets), listing the presets of
/// its bundle and of `lv2_folder`.
fn instance(bundle: &Path, lv2_folder: &Path) -> nova_plugin_host::lv2::Lv2Instance {
    let description = scan_file(bundle, false).unwrap().remove(0);
    let FormatInstance::Lv2(mut plugin) =
        FormatInstance::load(&description, &Default::default()).unwrap()
    else {
        panic!("an LV2 instance")
    };
    plugin.set_preset_folder(lv2_folder.to_path_buf());
    plugin
}

fn user_presets(plugin: &mut nova_plugin_host::lv2::Lv2Instance) -> Vec<PluginPreset> {
    plugin
        .presets()
        .into_iter()
        .filter(|preset| !preset.factory)
        .collect()
}

fn main() {
    let dir = common::scratch("lv2-user-presets");
    let home = dir.join("home");
    let presets = dir.join("user-presets");
    // SAFETY: no other thread runs yet (no harness); the plugin reads these later.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::set_var("APPDATA", home.join("AppData"));
        std::env::set_var("NOVA_USER_PRESETS", &presets);
    }
    let bundle = common::lv2_example(&dir, "gain", "nova_gain", "nova-gain");
    let lv2 = lv2_folder(&home);
    let mirror = lv2.join(BUNDLE);

    // A preset the user saved: mirrored when an instance is made, and listed.
    write_user_preset(&presets, "Quiet", -9.0);
    let mut plugin = instance(&bundle, &lv2);
    assert!(
        mirror.join("manifest.ttl").is_file(),
        "the mirror is written"
    );
    let listed = user_presets(&mut plugin);
    let [quiet] = &listed[..] else {
        panic!("{listed:?}")
    };
    assert_eq!(quiet.name, "Quiet");
    // Loading it has the plugin load its own file.
    let PresetRef::Lv2 { uri } = &quiet.preset else {
        panic!("{quiet:?}")
    };
    plugin.load_preset(uri).unwrap();
    let gain = plugin
        .params()
        .iter()
        .find(|param| param.name == "Gain")
        .unwrap()
        .id;
    assert_eq!(plugin.param_value(gain), Some(-9.0));
    drop(plugin);

    // Another preset joins it; a deleted one leaves it.
    write_user_preset(&presets, "Loud", 6.0);
    std::fs::remove_file(presets.join("Quiet.novapreset")).unwrap();
    let mut plugin = instance(&bundle, &lv2);
    let names: Vec<String> = user_presets(&mut plugin)
        .into_iter()
        .map(|preset| preset.name)
        .collect();
    assert_eq!(names, ["Loud"]);
    drop(plugin);

    // The mirror goes with the last preset, and whatever else is in the folder stays.
    std::fs::write(lv2.join("keep.txt"), "the user's").unwrap();
    std::fs::remove_file(presets.join("Loud.novapreset")).unwrap();
    drop(instance(&bundle, &lv2));
    assert!(!mirror.exists(), "the mirror is removed");
    assert!(lv2.join("keep.txt").is_file());

    let _ = std::fs::remove_dir_all(&dir);
    println!("lv2_user_presets: ok");
}
