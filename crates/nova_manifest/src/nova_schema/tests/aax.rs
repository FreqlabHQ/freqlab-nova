//! AAX: plugin IDs, stems, sidechain, meters, aux outputs and the page table.

use super::*;

fn aax_manifest(kind: &str, plugin_ids: &str, extra: &str) -> String {
    let text = MINIMAL
        .replace(
            "kind = \"effect\"",
            &format!("kind = \"{kind}\"\nformats = [\"clap\", \"aax\"]"),
        )
        .replace(
            "[ids]\n",
            &format!("[ids]\naax_manufacturer = \"Test\"\naax_product = \"TsDl\"\naax_plugin_ids = {plugin_ids}\n"),
        );
    format!("{text}\n{extra}")
}

#[test]
fn aax_plugin_ids_name_surround_layouts_and_configs() {
    let audio = "[audio]\nlayouts = [\"stereo\", \"5.1\", \"7.1.4\"]\n";
    let text = aax_manifest(
        "effect",
        "{ stereo = \"TsDS\", \"5.1\" = \"TsD5\", \"7.1.4\" = \"TsD7\" }",
        audio,
    );
    let manifest = NovaManifest::parse(&text)
        .unwrap()
        .to_plugin_manifest()
        .unwrap();
    manifest.validate().unwrap();
    let stems = &manifest.plugins[0].aax_stem_configs;
    let surround = stems.iter().find(|stem| stem.plugin_id == "TsD5").unwrap();
    assert_eq!(
        (surround.input.as_str(), surround.output.as_str()),
        ("5.1", "5.1")
    );

    // A layout the plugin doesn't declare would fail in Pro Tools; it fails here instead.
    let missing = aax_manifest("effect", "{ \"7.1\" = \"TsD7\" }", audio);
    assert!(
        NovaManifest::parse(&missing)
            .unwrap_err()
            .to_string()
            .contains("[audio]")
    );
    let unknown = aax_manifest("effect", "{ \"9.1.6\" = \"TsD9\" }", audio);
    assert!(NovaManifest::parse(&unknown).is_err());

    // Differing input and output: "in->out", matching an [audio] configs entry.
    let configs = "[audio]\nconfigs = [{ input = \"mono\", output = \"stereo\" }, { input = \"stereo\", output = \"stereo\" }]\n";
    let text = aax_manifest(
        "effect",
        "{ \"mono->stereo\" = \"TsMS\", stereo = \"TsSS\" }",
        configs,
    );
    let manifest = NovaManifest::parse(&text)
        .unwrap()
        .to_plugin_manifest()
        .unwrap();
    let widener = manifest.plugins[0]
        .aax_stem_configs
        .iter()
        .find(|stem| stem.plugin_id == "TsMS")
        .unwrap();
    assert_eq!(
        (widener.input.as_str(), widener.output.as_str()),
        ("mono", "stereo")
    );

    // Instruments have no input stem and can't name one.
    let text = aax_manifest("instrument", "{ \"5.1\" = \"TsI5\" }", audio);
    let manifest = NovaManifest::parse(&text)
        .unwrap()
        .to_plugin_manifest()
        .unwrap();
    assert_eq!(manifest.plugins[0].aax_stem_configs[0].input, "none");
    let text = aax_manifest("instrument", "{ \"mono->stereo\" = \"TsI5\" }", audio);
    assert!(NovaManifest::parse(&text).is_err());
}

#[test]
fn aax_sidechain_and_meters() {
    let extra = "[[bus]]\nkey = \"sidechain\"\nname = \"Sidechain\"\ndirection = \"input\"\n\n[[param]]\nkey = \"reduction\"\nrange = [-60.0, 0.0]\ndefault = 0.0\nunit = \"dB\"\nreadonly = true\nmeter = \"gain-reduction\"\n";
    let text = aax_manifest("effect", "{ stereo = \"TsDS\" }", extra);
    let manifest = NovaManifest::parse(&text)
        .unwrap()
        .to_plugin_manifest()
        .unwrap();
    manifest.validate().unwrap();
    let plugin = &manifest.plugins[0];
    assert!(plugin.aax_sidechain);
    assert_eq!(plugin.aax_meters.len(), 1);
    assert_eq!(plugin.aax_meters[0].param_id, param_id("reduction"));
    assert_eq!(plugin.aax_meters[0].kind, "gain-reduction");
    assert_eq!(plugin.aax_meters[0].name, "Reduction");

    let no_bus = aax_manifest("effect", "{ stereo = \"TsDS\" }", "");
    let plugin = &NovaManifest::parse(&no_bus)
        .unwrap()
        .to_plugin_manifest()
        .unwrap()
        .plugins[0];
    assert!(!plugin.aax_sidechain && plugin.aax_meters.is_empty());

    let cases = [
        ("readonly = true\n", "", "readonly"),
        (
            "meter = \"gain-reduction\"",
            "meter = \"loudness\"",
            "isn't a meter type",
        ),
        (
            "default = 0.0\nunit",
            "default = -6.0\nunit",
            "one end of the range",
        ),
    ];
    for (from, to, expected) in cases {
        let bad = text.replacen(from, to, 1);
        let error = NovaManifest::parse(&bad).unwrap_err().to_string();
        assert!(error.contains(expected), "{to:?}: {error}");
    }
    // Input and output meters may sit anywhere in their range.
    let output = text
        .replace("meter = \"gain-reduction\"", "meter = \"output\"")
        .replace("default = 0.0\nunit", "default = -6.0\nunit");
    NovaManifest::parse(&output).unwrap();
}

