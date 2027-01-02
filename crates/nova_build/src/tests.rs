//! The build script's outputs: the descriptors and the UI archive.

use std::{
    fs,
    path::PathBuf,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use nova_manifest::PluginFormat;

static ENV_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn the_ui_is_zipped_when_debug_assertions_are_off_whatever_the_profile() {
    // Cargo sets the variable, empty, while debug assertions are on: a release
    // profile with `debug-assertions = true` included.
    assert!(!super::embeds_ui(Some(std::ffi::OsStr::new(""))));
    // A custom profile without them embeds, as `nova_plugin` expects.
    assert!(super::embeds_ui(None));
}

#[test]
fn only_an_existing_dist_in_a_release_build_is_watched() {
    let gui = unique_temp_dir().join("src-gui");
    fs::create_dir_all(&gui).unwrap();
    assert!(super::watched_ui_paths(&gui, true).is_empty());
    fs::create_dir_all(gui.join("dist")).unwrap();
    assert_eq!(super::watched_ui_paths(&gui, true), [gui.join("dist")]);
    assert!(super::watched_ui_paths(&gui, false).is_empty());
}

#[test]
fn the_ui_zip_stores_compressed_assets_as_they_are() {
    let temp_dir = unique_temp_dir();
    let dist = temp_dir.join("dist");
    fs::create_dir_all(dist.join("assets")).unwrap();
    fs::write(dist.join("index.html"), "<!doctype html>".repeat(50)).unwrap();
    fs::write(dist.join("assets/knob@2x.png"), b"\x89PNG not really").unwrap();
    let zip_path = temp_dir.join("ui.zip");
    super::write_ui_archive(&dist, &zip_path).unwrap();
    let mut archive = zip::ZipArchive::new(fs::File::open(&zip_path).unwrap()).unwrap();
    let method = |archive: &mut zip::ZipArchive<fs::File>, name: &str| {
        archive.by_name(name).unwrap().compression()
    };
    assert_eq!(
        method(&mut archive, "assets/knob@2x.png"),
        zip::CompressionMethod::Stored
    );
    assert_eq!(
        method(&mut archive, "index.html"),
        zip::CompressionMethod::Deflated
    );
    fs::remove_dir_all(temp_dir).unwrap();
}

#[test]
fn plugin_descriptor_codegen_preserves_host_visible_ids() {
    let _env_lock = ENV_LOCK.lock().expect("env lock must not be poisoned");
    let temp_dir = unique_temp_dir();
    fs::create_dir_all(&temp_dir).unwrap();
    let output_path = temp_dir.join("nova_plugin_descriptors.rs");

    // SAFETY: `ENV_LOCK` is held, so no other test here reads or writes the
    // environment meanwhile.
    unsafe {
        std::env::set_var("CARGO_PKG_VERSION_MAJOR", "1");
        std::env::set_var("CARGO_PKG_VERSION_MINOR", "2");
        std::env::set_var("CARGO_PKG_VERSION_PATCH", "3");
    }

    let manifest = fixture_manifest();
    super::write_plugin_products(&manifest, &[], &output_path).unwrap();
    let generated = fs::read_to_string(&output_path).unwrap();

    assert!(
        generated
            .contains("pub(crate) const AUV2_MANUFACTURER_CODE: [u8; 4] = [89, 114, 67, 111];")
    );
    assert!(generated.contains("pub(crate) const AAX_MANUFACTURER_ID: u32 = 0x5972436F;"));
    assert!(generated.contains("pub(crate) const AAX_PACKAGE_VERSION: u32 = 0x01020300;"));
    assert!(generated.contains(
        "component_id: [202, 17, 32, 130, 236, 55, 239, 92, 146, 215, 236, 126, 103, 32, 113, 149],"
    ));
    assert!(generated.contains("product_id: 0x5774476E,"));
    assert!(generated.contains("plugin_id: 0x5774474D"));
    assert!(generated.contains("plugin_id: 0x57744753"));

    fs::remove_dir_all(temp_dir).unwrap();
}

#[test]
fn plugin_descriptor_codegen_skips_aax_when_format_is_not_supported() {
    let _env_lock = ENV_LOCK.lock().expect("env lock must not be poisoned");
    let temp_dir = unique_temp_dir();
    fs::create_dir_all(&temp_dir).unwrap();
    let output_path = temp_dir.join("nova_plugin_descriptors.rs");

    let manifest = non_aax_fixture_manifest();
    super::write_plugin_products(&manifest, &[], &output_path).unwrap();
    let generated = fs::read_to_string(&output_path).unwrap();

    assert!(!generated.contains("AAX_MANUFACTURER_ID"));
    assert!(!generated.contains("AAX_PACKAGE_VERSION"));
    assert!(!generated.contains("AAX_STEM_CONFIGS"));
    assert!(generated.contains("aax: None,"));

    fs::remove_dir_all(temp_dir).unwrap();
}

#[test]
fn plugin_descriptor_codegen_gives_each_bundled_plugin_its_descriptor() {
    let _env_lock = ENV_LOCK.lock().expect("env lock must not be poisoned");
    let temp_dir = unique_temp_dir();
    fs::create_dir_all(&temp_dir).unwrap();
    let output_path = temp_dir.join("nova_plugin_descriptors.rs");

    let mut manifest = non_aax_fixture_manifest();
    // What a plugin.toml `[bundle]` of two plugins produces.
    let mut second = manifest.plugins[0].clone();
    second.plugin_id = "com.your-company.second".into();
    second.auv2_subtype = "Scnd".into();
    second.module = Some("second".into());
    second.description = Some("The second plugin".into());
    manifest.plugins[0].module = Some("first".into());
    manifest.plugins.push(second);
    super::write_plugin_products(&manifest, &[], &output_path).unwrap();
    let generated = fs::read_to_string(&output_path).unwrap();

    assert!(generated.contains(&format!(
        "pub(crate) const BUNDLE_NAME: &str = {:?};",
        manifest.bundle_name
    )));
    assert!(generated.contains("pub(crate) mod first {\n    pub(crate) const DESCRIPTORS: &[super::PluginDescriptor] = &[super::PLUGIN_DESCRIPTORS[0]];\n}"));
    assert!(generated.contains("pub(crate) mod second {\n    pub(crate) const DESCRIPTORS: &[super::PluginDescriptor] = &[super::PLUGIN_DESCRIPTORS[1]];\n}"));
    assert!(generated.contains("description: \"The second plugin\","));
    assert!(generated.contains(&format!("description: {:?},", manifest.description)));

    fs::remove_dir_all(temp_dir).unwrap();
}

#[test]
fn plugin_descriptor_codegen_requires_aax_metadata_when_format_is_supported() {
    let _env_lock = ENV_LOCK.lock().expect("env lock must not be poisoned");
    let temp_dir = unique_temp_dir();
    fs::create_dir_all(&temp_dir).unwrap();
    let output_path = temp_dir.join("nova_plugin_descriptors.rs");

    let mut manifest = fixture_manifest();
    manifest.plugins[0].aax_categories = None;

    let error = super::write_plugin_products(&manifest, &[], &output_path).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert!(
        error
            .to_string()
            .contains("missing AAX categories for plugin com.your-company.example-gain")
    );

    fs::remove_dir_all(temp_dir).unwrap();
}

#[test]
fn plugin_descriptor_codegen_writes_surround_maps_sidechain_and_meters() {
    let _env_lock = ENV_LOCK.lock().expect("env lock must not be poisoned");
    let temp_dir = unique_temp_dir();
    fs::create_dir_all(&temp_dir).unwrap();
    let output_path = temp_dir.join("nova_plugin_descriptors.rs");

    let mut manifest = fixture_manifest();
    let plugin = &mut manifest.plugins[0];
    plugin.aax_stem_configs.push(nova_manifest::AaxStemConfig {
        name: "5.1".into(),
        input: "5.1".into(),
        output: "5.1".into(),
        plugin_id: "WtG5".into(),
    });
    plugin.aax_sidechain = true;
    plugin.aax_aux_outputs.push(nova_manifest::AaxAuxOutput {
        name: "Dry".into(),
        format: 0x0001_0002,
    });
    plugin.aax_page_table = Some("Pages.xml".into());
    plugin.aax_always_process = true;
    plugin.aax_latency = 128;
    plugin.aax_meters.push(nova_manifest::AaxMeterConfig {
        param_id: 0x1234_5678,
        kind: "gain-reduction".into(),
        name: "Gain Reduction".into(),
    });
    super::write_plugin_products(&manifest, &[], &output_path).unwrap();
    let generated = fs::read_to_string(&output_path).unwrap();

    // Aux output stems (mono or stereo, no channel map); AudioSuite and the page table.
    assert!(generated.contains(
        "AaxAuxOutput { name: PLUGIN_0_AAX_AUX_0_NAME.as_ptr().cast(), format: 0x00010002 }"
    ));
    assert!(generated.contains("aux_outputs: PLUGIN_0_AAX_AUX_OUTPUTS,"));
    assert!(generated.contains("audiosuite: true,"));
    assert!(generated.contains("page_table_file: Some(c\"Pages.xml\"),"));
    assert!(generated.contains("always_process: true,"));
    assert!(generated.contains("latency: 128,"));
    // Stems go as the SDK's AAX_eStemFormat values; mono and stereo need no channel map.
    assert!(
        generated
            .contains("format_in: 0x00000001, format_out: 0x00000001, plugin_id: 0x5774474D }")
    );
    // 5.1 (AAX_STEM_FORMAT(6, 6)), its CLAP->AAX maps (L C R Ls Rs LFE) in the table.
    assert!(generated.contains("static PLUGIN_0_AAX_STEM_2_MAP_IN: [u8; 6] = [0, 2, 1, 5, 3, 4];"));
    assert!(
        generated
            .contains("format_in: 0x00060006, format_out: 0x00060006, plugin_id: 0x57744735 }")
    );
    assert!(generated.contains("static PLUGIN_0_AAX_STEM_CHANNEL_MAPS: &[AaxChannelMaps] = &[AaxChannelMaps(core::ptr::null(), core::ptr::null()), AaxChannelMaps(core::ptr::null(), core::ptr::null()), AaxChannelMaps(PLUGIN_0_AAX_STEM_2_MAP_IN.as_ptr(), PLUGIN_0_AAX_STEM_2_MAP_OUT.as_ptr())];"));
    assert!(generated.contains("get_stem_channel_map: plugin_0_aax_get_stem_channel_map,"));
    assert!(generated.contains("sidechain_port: Some(1),"));
    assert!(generated.contains("AaxMeterConfig { param_id: 0x12345678, meter_type: 2, name: PLUGIN_0_AAX_METER_0_NAME.as_ptr().cast() }"));
    assert!(generated.contains("meters: PLUGIN_0_AAX_METERS,"));
    assert!(generated.contains("midi_input: false,"));

    fs::remove_dir_all(temp_dir).unwrap();
}

fn unique_temp_dir() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("nova-build-test-{}-{nanos}", std::process::id()))
}

