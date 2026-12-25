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
