//! Golden files for the examples, and the port rules on a plugin.toml written here.
//! `NOVA_UPDATE_LV2_GOLDEN=1` rewrites the golden files.

use std::path::{Path, PathBuf};

use super::*;

fn example(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples")
        .join(name)
        .join("src-plugin")
}

fn golden(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name)
}

/// Compares `files` with the golden files `<example>-<file>`, or rewrites them.
fn check_golden(example: &str, files: &[File]) {
    let update = std::env::var_os("NOVA_UPDATE_LV2_GOLDEN").is_some();
    for (name, text) in files {
        let path = golden(&format!("{example}-{name}"));
        if update {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            continue;
        }
        let expected = std::fs::read_to_string(&path).unwrap_or_else(|_| {
            panic!(
                "{} is missing; run with NOVA_UPDATE_LV2_GOLDEN=1",
                path.display()
            )
        });
        assert_eq!(
            text.replace("\r\n", "\n"),
            expected.replace("\r\n", "\n"),
            "{} differs; run with NOVA_UPDATE_LV2_GOLDEN=1 if that is intended",
            path.display()
        );
    }
}

/// The plugin node of `uri` in `text`, up to its last port.
fn plugin_node<'a>(text: &'a str, uri: &str) -> &'a str {
    let start = text
        .find(&format!("<{uri}>\n    a lv2:Plugin"))
        .unwrap_or_else(|| panic!("no plugin {uri}:\n{text}"));
    let end = start + text[start..].find("\n    ] .").unwrap();
    &text[start..end]
}

#[test]
fn the_gain_example_is_a_plugin_per_layout_with_surround_groups() {
    let files = crate_bundle_files(&example("gain"), "nova-gain.so", None).unwrap();
    assert_eq!(files[0].0, "manifest.ttl");
    assert_eq!(files[1].0, "nova-gain.ttl");
    let uri = "https://freqlab.com/plugins/nova-gain";
    let manifest = &files[0].1;
    for variant in [
        "",
        "#mono",
        "#5.1",
        "#7.1.4",
        "#ambisonic-1",
        "#discrete-10",
    ] {
        assert!(
            manifest.contains(&format!("<{uri}{variant}>\n    a lv2:Plugin")),
            "{variant}"
        );
    }
    let text = &files[1].1;
    let main = plugin_node(text, uri);
    assert!(main.contains("doap:name \"Nova Gain\" ;"));
    assert!(main.contains(&format!("pg:mainInput <{uri}#audio-in>")));
    assert!(main.contains("lv2:symbol \"in_l\""));
    let surround = plugin_node(text, &format!("{uri}#5.1"));
    assert!(surround.contains("doap:name \"Nova Gain (5.1)\" ;"));
    assert!(surround.contains(&format!("pg:mainOutput <{uri}#5.1-audio-out>")));
    assert!(surround.contains("lv2:symbol \"out_lfe\""));
    assert!(surround.contains("lv2:designation pg:lowFrequencyEffects"));
    assert!(text.contains(&format!(
        "<{uri}#5.1-audio-in>\n    a pg:FivePointOneGroup , pg:InputGroup ;"
    )));
    assert!(text.contains(&format!(
        "<{uri}#5.1-audio-out>\n    a pg:FivePointOneGroup , pg:OutputGroup ;"
    )));
    assert!(text.contains(&format!("pg:source <{uri}#5.1-audio-in>")));
    // Parameters keep their indices in every layout; audio follows them.
    let gain_port = |node: &str| node.contains("lv2:index 5 ;\n        lv2:symbol \"gain\"");
    assert!(gain_port(main) && gain_port(surround));
    // One UI, which every variant names.
    assert_eq!(files[2].0, "nova-gain-ui.ttl");
    for variant in ["", "#mono", "#5.1"] {
        assert!(
            manifest.contains(&format!(
                "<{uri}{variant}>\n    a lv2:Plugin ;\n    lv2:binary <nova-gain.so> ;\n    \
                 rdfs:seeAlso <nova-gain.ttl> , <nova-gain-ui.ttl> ;\n    ui:ui <{uri}#ui> ."
            )),
            "{variant}: {manifest}"
        );
    }
    assert_eq!(manifest.matches("a ui:X11UI").count(), 1, "{manifest}");
    check_golden("gain", &files);
}