/// A gain effect in CLAP, VST3, AU and AAX, with mono and stereo AAX stems.
fn fixture_manifest() -> nova_manifest::PluginManifest {
    let mut manifest = non_aax_fixture_manifest();
    manifest.aax_manufacturer_id = Some("YrCo".into());
    manifest.formats.push(public(PluginFormat::Aax));
    let plugin = &mut manifest.plugins[0];
    plugin.aax_categories = Some(vec!["effect".into()]);
    plugin.aax_product_id = Some("WtGn".into());
    for (name, layout, plugin_id) in [("Mono", "mono", "WtGM"), ("Stereo", "stereo", "WtGS")] {
        plugin.aax_stem_configs.push(nova_manifest::AaxStemConfig {
            name: name.into(),
            input: layout.into(),
            output: layout.into(),
            plugin_id: plugin_id.into(),
        });
    }
    manifest.validate().unwrap();
    manifest
}

/// The same gain effect in CLAP, VST3 and AU only.
fn non_aax_fixture_manifest() -> nova_manifest::PluginManifest {
    let manifest = nova_manifest::PluginManifest {
        package: nova_manifest::ManifestPackageInfo::default(),
        company_name: "Your Company".into(),
        auv2_manufacturer_code: "YrCo".into(),
        aax_manufacturer_id: None,
        bundle_name: "Example Gain".into(),
        lv2_bundle_name: "example-gain".into(),
        bundle_identifier: "com.your-company.example-gain".into(),
        homepage_url: "https://example.com/example-gain".into(),
        manual_url: "https://example.com/example-gain/manual".into(),
        support_url: "https://example.com/support".into(),
        description: "Simple gain plugin".into(),
        copyright: "Copyright 2026 Your Company".into(),
        formats: vec![
            public(PluginFormat::Clap),
            public(PluginFormat::Vst3),
            public(PluginFormat::Au),
        ],
        backends: nova_manifest::Backends::default(),
        windows_runtime: nova_manifest::WindowsRuntime::default(),
        macos: nova_manifest::MacosBuild::default(),
        ship_standalone: false,
        plugins: vec![nova_manifest::PluginProduct {
            plugin_id: "com.your-company.example-gain".into(),
            plugin_name: "Example Gain".into(),
            lv2_uri: "https://your-company.com/plugins/example-gain".into(),
            lv2_uri_derived: true,
            lv2_variants: Vec::new(),
            clap_features: vec!["audio-effect".into(), "utility".into(), "stereo".into()],
            vst3_subcategories: "Fx|Tools".into(),
            vst3_component_id: "822011ca-37ec-5cef-92d7-ec7e67207195".into(),
            vst3_replaces: Vec::new(),
            standalone_name: "Example Gain Standalone".into(),
            standalone_audio_input: true,
            auv2_type: "aufx".into(),
            auv2_subtype: "WtGn".into(),
            aax_categories: None,
            aax_product_id: None,
            aax_stem_configs: Vec::new(),
            aax_sidechain: false,
            aax_meters: Vec::new(),
            aax_aux_outputs: Vec::new(),
            aax_audiosuite: true,
            aax_page_table: None,
            aax_always_process: false,
            aax_latency: 0,
            vst3_snapshot: None,
            icon: None,
            midi_output: false,
            midi_input: false,
            named_keys: false,
            output_params: false,
            main_channels: Vec::new(),
            au_channels: Vec::new(),
            module: None,
            description: None,
        }],
        resources: nova_manifest::ResourcesSection::default(),
    };
    manifest.validate().unwrap();
    manifest
}

fn public(format: PluginFormat) -> nova_manifest::PluginFormatDefinition {
    nova_manifest::PluginFormatDefinition {
        format,
        distribution: nova_manifest::FormatDistribution::Public,
    }
}
