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
    clippy::print_stderr,
    reason = "test helpers fail by panicking and report by printing, as the tests calling \
              them do (clippy.toml exempts only the tests)"
)]

use std::path::{Path, PathBuf};

use nova_export::{PluginExport, vstpreset};
use nova_plugin_host::vst3::Vst3Instance;

const EXAMPLES: [(&str, &str); 3] = [
    ("gain", "Nova Gain"),
    ("drive", "Nova Drive"),
    ("synth", "Nova Synth"),
];

fn native_bundle(project: &str, name: &str) -> Option<PathBuf> {
    let root = std::env::var_os("NOVA_PLUGINS_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/nova-plugins"),
        PathBuf::from,
    );
    let found = ["release", "debug"]
        .iter()
        .map(|profile| {
            root.join(project)
                .join("nova/plugins")
                .join(profile)
                .join("native")
                .join(format!("{name}.vst3"))
        })
        .find(|path| path.exists());
    if found.is_none() {
        eprintln!(
            "SKIP: no native VST3 of {project}: run `nova build -p nova_{} -t vst3 --backend vst3=native`",
            project.replace('-', "_")
        );
    }
    found
}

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
        let Some(bundle) = native_bundle(project, name) else {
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
    let Some(bundle) = native_bundle("gain", "Nova Gain") else {
        return;
    };
    let mut plugin = example("gain");
    let mut instance = Vst3Instance::load(&bundle, Some(&plugin.vst3_class_id)).unwrap();
    plugin.vst3_class_id = "00000000000000000000000000000001".into();
    let file = vstpreset::write(&plugin, &plugin.presets[0]);
    assert!(instance.load_preset_file(&file).is_err());
}
