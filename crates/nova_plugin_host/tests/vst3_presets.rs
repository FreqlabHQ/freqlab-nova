//! The `.vstpreset` files `nova export vst3` writes, loaded into the native VST3 builds
//! through the VST 3 SDK's own preset reader (`PresetFile::loadPreset`, as hosts load
//! preset files): each loads, the state the plugin then saves holds the preset's values,
//! and the controller shows them. A file of another class is refused.
//!
//! Uses the native VST3 bundles that are there (`nova build -p <package> -t vst3
//! --backend vst3=native`, release or debug) and skips, with a note, what isn't.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests)"
)]
#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

mod common;

use std::path::Path;

use nova_export::{PluginExport, vstpreset};
use nova_plugin_host::vst3::Vst3Instance;

const EXAMPLES: [(&str, &str); 3] = [
    ("gain", "Nova Gain"),
    ("drive", "Nova Drive"),
    ("synth", "Nova Synth"),
];

fn example(project: &str) -> PluginExport {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples")
        .join(project)
        .join("src-plugin");
    PluginExport::load(&dir).unwrap().remove(0)
}

/// The component state inside the host's saved blob (`NVS3`, then the component's part).
fn component_state(saved: &[u8]) -> serde_json::Value {
    let rest = saved.strip_prefix(b"NVS3").expect("a Nova VST3 state");
    let length = u64::from_le_bytes(rest[..8].try_into().unwrap()) as usize;
    serde_json::from_slice(&rest[8..8 + length]).expect("Nova's JSON state")
}

#[test]
fn native_vst3_loads_every_exported_vstpreset() {
    for (project, name) in EXAMPLES {
        let Some(bundle) = common::native_bundle(project, name, "vst3") else {
            continue;
        };
        let plugin = example(project);
        assert!(!plugin.presets.is_empty(), "{project} has factory presets");
        let mut instance = Vst3Instance::load(&bundle, Some(&plugin.vst3_class_id)).unwrap();
        let params = instance.params();
        for preset in &plugin.presets {
            let file = vstpreset::write(&plugin, preset);
            instance
                .load_preset_file(&file)
                .unwrap_or_else(|error| panic!("{project} {}: {error}", preset.name));
            let saved = component_state(&instance.save_state().unwrap());
            assert_eq!(saved["editor"]["nova"]["preset"], preset.key.as_str());
            for (key, value) in &preset.values {
                let restored = saved["params"][key].as_f64().unwrap();
                assert!(
                    (restored - value).abs() < 1e-9,
                    "{project} {}: {key} = {restored}, the preset has {value}",
                    preset.name
                );
                // The controller got the component state too.
                let param = plugin.param(key).unwrap();
                if param.hidden || param.bypass {
                    continue;
                }
                assert!(params.iter().any(|info| info.id == param.id), "{key}");
                let shown = instance.param_value(param.id);
                let expected = param.host_normalized(*value);
                assert!(
                    (shown - expected).abs() < 1e-6,
                    "{project} {}: the controller shows {key} at {shown}, not {expected}",
                    preset.name
                );
            }
        }
        eprintln!(
            "{project}: {} .vstpreset files loaded through PresetFile::loadPreset",
            plugin.presets.len()
        );
    }
}

#[test]
fn a_vstpreset_of_another_class_is_refused() {
    let Some(bundle) = common::native_bundle("gain", "Nova Gain", "vst3") else {
        return;
    };
    let mut plugin = example("gain");
    let mut instance = Vst3Instance::load(&bundle, Some(&plugin.vst3_class_id)).unwrap();
    plugin.vst3_class_id = "00000000000000000000000000000001".into();
    let file = vstpreset::write(&plugin, &plugin.presets[0]);
    assert!(instance.load_preset_file(&file).is_err());
}

#[test]
fn a_vst3_plugins_programs_and_preset_files_load_through_the_shared_interface() {
    use nova_plugin_host::{HostedPlugin, PresetRef};

    let Some((project, name)) = EXAMPLES.first() else {
        return;
    };
    let Some(bundle) = common::native_bundle(project, name, "vst3") else {
        return;
    };
    let plugin = example(project);
    let mut instance = Vst3Instance::load(&bundle, Some(&plugin.vst3_class_id)).unwrap();
    // Its programs are the plugin's own presets.
    let listed = HostedPlugin::presets(&mut instance);
    assert_eq!(listed.len(), plugin.presets.len(), "{listed:?}");
    assert!(listed.iter().all(|preset| preset.factory));
    let last = listed.len() - 1;
    assert_eq!(listed[last].preset, PresetRef::Program { index: last });
    instance.load_preset(&listed[last].preset).unwrap();
    // A preset file loads from its path.
    let preset = &plugin.presets[0];
    let path =
        std::env::temp_dir().join(format!("nova-{}-{}.vstpreset", project, std::process::id()));
    std::fs::write(&path, vstpreset::write(&plugin, preset)).unwrap();
    instance
        .load_preset(&PresetRef::File { path: path.clone() })
        .unwrap();
    let saved = component_state(&instance.save_state().unwrap());
    assert_eq!(saved["editor"]["nova"]["preset"], preset.key.as_str());
    let _ = std::fs::remove_file(&path);
    assert!(
        instance
            .load_preset(&PresetRef::Factory { number: 0 })
            .is_err()
    );
}