#[test]
fn aax_aux_outputs_audiosuite_and_page_table() {
    // Output buses become aux output stems, mono or stereo by width, up to the first wider
    // bus: the wrapper feeds aux k from extra output bus k, so none after it can be one.
    let extra = "[[bus]]\nkey = \"dry\"\nname = \"Dry\"\ndirection = \"output\"\n\n[[bus]]\nkey = \"click\"\nname = \"Click\"\ndirection = \"output\"\nlayout = \"mono\"\n\n[[bus]]\nkey = \"surround\"\nname = \"Surround\"\ndirection = \"output\"\nlayout = \"5.1\"\n\n[[bus]]\nkey = \"late\"\nname = \"Late\"\ndirection = \"output\"\n";
    let text = aax_manifest("instrument", "{ stereo = \"TsI2\" }", extra);
    let manifest = NovaManifest::parse(&text)
        .unwrap()
        .to_plugin_manifest()
        .unwrap();
    manifest.validate().unwrap();
    let plugin = &manifest.plugins[0];
    let aux: Vec<(&str, u32)> = plugin
        .aax_aux_outputs
        .iter()
        .map(|aux| (aux.name.as_str(), aux.format))
        .collect();
    assert_eq!(aux, [("Dry", 0x0001_0002), ("Click", 0x0000_0001)]);
    assert!(plugin.aax_audiosuite, "AudioSuite is on by default");
    assert_eq!(plugin.aax_page_table, None);

    let text = aax_manifest("effect", "{ stereo = \"TsDS\" }", "").replace(
        "[ids]",
        "aax_audiosuite = false\naax_page_table = \"Pages.xml\"\n\n[ids]",
    );
    let manifest = NovaManifest::parse(&text)
        .unwrap()
        .to_plugin_manifest()
        .unwrap();
    manifest.validate().unwrap();
    let plugin = &manifest.plugins[0];
    assert!(!plugin.aax_audiosuite && plugin.aax_aux_outputs.is_empty());
    assert_eq!(plugin.aax_page_table.as_deref(), Some("Pages.xml"));
}

#[test]
fn a_reverb_or_delay_effect_keeps_pro_tools_processing_by_default() {
    let plugin = |kind: &str, plugin_keys: &str| {
        let text = aax_manifest(kind, "{ stereo = \"TsDS\" }", "")
            .replace("[ids]", &format!("{plugin_keys}\n\n[ids]"));
        let manifest = NovaManifest::parse(&text)
            .unwrap()
            .to_plugin_manifest()
            .unwrap();
        manifest.validate().unwrap();
        manifest.plugins[0].clone()
    };
    let plain = plugin("effect", "");
    assert!(
        !plain.aax_always_process,
        "a plain effect lets Pro Tools stop it"
    );
    assert_eq!(plain.aax_latency, 0);
    assert!(plugin("effect", "aax_categories = [\"reverb\"]").aax_always_process);
    assert!(plugin("effect", "clap_features = [\"delay\"]").aax_always_process);
    assert!(
        !plugin(
            "effect",
            "aax_categories = [\"delay\"]\naax_always_process = false"
        )
        .aax_always_process,
        "the key wins over the default"
    );
    let keyed = plugin("effect", "aax_always_process = true\naax_latency = 256");
    assert!(keyed.aax_always_process);
    assert_eq!(keyed.aax_latency, 256);
}

#[test]
fn a_note_effect_loads_on_any_track_width_with_the_native_backend() {
    let ids = "{ stereo = \"TsNS\", \"5.1\" = \"TsN5\" }";
    let error = NovaManifest::parse(&aax_manifest("note-effect", ids, ""))
        .and_then(|manifest| manifest.to_plugin_manifest())
        .unwrap_err()
        .to_string();
    assert!(error.contains("wrapper AAX backend"), "{error}");

    let native = "[build]\nbackends = { aax = \"native\" }\n";
    let manifest = NovaManifest::parse(&aax_manifest("note-effect", ids, native))
        .unwrap()
        .to_plugin_manifest()
        .unwrap();
    manifest.validate().unwrap();
    let stems: Vec<(&str, &str)> = manifest.plugins[0]
        .aax_stem_configs
        .iter()
        .map(|stem| (stem.input.as_str(), stem.output.as_str()))
        .collect();
    assert_eq!(
        stems,
        [("5.1", "5.1"), ("stereo", "stereo")],
        "in key order"
    );

    let error = NovaManifest::parse(&aax_manifest(
        "note-effect",
        "{ \"mono->stereo\" = \"TsNM\" }",
        native,
    ))
    .and_then(|manifest| manifest.to_plugin_manifest())
    .unwrap_err()
    .to_string();
    assert!(error.contains("names an input"), "{error}");
}

#[test]
fn two_plugins_of_a_bundle_cannot_share_an_aax_identity() {
    let text = aax_manifest("effect", "{ stereo = \"TsDS\" }", "");
    let mut manifest = NovaManifest::parse(&text)
        .unwrap()
        .to_plugin_manifest()
        .unwrap();
    // A second plugin, different everywhere but its AAX product and plugin ID.
    let mut second = manifest.plugins[0].clone();
    second.plugin_id = "com.test.second".into();
    second.standalone_name = "Second Standalone".into();
    second.auv2_subtype = "TsSc".into();
    second.vst3_component_id = "1f6c4e1e-0000-4000-8000-0000000000ff".into();
    second.lv2_uri = "https://test.com/plugins/second".into();
    manifest.plugins.push(second);
    let error = manifest.validate().unwrap_err().to_string();
    assert!(
        error.contains("ids.aax_plugin_ids") && error.contains("TsDl/TsDS"),
        "{error}"
    );
    // Another product tells them apart.
    manifest.plugins[1].aax_product_id = Some("TsD2".into());
    manifest.validate().unwrap();
}