#[test]
fn the_synth_example_has_an_optional_second_output_and_binds_its_controller() {
    let files = crate_bundle_files(&example("synth"), "nova-synth.so", None).unwrap();
    let description = &files[1].1;
    assert!(description.contains("lv2:InstrumentPlugin"));
    assert!(description.contains("atom:supports midi:MidiEvent , time:Position"));
    assert!(description.contains("pg:group <https://freqlab.com/plugins/nova-synth#group-osc>"));
    assert!(description.contains("midi:binding [ a midi:Controller ; midi:controllerNumber 71 ]"));
    assert!(description.contains("lv2:symbol \"dry_l\""));
    assert!(description.contains("lv2:portProperty lv2:connectionOptional"));
    assert!(
        !description.contains("pg:mainInput"),
        "an instrument has no main input"
    );
    check_golden("synth", &files);
}

#[test]
fn the_ducker_examples_side_chain_belongs_to_its_main_input() {
    let files = crate_bundle_files(&example("ducker"), "nova-ducker.so", None).unwrap();
    let uri = "https://freqlab.com/plugins/nova-ducker";
    let text = &files[1].1;
    let node = plugin_node(text, uri);
    assert!(node.contains("lv2:symbol \"sidechain_l\""));
    assert!(node.contains("lv2:portProperty lv2:isSideChain"));
    assert!(node.contains(&format!("pg:group <{uri}#bus-sidechain>")));
    assert!(text.contains(&format!(
        "<{uri}#bus-sidechain>\n    a pg:StereoGroup , pg:InputGroup ;\n    \
         lv2:symbol \"sidechain\" ;\n    lv2:name \"Sidechain\" ;\n    \
         pg:sideChainOf <{uri}#audio-in> ."
    )));
    assert!(text.contains("lv2:name \"Music In\""));
    let mono = plugin_node(text, &format!("{uri}#mono"));
    assert!(mono.contains(&format!("pg:group <{uri}#mono-bus-sidechain>")));
    check_golden("ducker", &files);
}

#[test]
fn the_wideners_configurations_become_plugins_named_by_input_and_output() {
    let files = crate_bundle_files(&example("widener"), "nova-widener.so", None).unwrap();
    let uri = "https://freqlab.com/plugins/nova-widener";
    let mono = plugin_node(&files[1].1, &format!("{uri}#mono-to-stereo"));
    assert!(mono.contains("doap:name \"Nova Widener (Mono to Stereo)\" ;"));
    assert!(mono.contains("lv2:symbol \"in\""));
    assert!(mono.contains("lv2:symbol \"out_r\""));
    check_golden("widener", &files);
}

/// A plugin written here: a removed parameter, a meter, labels, a nested group, a bus.
fn scratch_plugin(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"scratch\"\nversion = \"1.2.3\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("plugin.toml"),
        r#"schema = 1
[plugin]
id = "com.example.scratch"
name = "Scratch Pad"
vendor = "Example"
kind = "effect"
clap_features = ["compressor"]
[ids]
au_manufacturer = "Exmp"
au_subtype = "Scrt"
vst3_component = "1f6c4e1e-0000-4000-8000-000000000002"
lv2_uri = "urn:example:scratch"
[build]
lv2_bundle = "scratch_pad"
[audio]
layouts = ["stereo", "mono", "5.1"]
[lv2]
variants = ["5.1"]
[[group]]
key = "main"
name = "Main"
[[group]]
key = "inner"
name = "Inner"
parent = "main"
[[param]]
key = "threshold"
name = "Threshold Level Control"
range = [-60.0, 0.0]
unit = "dB"
group = "inner"
[[param]]
key = "mode"
kind = "int"
range = [0, 3]
labels = { 0 = "Off", 3 = "Max" }
[[param]]
key = "gr"
name = "Gain Reduction"
range = [0.0, 30.0]
readonly = true
unit = "dB"
[[param]]
key = "amount"
range = [0.0, 100.0]
unit = "%"
step = 5.0
[[bus]]
key = "sc"
name = "Side Chain"
direction = "input"
"#,
    )
    .unwrap();
    // "old" was released and removed; it keeps its port.
    let id = nova_manifest::nova_schema::param_id;
    let mut lock = String::from(
        "order = [\"threshold\", \"old\", \"bypass\", \"mode\", \"gr\", \"amount\"]\n[params]\n",
    );
    for key in ["threshold", "mode", "gr", "amount", "bypass"] {
        lock.push_str(&format!("{key} = 0x{:08x}\n", id(key)));
    }
    lock.push_str(&format!("[retired]\nold = 0x{:08x}\n", id("old")));
    std::fs::write(dir.join("params.lock"), lock).unwrap();
}

