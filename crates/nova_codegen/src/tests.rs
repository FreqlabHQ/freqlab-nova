use super::*;
use nova_manifest::nova_schema::param_id;

mod order;

#[test]
fn a_recorded_id_with_the_top_bit_set_explains_itself() {
    let manifest = NovaManifest::parse(MANIFEST).unwrap();
    let params = manifest.resolved_params().unwrap();
    let mut registry = Registry::default();
    registry
        .params
        .insert("time".into(), param_id("time") | 0x8000_0000);
    let error = registry.updated(&params).unwrap_err().to_string();
    assert!(error.contains("top bit"), "{error}");
}

const MANIFEST: &str = r#"
schema = 1
[plugin]
id = "com.test.delay"
name = "Test Delay"
vendor = "Test"
kind = "effect"
[ids]
au_manufacturer = "Test"
au_subtype = "TsDl"
vst3_component = "1f6c4e1e-0000-4000-8000-000000000001"
[[param]]
key = "time"
range = [1.0, 2000.0]
unit = "ms"
default = 350.0
[[param]]
key = "mode"
kind = "choice"
choices = ["Clean", "Tape \"warm\""]
[[signal]]
key = "output.spectrum"
kind = "fft"
bins = 256
"#;

fn setup(name: &str, manifest: &str) -> PluginPaths {
    let root = std::env::temp_dir().join(format!("nova-codegen-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src-plugin")).unwrap();
    std::fs::create_dir_all(root.join("src-gui/src")).unwrap();
    std::fs::write(root.join("src-plugin/plugin.toml"), manifest).unwrap();
    PluginPaths::from_crate_dir(&root.join("src-plugin"))
}

