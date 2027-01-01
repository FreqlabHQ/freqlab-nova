//! The `.aupreset` files `nova export au` writes, set as the native AU's `ClassInfo` (as
//! AU hosts load preset files): each loads, and the state the unit then saves holds the
//! preset's values and name.
//!
//! Its own test binary: AudioToolbox keeps one component per description in a process,
//! and these are the native builds. Uses the native AU bundles that are there (`nova
//! build -p <package> -t au --backend au=native`, release or debug) and skips, with a
//! note, what isn't.

#![allow(
    clippy::print_stderr,
    reason = "test helpers fail by panicking and report by printing, as the tests calling \
              them do (clippy.toml exempts only the tests); what they use depends on the \
              target"
)]
#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]
#![cfg(target_os = "macos")]

mod common;

use std::path::Path;

use nova_export::{PluginExport, aupreset};
use nova_plugin_host::au::AuInstance;

const EXAMPLES: [(&str, &str); 3] = [
    ("gain", "Nova Gain"),
    ("drive", "Nova Drive"),
    ("synth", "Nova Synth"),
];

#[test]
fn native_au_loads_every_exported_aupreset() {
    for (project, name) in EXAMPLES {
        let Some(bundle) = common::native_bundle(project, name, "component") else {
            continue;
        };
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples")
            .join(project)
            .join("src-plugin");
        let plugin = PluginExport::load(&dir).unwrap().remove(0);
        let mut instance = AuInstance::from_bundle(&bundle, None).unwrap();
        for preset in &plugin.presets {
            let file = aupreset::write(&plugin, preset).unwrap();
            instance
                .load_state(&file)
                .unwrap_or_else(|error| panic!("{project} {}: {error}", preset.name));
            let saved =
                plist::Value::from_reader(std::io::Cursor::new(instance.save_state().unwrap()))
                    .unwrap();
            let saved = saved.as_dictionary().unwrap();
            assert_eq!(saved["name"].as_string(), Some(preset.name.as_str()));
            let state: serde_json::Value =
                serde_json::from_slice(saved["data"].as_data().unwrap()).unwrap();
            for (key, value) in &preset.values {
                let restored = state["params"][key].as_f64().unwrap();
                assert!(
                    (restored - value).abs() < 1e-9,
                    "{project} {}: {key} = {restored}, the preset has {value}",
                    preset.name
                );
            }
        }
        eprintln!(
            "{project}: {} .aupreset files loaded as ClassInfo",
            plugin.presets.len()
        );
    }
}

#[test]
fn a_preset_file_must_be_a_dictionary_naming_this_unit() {
    let Some((project, name)) = EXAMPLES.first().copied() else {
        return;
    };
    let Some(bundle) = common::native_bundle(project, name, "component") else {
        return;
    };
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples")
        .join(project)
        .join("src-plugin");
    let plugin = PluginExport::load(&dir).unwrap().remove(0);
    let mut instance = AuInstance::from_bundle(&bundle, None).unwrap();
    let file = aupreset::write(&plugin, &plugin.presets[0]).unwrap();
    instance.load_preset_file(&file).expect("its own preset");

    let xml = |value: plist::Value| {
        let mut bytes = Vec::new();
        value.to_writer_xml(&mut bytes).unwrap();
        bytes
    };
    let array = xml(plist::Value::Array(vec![plist::Value::Integer(1.into())]));
    let refused = instance.load_preset_file(&array).unwrap_err().to_string();
    assert!(refused.contains("no dictionary"), "{refused}");
    assert!(instance.load_state(&array).is_err(), "a state too");

    let mut other = plist::Value::from_reader(std::io::Cursor::new(&file)).unwrap();
    let dictionary = other.as_dictionary_mut().unwrap();
    dictionary.insert("subtype".into(), plist::Value::Integer(0x5858_5858.into()));
    let refused = instance
        .load_preset_file(&xml(other))
        .unwrap_err()
        .to_string();
    assert!(refused.contains("another unit"), "{refused}");

    let mut unnamed = plist::Value::from_reader(std::io::Cursor::new(&file)).unwrap();
    unnamed.as_dictionary_mut().unwrap().remove("manufacturer");
    let refused = instance
        .load_preset_file(&xml(unnamed))
        .unwrap_err()
        .to_string();
    assert!(refused.contains("names no unit"), "{refused}");
}