#[test]
fn removed_parameters_keep_their_ports_and_the_bypass_is_the_enabled_port() {
    let dir = std::env::temp_dir().join(format!("nova-lv2-gen-scratch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    scratch_plugin(&dir);
    let result = crate_bundle_files(&dir, "scratch_pad.so", None);
    let _ = std::fs::remove_dir_all(&dir);
    let files = result.unwrap();
    assert_eq!(files[1].0, "scratch_pad.ttl");
    let text = &files[1].1;
    let port = |index: u32| {
        let at = text
            .find(&format!("lv2:index {index} ;"))
            .unwrap_or_else(|| panic!("no port {index}:\n{text}"));
        let start = text[..at].rfind('[').unwrap();
        let end = at + text[at..].find("\n    ]").unwrap();
        text[start..end].to_string()
    };
    assert!(port(5).contains("\"threshold\""), "{}", port(5));
    assert!(port(5).contains("lv2:shortName \"Threshold Level \""));
    assert!(port(5).contains("units:unit units:db"));
    assert!(port(6).contains("\"old\"") && port(6).contains("pprops:notAutomatic"));
    assert!(port(7).contains("\"mode\"") && port(7).contains("rdfs:label \"Max\" ; rdf:value 3.0"));
    assert!(port(8).contains("lv2:OutputPort , lv2:ControlPort"));
    assert!(port(9).contains("pprops:rangeSteps 21") && port(9).contains("units:pc"));
    assert!(port(10).contains("\"in_l\""));
    assert!(port(12).contains("\"sc_l\"") && port(12).contains("lv2:isSideChain"));
    assert!(port(15).contains("\"out_r\""));
    assert!(!plugin_node(text, "urn:example:scratch").contains("lv2:index 16 ;"));
    assert!(text.contains("lv2:CompressorPlugin"));
    assert!(text.contains("lv2:minorVersion 1002"));
    assert!(text.contains("pg:subGroupOf <urn:example:scratch#group-main>"));
    // `[lv2] variants` leaves the mono layout out.
    let manifest = &files[0].1;
    assert!(manifest.contains("<urn:example:scratch#5.1>"));
    assert!(!manifest.contains("#mono"));
}

#[test]
fn lv2_variants_must_name_declared_layouts() {
    let manifest = |variants: &str| {
        nova_manifest::NovaManifest::parse(&format!(
            "schema = 1\n[plugin]\nid = \"com.test.v\"\nname = \"V\"\nvendor = \"Test\"\n\
             kind = \"effect\"\n[ids]\nau_manufacturer = \"Test\"\nau_subtype = \"TsVv\"\n\
             vst3_component = \"1f6c4e1e-0000-4000-8000-000000000003\"\n[audio]\n\
             layouts = [\"stereo\", \"mono\", \"5.1\"]\n[lv2]\nvariants = {variants}\n"
        ))
    };
    let suffixes = |variants: &str| -> Vec<String> {
        nova_manifest::lv2::variants(&manifest(variants).unwrap())
            .unwrap()
            .iter()
            .map(|variant| variant.suffix())
            .collect()
    };
    assert_eq!(suffixes("[]"), [""]);
    assert_eq!(suffixes("[\"stereo\", \"5.1\"]"), ["", "5.1"]);
    for bad in ["[\"7.1\"]", "[\"mono\", \"mono\"]"] {
        let error = manifest(bad).unwrap_err().to_string();
        assert!(error.contains("lv2.variants"), "{error}");
    }
}

/// The gain example's UI file, for the binary `binary`.
fn gain_ui(binary: &str) -> String {
    let files = crate_bundle_files(&example("gain"), binary, None).unwrap();
    let (_, text) = files
        .into_iter()
        .find(|(name, _)| name == "nova-gain-ui.ttl")
        .expect("the gain example has an editor");
    text
}

#[test]
fn the_ui_requires_the_instance_and_sends_the_notify_port() {
    let text = gain_ui("nova-gain.so");
    // A host that bridges UIs into another process leaves one that requires the instance
    // in its own (see the host notes on bridged UIs).
    let required = text
        .lines()
        .find(|line| line.contains("lv2:requiredFeature"))
        .unwrap();
    assert!(
        required.contains("<http://lv2plug.in/ns/ext/instance-access>"),
        "{required}"
    );
    assert!(required.contains("ui:parent") && required.contains("urid:map"));
    let optional = text
        .lines()
        .find(|line| line.contains("lv2:optionalFeature"))
        .unwrap();
    assert!(optional.contains("ui:idleInterface") && optional.contains("ui:resize"));
    assert!(!optional.contains("ui:noUserResize"), "the gain resizes");
    assert!(text.contains("ui:protocol atom:eventTransfer"));
    // Every layout variant names the one UI, and has its notify port sent to it.
    let uri = "https://freqlab.com/plugins/nova-gain";
    for variant in ["", "#mono", "#5.1"] {
        assert!(text.contains(&format!("<{uri}{variant}>\n    ui:ui <{uri}#ui> .")));
        assert!(text.contains(&format!("ui:plugin <{uri}{variant}> ;")));
    }
}

#[test]
fn the_ui_class_follows_the_binarys_platform() {
    assert!(gain_ui("nova-gain.so").contains("a ui:X11UI ;"));
    assert!(gain_ui("nova-gain.dylib").contains("a ui:CocoaUI ;"));
    assert!(gain_ui("nova-gain.dll").contains("a ui:WindowsUI ;"));
    let files = crate_bundle_files(&example("gain"), "nova-gain.dylib", None).unwrap();
    assert!(
        files[0]
            .1
            .contains("a ui:CocoaUI ;\n    ui:binary <nova-gain.dylib>")
    );
}

/// The scratch plugin of [`scratch_plugin`] with `ui` as its `[ui]` section.
fn scratch_files(name: &str, ui: &str) -> Vec<File> {
    let dir = std::env::temp_dir().join(format!("nova-lv2-gen-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    scratch_plugin(&dir);
    let manifest = dir.join("plugin.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let text = text.replacen("[ids]", &format!("{ui}\n[ids]"), 1);
    std::fs::write(&manifest, text).unwrap();
    let result = crate_bundle_files(&dir, "scratch_pad.so", None);
    let _ = std::fs::remove_dir_all(&dir);
    result.unwrap()
}

#[test]
fn a_plugin_without_an_editor_has_no_ui_and_a_fixed_one_no_user_resize() {
    let files = scratch_files("no-ui", "[ui]\noption = \"none\"");
    assert_eq!(
        files.len(),
        2,
        "{:?}",
        files.iter().map(|(name, _)| name).collect::<Vec<_>>()
    );
    assert!(!files[0].1.contains("ui:ui"), "{}", files[0].1);

    let files = scratch_files("fixed-ui", "[ui]\nresizable = false");
    assert_eq!(files[2].0, "scratch_pad-ui.ttl");
    assert!(files[2].1.contains("ui:noUserResize"), "{}", files[2].1);
    assert!(
        files[0]
            .1
            .contains("rdfs:seeAlso <scratch_pad.ttl> , <scratch_pad-ui.ttl>")
    );
}