#[test]
fn generates_bindings_and_registry() {
    let manifest = NovaManifest::parse(MANIFEST).unwrap();
    let params = manifest.resolved_params().unwrap();
    let rust = generate_rust(&manifest, &params, &[], "nova_generated", &[]).unwrap();
    assert!(rust.contains(&format!(
        "pub const TIME: u32 = 0x{:08x};",
        param_id("time")
    )));
    assert!(rust.contains("pub const BYPASS: usize = 2;"));
    assert!(rust.contains(r#"choices: &["Clean", "Tape \"warm\""]"#));
    assert!(rust.contains("min: 1.0, max: 2000.0, default: 350.0"));
    assert!(rust.contains("SignalKind::Fft, source: \"output\", size: 256"));
    let ts = generate_typescript(&manifest, &params);
    assert!(ts.contains(r#""mode": { key: "mode""#));
    assert!(ts.contains(r#"choices: ["Clean", "Tape \"warm\""]"#));
    assert!(ts.contains("export type ParamKey = keyof typeof params;"));
    assert!(ts.contains("interface NovaRegister {"));
}

#[test]
fn curves_snaps_smoothing_and_inversion_reach_both_bindings() {
    let text = format!(
        "{MANIFEST}\n[[param]]\nkey = \"tone\"\ncurve = [[0, 20], [0.5, 1000], [1, 20000]]\ndefault = 1000.0\nsmoothing = \"multiplicative\"\ninverted = true\n[[param]]\nkey = \"division\"\nrange = [0.0, 1000.0]\nsnap = [125.0, 250.0]\nsmoothing = \"linear\"\n"
    );
    let manifest = NovaManifest::parse(&text).unwrap();
    let params = manifest.resolved_params().unwrap();
    let rust = generate_rust(&manifest, &params, &[], "nova_generated", &[]).unwrap();
    assert!(rust.contains(
        "taper: Taper::Curve, skew: 1.0, step: 0.0, snap: &[], curve: &[(0.0, 20.0), (0.5, 1000.0), (1.0, 20000.0)]"
    ));
    assert!(rust.contains("smoothing: Smoothing::Multiplicative, inverted: true"));
    assert!(rust.contains("snap: &[125.0, 250.0], curve: &[]"));
    assert!(rust.contains("smoothing: Smoothing::Linear, inverted: false"));
    let ts = generate_typescript(&manifest, &params);
    assert!(ts.contains(r#"taper: "curve""#));
    assert!(ts.contains("curve: [[0, 20], [0.5, 1000], [1, 20000]], inverted: true }"));
    assert!(ts.contains("snap: [125, 250] }"));
}

#[test]
fn a_meter_reaches_the_rust_bindings() {
    let text = format!(
        "{MANIFEST}\n[[param]]\nkey = \"reduction\"\nrange = [-30.0, 0.0]\ndefault = 0.0\nunit = \"dB\"\nreadonly = true\nmeter = \"gain-reduction\"\n"
    );
    let manifest = NovaManifest::parse(&text).unwrap();
    let params = manifest.resolved_params().unwrap();
    let rust = generate_rust(&manifest, &params, &[], "nova_generated", &[]).unwrap();
    assert!(
        rust.contains("meter: Some(crate::__nova_plugin::params::MeterKind::GainReduction) },")
    );
    assert!(rust.contains("key: \"time\""));
    assert_eq!(
        rust.matches("meter: None }").count(),
        3,
        "time, mode and bypass"
    );
}

#[test]
fn param_arrays_expand_and_generate_index_arrays() {
    let text = format!(
        "{MANIFEST}\n[[param]]\nkey = \"band_gain\"\nname = \"Band {{n}} Gain\"\nrange = [-12.0, 12.0]\ndefault = 0.0\nunit = \"dB\"\ncount = 3\n"
    );
    let manifest = NovaManifest::parse(&text).unwrap();
    assert_eq!(
        manifest.param_arrays[0].keys,
        ["band_gain_1", "band_gain_2", "band_gain_3"]
    );
    let params = manifest.resolved_params().unwrap();
    let second = params.iter().find(|p| p.key == "band_gain_2").unwrap();
    assert_eq!(second.name, "Band 2 Gain");
    let rust = generate_rust(&manifest, &params, &[], "nova_generated", &[]).unwrap();
    let first = params.iter().position(|p| p.key == "band_gain_1").unwrap();
    assert!(rust.contains(&format!(
        "pub const BAND_GAIN: [usize; 3] = [{}, {}, {}];",
        first,
        first + 1,
        first + 2
    )));
    assert!(rust.contains(&format!(
        "pub const BAND_GAIN: [u32; 3] = [0x{:08x},",
        param_id("band_gain_1")
    )));
    let ts = generate_typescript(&manifest, &params);
    assert!(ts.contains(r#""band_gain": ["band_gain_1", "band_gain_2", "band_gain_3"],"#));
    let bad = text.replace("count = 3", "count = 0");
    assert!(NovaManifest::parse(&bad).is_err());
}

#[test]
fn the_editor_kind_and_keyboard_default_are_generated_as_enums() {
    let manifest = NovaManifest::parse(MANIFEST).unwrap();
    let params = manifest.resolved_params().unwrap();
    let rust = generate_rust(&manifest, &params, &[], "nova_generated", &[]).unwrap();
    let option = manifest.ui.option.as_str();
    let variant = match option {
        "dom" => "Dom",
        "r3f-hybrid" => "R3fHybrid",
        "r3f-full" => "R3fFull",
        "native" => "Native",
        _ => "None",
    };
    assert!(rust.contains(&format!("option: UiOption::{variant},")));
    assert!(rust.contains("keyboard: UiKeyboard::Host,"));
    // The editor reads the same values as text: the TypeScript side keeps the spelling.
    let ts = generate_typescript(&manifest, &params);
    assert!(ts.contains(&format!("option: \"{option}\"")), "{ts}");

    let text = format!("{MANIFEST}\n[ui]\noption = \"none\"\nkeyboard = \"js\"\n");
    let manifest = NovaManifest::parse(&text).unwrap();
    let params = manifest.resolved_params().unwrap();
    let rust = generate_rust(&manifest, &params, &[], "nova_generated", &[]).unwrap();
    assert!(rust.contains("option: UiOption::None,"));
    assert!(rust.contains("keyboard: UiKeyboard::Js,"));
}

#[test]
fn note_names_and_mpe_are_generated() {
    let text = format!(
        "{MANIFEST}\n[[note_name]]\nkey = 36\nname = \"Kick\"\n\n[[note_name]]\nkey = 38\nname = \"Snare\"\nchannel = 9\n"
    );
    let manifest = NovaManifest::parse(&text).unwrap();
    let params = manifest.resolved_params().unwrap();
    let rust = generate_rust(&manifest, &params, &[], "nova_generated", &[]).unwrap();
    assert!(rust.contains("NoteName { name: \"Kick\", port: -1, key: 36, channel: -1 }"));
    assert!(rust.contains("key: 38, channel: 9 }"));
    assert!(rust.contains("note_names: NOTE_NAMES,"));
    assert!(rust.contains("mpe: false,"));
    assert!(rust.contains("midi_channels: 1,"));
    let twice = format!("{text}\n[[note_name]]\nkey = 36\nname = \"Kick 2\"\n");
    assert!(NovaManifest::parse(&twice).is_err(), "same key named twice");
}

#[test]
fn bus_defaults_bus_configs_and_discrete_layouts_are_generated() {
    let text = format!(
        "{MANIFEST}\n[[bus]]\nkey = \"sc\"\nname = \"SC\"\ndirection = \"input\"\nchannels = 3\ndefault_active = false\n\n[[bus]]\nkey = \"out2\"\nname = \"Out 2\"\ndirection = \"output\"\nlayout = \"6.1\"\n\n[audio]\nlayouts = [\"stereo\", \"discrete-10\"]\nbus_configs = [{{ name = \"All\" }}, {{ name = \"Main\", inputs = 0, outputs = 0 }}]\n"
    );
    let manifest = NovaManifest::parse(&text).unwrap();
    let params = manifest.resolved_params().unwrap();
    let rust = generate_rust(&manifest, &params, &[], "nova_generated", &[]).unwrap();
    assert!(rust.contains(
        "channels: 3, layout: &crate::__nova_plugin::ChannelLayout { name: \"discrete-3\", channels: 3, kind: crate::__nova_plugin::LayoutKind::Discrete }, default_active: false }"
    ));
    assert!(rust.contains("kind: crate::__nova_plugin::LayoutKind::Surround(&[0, 1, 2, 3, 4, 5, 8]) }, default_active: true }"));
    assert!(rust.contains(
        "name: \"discrete-10\", channels: 10, kind: crate::__nova_plugin::LayoutKind::Discrete"
    ));
    assert!(
        rust.contains("crate::__nova_plugin::BusConfig { name: \"All\", inputs: 1, outputs: 1 },")
    );
    assert!(
        rust.contains("crate::__nova_plugin::BusConfig { name: \"Main\", inputs: 0, outputs: 0 },")
    );
    assert!(rust.contains("bus_configs: BUS_CONFIGS,"));
    // Without bus_configs the list stays empty (one set with every bus at runtime).
    let plain = NovaManifest::parse(MANIFEST).unwrap();
    let rust = generate_rust(
        &plain,
        &plain.resolved_params().unwrap(),
        &[],
        "nova_generated",
        &[],
    )
    .unwrap();
    assert!(rust.contains("pub static BUS_CONFIGS: &[crate::__nova_plugin::BusConfig] = &[\n];"));
}

#[test]
fn presets_are_validated_and_generated() {
    let paths = setup("presets", MANIFEST);
    std::fs::create_dir_all(&paths.presets).unwrap();
    std::fs::write(
        paths.presets.join("slap.json"),
        r#"{ "name": "Slap \"back\"", "category": "delay", "params": { "time": 120 }, "data": { "tap": [1, 2] } }"#,
    )
    .unwrap();
    let report = sync(&paths, Mode::Write).unwrap();
    assert!(report.rust.contains("PRESETS"));
    assert!(report.rust.contains(r#"load_key: c"slap""#));
    // The presets are inside the module (before its last brace).
    assert!(report.rust.trim_end().ends_with('}'));
    assert!(report.rust.find("PRESET_DESCRIPTORS").unwrap() < report.rust.rfind('}').unwrap());
    let ts = std::fs::read_to_string(paths.typescript.as_ref().unwrap()).unwrap();
    assert!(ts.contains(r#"key: "slap""#) && ts.contains(r#"data: {"tap":[1,2]}"#));

    let manifest = NovaManifest::parse(MANIFEST).unwrap();
    let params = manifest.resolved_params().unwrap();
    std::fs::write(
        paths.presets.join("bad.json"),
        r#"{ "name": "Bad", "params": { "nope": 1 } }"#,
    )
    .unwrap();
    assert!(
        read_presets(&paths.presets, &manifest, &params)
            .unwrap_err()
            .to_string()
            .contains("unknown parameter")
    );
    std::fs::write(
        paths.presets.join("bad.json"),
        r#"{ "name": "Bad", "params": { "time": 99999 } }"#,
    )
    .unwrap();
    assert!(
        read_presets(&paths.presets, &manifest, &params)
            .unwrap_err()
            .to_string()
            .contains("outside")
    );
    std::fs::remove_file(paths.presets.join("bad.json")).unwrap();
    std::fs::write(paths.presets.join("bad name!.json"), r#"{ "name": "X" }"#).unwrap();
    assert!(read_presets(&paths.presets, &manifest, &params).is_err());
}

#[test]
fn sync_writes_then_checks_clean() {
    let paths = setup("sync", MANIFEST);
    assert!(sync(&paths, Mode::Check).is_err(), "nothing written yet");
    let report = sync(&paths, Mode::Write).unwrap();
    assert_eq!(report.changed.len(), 2);
    let report = sync(&paths, Mode::Check).unwrap();
    assert!(report.changed.is_empty());
    let lock = std::fs::read_to_string(&paths.registry).unwrap();
    assert!(lock.contains(&format!("time = 0x{:08x}", param_id("time"))));
    assert!(lock.contains("bypass = "));
}

#[test]
fn crlf_checkouts_of_current_files_check_clean() {
    let paths = setup("crlf", MANIFEST);
    sync(&paths, Mode::Write).unwrap();
    let mut files = vec![paths.registry.clone()];
    files.extend(paths.typescript.clone());
    for path in files {
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, text.replace('\n', "\r\n")).unwrap();
    }
    assert!(sync(&paths, Mode::Check).unwrap().changed.is_empty());
}

#[test]
fn removed_params_are_retired_and_cant_come_back() {
    let paths = setup("retire", MANIFEST);
    sync(&paths, Mode::Write).unwrap();
    let without_time = MANIFEST.replace(
        "[[param]]\nkey = \"time\"\nrange = [1.0, 2000.0]\nunit = \"ms\"\ndefault = 350.0\n",
        "",
    );
    std::fs::write(&paths.manifest, &without_time).unwrap();
    let report = sync(&paths, Mode::Write).unwrap();
    assert_eq!(report.retired, vec!["time".to_string()]);
    let lock = Registry::parse(&std::fs::read_to_string(&paths.registry).unwrap()).unwrap();
    assert!(lock.retired.contains_key("time"));
    std::fs::write(&paths.manifest, MANIFEST).unwrap();
    let error = sync(&paths, Mode::Write).unwrap_err().to_string();
    assert!(error.contains("retired"), "{error}");
}

#[test]
fn edited_registry_ids_are_rejected() {
    let manifest = NovaManifest::parse(MANIFEST).unwrap();
    let params = manifest.resolved_params().unwrap();
    let mut registry = Registry::default();
    registry.params.insert("time".into(), 1234);
    assert!(
        registry
            .updated(&params)
            .unwrap_err()
            .to_string()
            .contains("permanent")
    );
    let mut collision = Registry::default();
    collision.retired.insert("old".into(), param_id("time"));
    assert!(
        collision
            .updated(&params)
            .unwrap_err()
            .to_string()
            .contains("same ID")
    );
}

#[test]
fn colliding_constant_names_are_rejected() {
    let text = format!(
        "{MANIFEST}\n[[param]]\nkey = \"a-b\"\nrange = [0.0, 1.0]\n[[param]]\nkey = \"a_b\"\nrange = [0.0, 1.0]\n"
    );
    let manifest = NovaManifest::parse(&text).unwrap();
    let params = manifest.resolved_params().unwrap();
    assert!(
        generate_rust(&manifest, &params, &[], "nova_generated", &[])
            .unwrap_err()
            .to_string()
            .contains("A_B")
    );
}

#[test]
fn array_and_param_constants_and_choice_enums_must_not_collide() {
    // `count = 2` makes the array constant STEP; a param `step` would too.
    let text = format!(
        "{MANIFEST}\n[[param]]\nkey = \"step\"\nrange = [0.0, 1.0]\ncount = 2\n[[param]]\nkey = \"step\"\nrange = [0.0, 1.0]\n"
    );
    // The manifest refuses a duplicate key outright only if the expansion collides; here
    // step_1/step_2 and step are distinct keys, so codegen must catch the constants.
    let manifest = NovaManifest::parse(&text).unwrap();
    let params = manifest.resolved_params().unwrap();
    let error = generate_rust(&manifest, &params, &[], "nova_generated", &[])
        .unwrap_err()
        .to_string();
    assert!(error.contains("STEP"), "{error}");

    let text = format!(
        "{MANIFEST}\n[[param]]\nkey = \"osc_1\"\nkind = \"choice\"\nchoices = [\"A\", \"B\"]\n[[param]]\nkey = \"osc1\"\nkind = \"choice\"\nchoices = [\"A\", \"B\"]\n"
    );
    let manifest = NovaManifest::parse(&text).unwrap();
    let params = manifest.resolved_params().unwrap();
    let error = generate_rust(&manifest, &params, &[], "nova_generated", &[])
        .unwrap_err()
        .to_string();
    assert!(error.contains("choice::Osc1"), "{error}");
}

#[test]
fn remote_pages_use_the_resolved_host_id() {
    let text = format!(
        "{MANIFEST}\n[[param]]\nkey = \"gain\"\nrange = [0.0, 1.0]\nhost_id = 7\n[[remote_page]]\nname = \"Main\"\nparams = [\"gain\", \"time\"]\n"
    );
    let manifest = NovaManifest::parse(&text).unwrap();
    let params = manifest.resolved_params().unwrap();
    let rust = generate_rust(&manifest, &params, &[], "nova_generated", &[]).unwrap();
    let page = rust
        .lines()
        .find(|line| line.contains("RemoteControlsPage {"))
        .unwrap();
    assert!(
        page.contains(&format!("params: [0x00000007, 0x{:08x}", param_id("time"))),
        "{page}"
    );
}

#[test]
fn remote_page_ids_hash_the_page_key() {
    let text = format!(
        "{MANIFEST}\n[[remote_page]]\nname = \"Main\"\nparams = [\"time\"]\n[[remote_page]]\nkey = \"fx\"\nname = \"Effects\"\nparams = [{{ param = \"time\", label = \"T\", range = [10.0, 100.0] }}]\n"
    );
    let manifest = NovaManifest::parse(&text).unwrap();
    let params = manifest.resolved_params().unwrap();
    let rust = generate_rust(&manifest, &params, &[], "nova_generated", &[]).unwrap();
    let pages: Vec<&str> = rust
        .lines()
        .filter(|line| line.contains("RemoteControlsPage {"))
        .collect();
    assert!(
        pages[0].contains(&format!("id: 0x{:08x}", param_id("Main"))),
        "{}",
        pages[0]
    );
    assert!(
        pages[1].contains(&format!("id: 0x{:08x}", param_id("fx"))),
        "{}",
        pages[1]
    );
}

#[test]
fn preset_tags_come_from_the_mediabay_vocabulary_or_plugin_toml() {
    let paths = setup("preset-tags", MANIFEST);
    std::fs::create_dir_all(&paths.presets).unwrap();
    let preset = paths.presets.join("p.json");
    let manifest = NovaManifest::parse(MANIFEST).unwrap();
    let params = manifest.resolved_params().unwrap();

    std::fs::write(&preset, r#"{ "name": "P", "tags": ["Warm", "Analog"] }"#).unwrap();
    let presets = read_presets(&paths.presets, &manifest, &params).unwrap();
    assert_eq!(presets[0].tags, ["Warm", "Analog"]);
    assert_eq!(presets[0].author, "Test", "the vendor by default");
    let rust = generate_rust(&manifest, &params, &presets, "nova_generated", &[]).unwrap();
    assert!(
        rust.contains(r#"creator: c"Test", tags: &[c"Warm", c"Analog"]"#),
        "{rust}"
    );

    std::fs::write(&preset, r#"{ "name": "P", "tags": ["Gritty"] }"#).unwrap();
    let error = read_presets(&paths.presets, &manifest, &params)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("Gritty") && error.contains("[presets] tags"),
        "{error}"
    );
    std::fs::write(&preset, r#"{ "name": "P", "tags": ["Warm", "Warm"] }"#).unwrap();
    assert!(
        read_presets(&paths.presets, &manifest, &params)
            .unwrap_err()
            .to_string()
            .contains("twice")
    );

    let custom = NovaManifest::parse(&format!(
        "{MANIFEST}\n[presets]\nauthor = \"Sound Team\"\ntags = [\"Gritty\"]\n"
    ))
    .unwrap();
    std::fs::write(&preset, r#"{ "name": "P", "tags": ["Gritty"] }"#).unwrap();
    let presets = read_presets(&paths.presets, &custom, &params).unwrap();
    assert_eq!(presets[0].author, "Sound Team");
    std::fs::write(&preset, r#"{ "name": "P", "author": "Ann" }"#).unwrap();
    assert_eq!(
        read_presets(&paths.presets, &custom, &params).unwrap()[0].author,
        "Ann"
    );
}

#[test]
fn nul_in_preset_text_is_rejected() {
    let paths = setup("preset-nul", MANIFEST);
    std::fs::create_dir_all(&paths.presets).unwrap();
    let manifest = NovaManifest::parse(MANIFEST).unwrap();
    let params = manifest.resolved_params().unwrap();
    for field in ["category", "description", "author"] {
        std::fs::write(
            paths.presets.join("p.json"),
            format!(r#"{{ "name": "P", "{field}": "a\u0000b" }}"#),
        )
        .unwrap();
        let error = read_presets(&paths.presets, &manifest, &params)
            .unwrap_err()
            .to_string();
        assert!(error.contains(field) && error.contains("NUL"), "{error}");
    }
}

#[cfg(unix)]
#[test]
fn an_unreadable_params_lock_is_an_error_not_a_fresh_registry() {
    let paths = setup("lock-unreadable", MANIFEST);
    sync(&paths, Mode::Write).unwrap();
    // A directory in its place: reading fails with something other than NotFound.
    std::fs::remove_file(&paths.registry).unwrap();
    std::fs::create_dir(&paths.registry).unwrap();
    let error = sync(&paths, Mode::Write).unwrap_err().to_string();
    assert!(error.contains("failed to read"), "{error}");
    assert!(paths.registry.is_dir(), "left as it was");
}

#[test]
fn a_bundle_gets_a_module_per_plugin_and_files_beside_each() {
    let root = std::env::temp_dir().join(format!("nova-codegen-bundle-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let crate_dir = root.join("src-plugin");
    std::fs::create_dir_all(root.join("src-gui/src")).unwrap();
    std::fs::create_dir_all(&crate_dir).unwrap();
    std::fs::write(
        crate_dir.join("plugin.toml"),
        "schema = 1\n[bundle]\nname = \"Pair\"\nid = \"com.test.pair\"\nplugins = [\"one\", \"two\"]\n",
    )
    .unwrap();
    for name in ["one", "two"] {
        std::fs::create_dir_all(crate_dir.join(name)).unwrap();
        std::fs::write(crate_dir.join(name).join("plugin.toml"), MANIFEST).unwrap();
    }
    let plugins = PluginPaths::for_crate(&crate_dir).unwrap();
    assert_eq!(plugins.len(), 2);
    assert_eq!(plugins[1].0.as_deref(), Some("two"));
    assert_eq!(plugins[1].1.registry, crate_dir.join("two/params.lock"));
    assert_eq!(
        plugins[1].1.typescript.as_deref(),
        Some(root.join("src-gui/src/nova.two.generated.ts").as_path())
    );

    // New plugins: check mode lists every stale file, write mode writes them.
    let error = sync_crate(&crate_dir, Mode::Check).unwrap_err().to_string();
    assert!(
        error.contains("one: ") && error.contains("two: "),
        "{error}"
    );
    let report = sync_crate(&crate_dir, Mode::Write).unwrap();
    assert_eq!(report.changed.len(), 4);
    assert!(crate_dir.join("one/params.lock").is_file());
    assert!(root.join("src-gui/src/nova.one.generated.ts").is_file());
    assert!(report.rust.contains("pub mod nova_generated {\n"));
    assert!(report.rust.contains("pub mod one {"));
    assert!(report.rust.contains("pub mod two {"));
    assert_eq!(report.rust.matches("pub mod nova_generated").count(), 1);
    // Up to date now.
    let again = sync_crate(&crate_dir, Mode::Check).unwrap();
    assert!(again.changed.is_empty());
    assert_eq!(again.rust, report.rust);

    // A single-plugin crate keeps its bindings at the top of nova_generated.
    let paths = setup("bundle-single", MANIFEST);
    let single_crate = paths.manifest.parent().unwrap().to_path_buf();
    let single = sync_crate(&single_crate, Mode::Write).unwrap();
    assert!(single.rust.contains("pub mod nova_generated {"));
    assert!(single.rust.contains("pub static PARAMS"));
    assert!(!single.rust.contains("pub mod one"));
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(single_crate.parent().unwrap());
}

#[test]
fn midi_maps_and_learn_are_generated_with_parameter_indices() {
    let text = format!(
        "{MANIFEST}\n[midi]\ninput = true\nlearn = true\n\n[[midi_map]]\nparam = \"mode\"\ncontroller = \"cc71\"\nchannel = 2\n\n[[midi_map]]\nparam = \"time\"\ncontroller = \"pitch-bend\"\n\n[[midi_map]]\nparam = \"mode\"\ncontroller = \"assignable-1-20\"\n"
    );
    let manifest = NovaManifest::parse(&text).unwrap();
    let params = manifest.resolved_params().unwrap();
    let rust = generate_rust(&manifest, &params, &[], "nova_generated", &[]).unwrap();
    let index = |key: &str| params.iter().position(|param| param.key == key).unwrap();
    assert!(rust.contains(&format!(
        "MidiMapEntry {{ param: {}, channel: Some(2), controller: crate::__nova_plugin::MidiController::Cc(71) }}",
        index("mode")
    )));
    assert!(rust.contains(&format!(
        "MidiMapEntry {{ param: {}, channel: None, controller: crate::__nova_plugin::MidiController::PitchBend }}",
        index("time")
    )));
    assert!(rust.contains(&format!(
        "MidiMapEntry {{ param: {}, channel: None, controller: crate::__nova_plugin::MidiController::Assignable {{ bank: 1, index: 20 }} }}",
        index("mode")
    )));
    assert!(rust.contains("midi_learn: true,"));
    assert!(rust.contains("midi_map: MIDI_MAP,"));
}

#[test]
fn keyswitches_are_generated_with_short_names_and_ranges() {
    let text = format!(
        "{MANIFEST}\n[midi]\ninput = true\n\n[[keyswitch]]\nname = \"Staccatissimo\"\nkey = 24\n\n[[keyswitch]]\nname = \"Legato\"\nshort_name = \"Leg\"\nkey = 25\nkey_max = 27\n"
    );
    let manifest = NovaManifest::parse(&text).unwrap();
    let params = manifest.resolved_params().unwrap();
    let rust = generate_rust(&manifest, &params, &[], "nova_generated", &[]).unwrap();
    assert!(rust.contains(
        "Keyswitch { name: \"Staccatissimo\", short_name: \"Staccati\", key_min: 24, key_max: 24 }"
    ));
    assert!(
        rust.contains(
            "Keyswitch { name: \"Legato\", short_name: \"Leg\", key_min: 25, key_max: 27 }"
        )
    );
    assert!(rust.contains("keyswitches: KEYSWITCHES,"));
    let backwards = format!("{text}\n[[keyswitch]]\nname = \"Bad\"\nkey = 30\nkey_max = 29\n");
    assert!(NovaManifest::parse(&backwards).is_err());
}

#[test]
fn bindings_are_one_module_with_the_presets_inside() {
    let manifest = NovaManifest::parse(MANIFEST).unwrap();
    let params = manifest.resolved_params().unwrap();
    for module in ["nova_generated", "trim"] {
        let rust = generate_rust(&manifest, &params, &[], module, &[]).unwrap();
        let header = format!(
            "// Generated by nova_codegen from plugin.toml. Do not edit.\n#[allow(dead_code, missing_docs, clippy::all, reason = \"generated: a plugin uses the items it needs\")]\npub mod {module} {{\n"
        );
        assert!(rust.starts_with(&header), "{rust}");
        // The preset tables are the module's last items, after `PLUGIN`, which names them.
        let plugin = rust.find("pub static PLUGIN: PluginInfo").unwrap();
        let presets = rust.find("pub static PRESETS:").unwrap();
        assert!(plugin < presets);
        assert!(rust.ends_with("pub static PRESET_DESCRIPTORS: &[crate::__nova_plugin::__private::PresetDescriptor] = &[\n];\n}\n"));
        assert_eq!(
            rust.matches("pub mod ").count(),
            5,
            "the module, param, param_index, choice and bus"
        );
    }
}

#[test]
fn an_empty_remote_slot_is_not_parameter_zero() {
    let text = format!(
        "{MANIFEST}\n[[param]]\nkey = \"gain\"\nrange = [0.0, 1.0]\nhost_id = 0\n[[remote_page]]\nname = \"Main\"\nparams = [\"gain\", \"\", \"time\"]\n"
    );
    let manifest = NovaManifest::parse(&text).unwrap();
    let params = manifest.resolved_params().unwrap();
    let rust = generate_rust(&manifest, &params, &[], "nova_generated", &[]).unwrap();
    let page = rust
        .lines()
        .find(|line| line.contains("RemoteControlsPage {"))
        .unwrap();
    let empty = "crate::__nova_plugin::__private::RemoteControlsPage::EMPTY_SLOT";
    let expected = format!(
        "params: [0x00000000, {empty}, 0x{:08x}, {empty}, {empty}, {empty}, {empty}, {empty}] }},",
        param_id("time")
    );
    assert!(page.ends_with(&expected), "{page}");
}

#[test]
fn choice_text_is_escaped_into_the_enum_docs() {
    let manifest = NovaManifest::parse(MANIFEST).unwrap();
    let params = manifest.resolved_params().unwrap();
    let rust = generate_rust(&manifest, &params, &[], "nova_generated", &[]).unwrap();
    assert!(
        rust.contains("    #[doc = \"`mode`: Clean, Tape \\\"warm\\\".\"]\n"),
        "{rust}"
    );
}

#[test]
fn a_preset_gives_stepped_parameters_whole_numbers() {
    let paths = setup("preset-whole", MANIFEST);
    std::fs::create_dir_all(&paths.presets).unwrap();
    let manifest = NovaManifest::parse(MANIFEST).unwrap();
    let params = manifest.resolved_params().unwrap();
    std::fs::write(
        paths.presets.join("p.json"),
        r#"{ "name": "P", "params": { "mode": 0.5 } }"#,
    )
    .unwrap();
    let error = read_presets(&paths.presets, &manifest, &params)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("mode = 0.5 must be a whole number"),
        "{error}"
    );
    std::fs::write(
        paths.presets.join("p.json"),
        r#"{ "name": "P", "params": { "mode": 1, "time": 120.5 } }"#,
    )
    .unwrap();
    let presets = read_presets(&paths.presets, &manifest, &params).unwrap();
    assert_eq!(
        presets[0].params,
        [("mode".to_string(), 1.0), ("time".to_string(), 120.5)]
    );
}

#[test]
fn a_build_script_watches_only_paths_that_exist() {
    let paths = setup("watched", MANIFEST);
    let crate_dir = paths.manifest.parent().unwrap().to_path_buf();
    sync(&paths, Mode::Write).unwrap();
    let typescript = paths.typescript.clone().unwrap();
    // No presets folder: the crate directory stands in, so adding one reruns the script.
    assert_eq!(
        paths.watched(),
        [
            paths.manifest.clone(),
            paths.registry.clone(),
            crate_dir,
            typescript.clone(),
        ]
    );
    assert!(paths.watched().iter().all(|path| path.exists()));

    std::fs::create_dir(&paths.presets).unwrap();
    assert_eq!(
        paths.watched(),
        [
            paths.manifest.clone(),
            paths.registry.clone(),
            paths.presets,
            typescript,
        ]
    );
}

#[test]
fn a_bundle_member_without_presets_watches_its_own_folder() {
    let crate_dir = std::env::temp_dir().join(format!(
        "nova-codegen-watched-member-{}/src-plugin",
        std::process::id()
    ));
    let paths = PluginPaths::for_member(&crate_dir, "trim");
    assert!(paths.watched().contains(&crate_dir.join("trim")));
    assert!(!paths.watched().contains(&paths.presets));
}

#[test]
fn unchanged_bindings_are_not_rewritten() {
    let paths = setup("write-if-changed", MANIFEST);
    let output = paths.manifest.with_file_name(RUST_FILE);
    write_if_changed(&output, "pub mod a {}\n").unwrap();
    let long_ago = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
    std::fs::File::options()
        .write(true)
        .open(&output)
        .unwrap()
        .set_modified(long_ago)
        .unwrap();
    let modified = || std::fs::metadata(&output).unwrap().modified().unwrap();

    write_if_changed(&output, "pub mod a {}\n").unwrap();
    assert_eq!(modified(), long_ago);

    write_if_changed(&output, "pub mod b {}\n").unwrap();
    assert_ne!(modified(), long_ago);
    assert_eq!(std::fs::read_to_string(&output).unwrap(), "pub mod b {}\n");
}

#[test]
fn the_profile_directory_is_found_in_either_cargo_layout() {
    let profile = Path::new("/work/build/app/target/debug");
    for out_dir in [
        "/work/build/app/target/debug/build/nova_gain/567e84c0fefcad15/out",
        "/work/build/app/target/debug/build/nova_gain-567e84c0fefcad15/out",
    ] {
        assert_eq!(profile_dir(Path::new(out_dir)), Some(profile), "{out_dir}");
    }
}
