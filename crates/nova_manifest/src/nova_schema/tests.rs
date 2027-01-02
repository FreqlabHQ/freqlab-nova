use super::*;

const MINIMAL: &str = r#"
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
[[group]]
key = "delay"
name = "Delay"
[[param]]
key = "cutoff"
range = [20.0, 20000.0]
unit = "Hz"
taper = "log"
default = 2000.0
group = "delay"
[[param]]
key = "mode"
kind = "choice"
choices = ["Clean", "Warm"]
[[signal]]
key = "output.spectrum"
kind = "fft"
bins = 512
"#;

#[test]
fn parses_resolves_and_adds_bypass() {
    let manifest = NovaManifest::parse(MINIMAL).unwrap();
    let params = manifest.resolved_params().unwrap();
    assert_eq!(params.len(), 3);
    assert_eq!(params[0].name, "Cutoff");
    assert_eq!(params[0].id, param_id("cutoff"));
    assert!(
        params
            .iter()
            .all(|param| param.id <= nova_params::PARAM_ID_MASK),
        "VST3-safe IDs"
    );
    assert_eq!(params[0].smoothing_ms, 10.0);
    assert_eq!((params[1].min, params[1].max), (0.0, 1.0));
    assert!(params[2].bypass);
    assert_eq!(manifest.signals[0].source(), "output");
    assert_eq!(manifest.ui.option, UiOption::R3fHybrid);
}

#[test]
fn converts_to_the_plugin_manifest() {
    let manifest = NovaManifest::parse(MINIMAL)
        .unwrap()
        .to_plugin_manifest()
        .unwrap();
    assert_eq!(manifest.plugins[0].auv2_type, "aufx");
    assert_eq!(manifest.plugins[0].vst3_subcategories, "Fx");
    assert!(
        manifest.plugins[0]
            .clap_features
            .contains(&"audio-effect".to_string())
    );
    assert!(manifest.supports_format(PluginFormat::Vst3));
    assert!(!manifest.supports_format(PluginFormat::Aax));
}

#[test]
fn nested_groups_have_paths_and_reject_cycles() {
    let text = format!(
        "{MINIMAL}\n[[group]]\nkey = \"osc\"\nname = \"Oscillator\"\n\n[[group]]\nkey = \"filter\"\nname = \"Filter\"\nparent = \"osc\"\n"
    );
    let manifest = NovaManifest::parse(&text).unwrap();
    assert_eq!(manifest.group_path("filter"), "Oscillator/Filter");
    assert_eq!(manifest.group_path("osc"), "Oscillator");
    let unknown = text.replace("parent = \"osc\"", "parent = \"nope\"");
    assert!(NovaManifest::parse(&unknown).is_err());
    let cycle = format!(
        "{MINIMAL}\n[[group]]\nkey = \"a\"\nname = \"A\"\nparent = \"b\"\n\n[[group]]\nkey = \"b\"\nname = \"B\"\nparent = \"a\"\n"
    );
    assert!(NovaManifest::parse(&cycle).is_err());
}

#[test]
fn buses_midi_and_note_effects() {
    let text = format!(
        "{MINIMAL}\n[[bus]]\nkey = \"sidechain\"\nname = \"Sidechain\"\ndirection = \"input\"\n[midi]\ninput = true\n"
    );
    let manifest = NovaManifest::parse(&text).unwrap();
    assert_eq!(manifest.buses[0].channel_count(), 2);
    assert!(manifest.midi_input() && !manifest.midi_output());
    assert_eq!(
        manifest.to_plugin_manifest().unwrap().plugins[0].auv2_type,
        "aumf",
        "an effect taking MIDI"
    );

    let note = MINIMAL.replace("kind = \"effect\"", "kind = \"note-effect\"");
    let manifest = NovaManifest::parse(&note).unwrap();
    assert!(manifest.midi_input() && manifest.midi_output());
    let plugin = &manifest.to_plugin_manifest().unwrap().plugins[0];
    assert_eq!(plugin.auv2_type, "aumi");
    assert_eq!(plugin.clap_features, vec!["note-effect".to_string()]);

    let bad = format!("{note}\n[[bus]]\nkey = \"aux\"\nname = \"Aux\"\ndirection = \"output\"\n");
    assert!(
        NovaManifest::parse(&bad)
            .unwrap_err()
            .to_string()
            .contains("no audio")
    );
    let too_wide = format!(
        "{MINIMAL}\n[[bus]]\nkey = \"sc\"\nname = \"SC\"\ndirection = \"input\"\nchannels = 65\n"
    );
    assert!(NovaManifest::parse(&too_wide).is_err());
}

#[test]
fn buses_take_discrete_channels_start_inactive_and_come_in_configs() {
    let bus = |id: &str, direction: &str, extra: &str| {
        format!("\n[[bus]]\nkey = \"{id}\"\nname = \"{id}\"\ndirection = \"{direction}\"\n{extra}")
    };
    let text = format!(
        "{MINIMAL}{}{}{}{}\n[audio]\nbus_configs = [{{ name = \"All\" }}, {{ name = \"Main only\", inputs = 0, outputs = 0 }}, {{ name = \"One out\", outputs = 1 }}]\n",
        bus("sc", "input", "channels = 3\ndefault_active = false\n"),
        bus("out2", "output", "layout = \"discrete-12\"\n"),
        bus("out3", "output", "layout = \"6.1\"\n"),
        bus("out4", "output", ""),
    );
    let manifest = NovaManifest::parse(&text).unwrap();
    assert_eq!(manifest.buses[0].layout_spec().unwrap().name, "discrete-3");
    assert!(!manifest.buses[0].default_active && manifest.buses[1].default_active);
    assert_eq!(manifest.buses[1].channel_count(), 12);
    assert_eq!(manifest.buses[2].channel_count(), 7);
    assert_eq!(
        manifest.bus_config_specs().unwrap(),
        vec![
            ("All".to_string(), 1, 3),
            ("Main only".to_string(), 0, 0),
            ("One out".to_string(), 1, 1),
        ]
    );
    // Without bus_configs: one with every bus.
    let plain = format!("{MINIMAL}{}", bus("sc", "input", ""));
    assert_eq!(
        NovaManifest::parse(&plain)
            .unwrap()
            .bus_config_specs()
            .unwrap(),
        vec![("Default".to_string(), 1, 0)]
    );
    for (configs, error) in [
        ("[{ name = \"A\", outputs = 2 }]", "declares"),
        (
            "[{ name = \"A\" }, { name = \"A\", inputs = 0 }]",
            "used twice",
        ),
        (
            "[{ name = \"A\" }, { name = \"B\", inputs = 1 }]",
            "same bus counts",
        ),
    ] {
        let text = format!(
            "{MINIMAL}{}{}\n[audio]\nbus_configs = {configs}\n",
            bus("sc", "input", ""),
            bus("out2", "output", "")
        );
        let message = NovaManifest::parse(&text).unwrap_err().to_string();
        assert!(message.contains(error), "{configs}: {message}");
    }
    // 63 extra buses fit beside the main port in a 64-bit activation mask; 64 don't.
    let many = |n: usize| {
        let buses: String = (0..n)
            .map(|index| bus(&format!("out{index}"), "output", "channels = 1\n"))
            .collect();
        NovaManifest::parse(&format!("{MINIMAL}{buses}"))
    };
    assert!(many(MAX_AUX_BUSES).is_ok());
    assert!(many(MAX_AUX_BUSES + 1).is_err());
}

#[test]
fn new_named_and_discrete_layouts_parse_as_main_layouts() {
    let text = format!(
        "{MINIMAL}\n[audio]\nlayouts = [\"stereo\", \"lcrs\", \"6.0\", \"6.1\", \"7.0.2\", \"discrete-3\", \"discrete-10\"]\n"
    );
    let manifest = NovaManifest::parse(&text).unwrap();
    let counts: Vec<u32> = manifest
        .audio
        .layout_specs()
        .unwrap()
        .iter()
        .map(|spec| spec.channels)
        .collect();
    assert_eq!(counts, [2, 4, 6, 7, 9, 3, 10]);
    // Layouts may share a channel count: a host that names speakers picks between them.
    let shared = format!("{MINIMAL}\n[audio]\nlayouts = [\"5.1\", \"6.0\", \"discrete-6\"]\n");
    assert!(NovaManifest::parse(&shared).is_ok());
    // A layout listed twice is a mistake.
    let twice = format!("{MINIMAL}\n[audio]\nlayouts = [\"5.1\", \"5.1\"]\n");
    let error = NovaManifest::parse(&twice).unwrap_err().to_string();
    assert!(error.contains("listed twice"), "{error}");
    let pair = format!(
        "{MINIMAL}\n[audio]\nconfigs = [{{ input = \"mono\", output = \"stereo\" }}, {{ input = \"mono\", output = \"stereo\" }}]\n"
    );
    let error = NovaManifest::parse(&pair).unwrap_err().to_string();
    assert!(error.contains("listed twice"), "{error}");
}

#[test]
fn aax_instruments_and_effects_validate_with_their_default_categories() {
    for kind in ["effect", "instrument"] {
        let text = MINIMAL
            .replace("kind = \"effect\"", &format!("kind = \"{kind}\"\nformats = [\"clap\", \"aax\"]"))
            .replace(
                "[ids]\n",
                "[ids]\naax_manufacturer = \"Test\"\naax_product = \"TsDl\"\naax_plugin_ids = { stereo = \"TsDS\" }\n",
            );
        let manifest = NovaManifest::parse(&text)
            .unwrap()
            .to_plugin_manifest()
            .unwrap();
        // The default category must be one the AAX validator accepts (it rejects
        // "swgenerators").
        manifest
            .validate()
            .unwrap_or_else(|error| panic!("{kind}: {error}"));
    }
}

#[test]
fn instruments_get_instrument_categories() {
    let text = MINIMAL.replace("kind = \"effect\"", "kind = \"instrument\"");
    let manifest = NovaManifest::parse(&text)
        .unwrap()
        .to_plugin_manifest()
        .unwrap();
    assert_eq!(manifest.plugins[0].auv2_type, "aumu");
    assert_eq!(manifest.plugins[0].vst3_subcategories, "Instrument|Synth");
    assert!(
        manifest.plugins[0]
            .clap_features
            .contains(&"instrument".to_string())
    );
    assert!(!manifest.plugins[0].standalone_audio_input);
    assert!(
        !manifest.ship_standalone,
        "the standalone ships only when asked"
    );
    let shipped = text.replacen("kind = ", "ship_standalone = true\nkind = ", 1);
    let shipped = NovaManifest::parse(&shipped).unwrap();
    assert!(shipped.to_plugin_manifest().unwrap().ship_standalone);
    // The apps go in a `<vendor>/<name>` folder, so the vendor must be a folder name.
    for vendor in ["..", "../usr", "a/b"] {
        let text = text
            .replacen("kind = ", "ship_standalone = true\nkind = ", 1)
            .replacen("vendor = \"Test\"", &format!("vendor = {vendor:?}"), 1);
        let error = NovaManifest::parse(&text)
            .unwrap()
            .to_plugin_manifest()
            .unwrap_err()
            .to_string();
        assert!(error.contains("plugin.vendor"), "{vendor}: {error}");
    }
    assert_eq!(manifest.plugins[0].au_channels, [(0, 2), (0, 1)]);
    // An audio input is the AU's first input element: its width stands in the pairs.
    let with_input = format!(
        "{text}[[bus]]\nkey = \"audio_in\"\nname = \"Audio In\"\ndirection = \"input\"\nchannels = 1\n"
    );
    let plugin = &NovaManifest::parse(&with_input)
        .unwrap()
        .to_plugin_manifest()
        .unwrap()
        .plugins[0];
    assert_eq!(plugin.main_channels, [(0, 2), (0, 1)]);
    assert_eq!(plugin.au_channels, [(1, 2), (1, 1)]);
}

#[test]
fn rejects_bad_declarations() {
    let cases = [
        ("key = \"cutoff\"", "key = \"Cutoff\"", "keys are lowercase"),
        ("default = 2000.0", "default = 1.0", "outside"),
        (
            "taper = \"log\"",
            "taper = \"log\"\nskew = 0.0\nkind = \"int\"",
            "tapers apply to float",
        ),
        ("group = \"delay\"", "group = \"nope\"", "unknown group"),
        ("bins = 512", "bins = 2", "bins must be"),
        ("schema = 1", "schema = 2", "schema: must be 1"),
    ];
    for (from, to, expected) in cases {
        let text = MINIMAL.replacen(from, to, 1);
        let error = NovaManifest::parse(&text).unwrap_err().to_string();
        assert!(error.contains(expected), "{to:?}: {error}");
    }
    let duplicate = format!("{MINIMAL}\n[[param]]\nkey = \"cutoff\"\nrange = [0.0, 1.0]\n");
    assert!(
        NovaManifest::parse(&duplicate)
            .unwrap_err()
            .to_string()
            .contains("duplicate")
    );
    let bypass = format!("{MINIMAL}\n[[param]]\nkey = \"bypass\"\nkind = \"bool\"\n");
    assert!(
        NovaManifest::parse(&bypass)
            .unwrap_err()
            .to_string()
            .contains("automatically")
    );
    let typo = MINIMAL.replace("unit = \"Hz\"", "units = \"Hz\"");
    assert!(
        NovaManifest::parse(&typo).is_err(),
        "unknown fields are rejected"
    );
    let notes = format!("{MINIMAL}\n[[signal]]\nkey = \"notes\"\nkind = \"notes\"\n");
    assert!(
        NovaManifest::parse(&notes)
            .unwrap_err()
            .to_string()
            .contains("instrument")
    );
}

/// A stepped parameter only ever holds whole values, so a fractional default is a value
/// the plugin could never return to.
#[test]
fn int_bool_and_choice_defaults_are_whole_numbers() {
    for param in [
        "key = \"voices\"\nkind = \"int\"\nrange = [1, 8]\ndefault = 2.5",
        "key = \"on\"\nkind = \"bool\"\ndefault = 0.5",
        "key = \"mode\"\nkind = \"choice\"\nchoices = [\"A\", \"B\", \"C\"]\ndefault = 1.2",
    ] {
        let error = with_param(param).unwrap_err();
        assert!(
            error.contains("default") && error.contains("whole"),
            "{error}"
        );
    }
    let params =
        with_param("key = \"voices\"\nkind = \"int\"\nrange = [1, 8]\ndefault = 4").unwrap();
    assert_eq!(params[0].default, 4.0);
    let params = with_param("key = \"gain\"\nrange = [0.0, 1.0]\ndefault = 0.25").unwrap();
    assert_eq!(params[0].default, 0.25);
}

#[test]
fn waveform_points_are_bounded_like_fft_bins() {
    let waveform = |points: &str| {
        let text =
            format!("{MINIMAL}\n[[signal]]\nkey = \"scope\"\nkind = \"waveform\"\n{points}\n");
        NovaManifest::parse(&text).map_err(|error| error.to_string())
    };
    assert!(waveform("").is_ok());
    assert!(waveform("points = 1").is_ok());
    assert!(waveform("points = 4096").is_ok());
    for bad in ["points = 0", "points = 4097", "points = 4000000000"] {
        let error = waveform(bad).unwrap_err();
        assert!(error.contains("points must be"), "{bad}: {error}");
    }
}

/// MINIMAL's header with one extra `[[param]]` body.
fn with_param(param: &str) -> std::result::Result<Vec<ResolvedParam>, String> {
    let header = MINIMAL.split("[[group]]").next().unwrap();
    let text = format!("{header}[[param]]\n{param}\n");
    NovaManifest::parse(&text)
        .map_err(|error| error.to_string())?
        .resolved_params()
        .map_err(|error| error.to_string())
}

#[test]
fn center_step_symmetric_and_custom_text() {
    let params = with_param("key = \"time\"\nrange = [1.0, 2000.0]\ncenter = 100.0").unwrap();
    let time = &params[0];
    assert_eq!(time.taper, TaperDecl::Power);
    // The center sits at mid-travel: ((100 - 1) / 1999) ^ skew = 0.5.
    assert!((((100.0 - 1.0) / 1999.0_f64).powf(time.skew) - 0.5).abs() < 1e-12);
    let params =
        with_param("key = \"trim\"\nrange = [-24.0, 24.0]\nstep = 0.5\ncustom_text = true")
            .unwrap();
    assert_eq!((params[0].step, params[0].custom_text), (0.5, true));
    let params =
        with_param("key = \"spread\"\nrange = [-1.0, 1.0]\ntaper = \"symmetric\"\nskew = 2.0")
            .unwrap();
    assert_eq!(params[0].taper, TaperDecl::Symmetric);
    // Refused: a center outside the range or with an explicit skew; a step on an int.
    assert!(
        with_param("key = \"a\"\nrange = [0.0, 1.0]\ncenter = 1.0")
            .unwrap_err()
            .contains("center")
    );
    assert!(with_param("key = \"a\"\nrange = [0.0, 1.0]\ncenter = 0.2\nskew = 2.0").is_err());
    assert!(
        with_param("key = \"a\"\nkind = \"int\"\nrange = [0.0, 8.0]\nstep = 2.0")
            .unwrap_err()
            .contains("step")
    );
    assert!(with_param("key = \"a\"\nrange = [0.0, 1.0]\nstep = 0.0").is_err());
}

#[test]
fn curves_snap_lists_smoothing_styles_and_inverted_controls() {
    // A curve gives the range and the taper.
    let params =
        with_param("key = \"tone\"\ncurve = [[0, 20], [0.5, 1000], [1, 20000]]\ndefault = 1000.0")
            .unwrap();
    let tone = &params[0];
    assert_eq!(
        (tone.taper, tone.min, tone.max),
        (TaperDecl::Curve, 20.0, 20000.0)
    );
    assert_eq!(tone.curve, vec![(0.0, 20.0), (0.5, 1000.0), (1.0, 20000.0)]);
    let params = with_param(
        "key = \"division\"\nrange = [0.0, 1000.0]\nsnap = [125.0, 250.0, 500.0]\nunit = \"ms\"",
    )
    .unwrap();
    // Without a default, the first legal value.
    assert_eq!((params[0].snap.len(), params[0].default), (3, 125.0));
    let params = with_param(
        "key = \"freq\"\nrange = [20.0, 20000.0]\nsmoothing = \"multiplicative\"\ninverted = true",
    )
    .unwrap();
    assert_eq!(params[0].smoothing, Smoothing::Multiplicative);
    assert!(params[0].inverted);
    // Refused, with the reason.
    for (param, reason) in [
        ("curve = [[0, 0], [0.5, 2], [0.4, 3], [1, 4]]", "rise"),
        ("curve = [[0, 0], [0.5, 2], [1, 1]]", "rise"),
        ("curve = [[0.1, 0], [1, 1]]", "0 to 1"),
        ("range = [0.0, 1.0]\ncurve = [[0, 0]]", "2 to"),
        (
            "range = [0.0, 2.0]\ncurve = [[0, 0], [1, 1]]",
            "min to its max",
        ),
        ("curve = [[0, 1], [1, 2]]\nskew = 2.0", "leave out"),
        ("curve = [[0, 1], [1, 2]]\ncenter = 1.5", "leave out"),
        ("kind = \"int\"\ncurve = [[0, 1], [1, 2]]", "float"),
        ("range = [0.0, 1.0]\ntaper = \"curve\"", "needs curve"),
        (
            "range = [0.0, 1.0]\nsnap = [0.5, 0.25]\ndefault = 0.5",
            "ascending",
        ),
        (
            "range = [0.0, 1.0]\nsnap = [0.5, 2.0]\ndefault = 0.5",
            "inside",
        ),
        (
            "range = [0.0, 1.0]\nsnap = [0.25, 0.5]\ndefault = 0.3",
            "one of the snap",
        ),
        (
            "range = [0.0, 1.0]\nsnap = [0.0, 0.5]\nstep = 0.5",
            "not both",
        ),
        (
            "range = [0.0, 1.0]\nsmoothing = \"multiplicative\"",
            "min > 0",
        ),
    ] {
        let error = with_param(&format!("key = \"a\"\n{param}")).unwrap_err();
        assert!(error.contains(reason), "{param}: {error}");
    }
}

#[test]
fn parse_refuses_what_would_only_fail_later() {
    // No formats, or one listed twice.
    for (formats, reason) in [
        ("formats = []", "must not be empty"),
        (
            "formats = [\"clap\", \"vst3\", \"clap\"]",
            "lists CLAP twice",
        ),
    ] {
        let text = MINIMAL.replace(
            "kind = \"effect\"",
            &format!("kind = \"effect\"\n{formats}"),
        );
        let error = NovaManifest::parse(&text).unwrap_err();
        assert_eq!(error.key(), Some("plugin.formats"), "{formats}");
        assert!(error.to_string().contains(reason), "{formats}: {error}");
    }
    // A parameter whose numbers don't resolve.
    let error = with_param("key = \"a\"\nrange = [1.0, 0.0]").unwrap_err();
    assert!(error.contains("min < max"), "{error}");
}

#[test]
fn a_centre_too_close_to_an_end_is_refused() {
    // (center - min) / (max - min) rounds to 1, then to 0: the skew would be infinite or zero.
    for (param, reason) in [
        (
            "range = [-1e17, 1.0]\ncenter = 0.5",
            "center 0.5 is too close to an end of (-100000000000000000, 1)",
        ),
        (
            "range = [0.0, 1e30]\ncenter = 1e-300",
            "is too close to an end of (0, 1000000000000000000000000000000)",
        ),
    ] {
        let error = with_param(&format!("key = \"a\"\n{param}")).unwrap_err();
        assert!(error.contains(reason), "{param}: {error}");
    }
}

#[test]
fn allowed_origins_are_exact_origins() {
    let with_origin = |origin: &str| {
        NovaManifest::parse(&format!(
            "{MINIMAL}\n[ui]\nallowed_origins = [\"{origin}\"]\n"
        ))
    };
    assert_eq!(
        with_origin("http://api.example.com:8080")
            .unwrap()
            .ui
            .allowed_origins,
        ["http://api.example.com:8080"]
    );
    for bad in [
        "https://a.com; script-src *",
        "https://*.example.com",
        "https://example.com/path",
        "example.com",
    ] {
        let error = with_origin(bad).unwrap_err();
        assert_eq!(error.key(), Some("ui.allowed_origins"), "{bad}");
    }
}

#[test]
fn a_closed_editor_is_kept_alive_only_when_asked() {
    assert!(!NovaManifest::parse(MINIMAL).unwrap().ui.keep_alive);
    let kept = NovaManifest::parse(&format!("{MINIMAL}\n[ui]\nkeep_alive = true\n")).unwrap();
    assert!(kept.ui.keep_alive);
}

#[test]
fn the_ui_background_is_a_hex_colour() {
    let mut manifest = NovaManifest::parse(MINIMAL).unwrap();
    assert_eq!(manifest.ui.background_rgb().unwrap(), None);
    manifest.ui.background = Some("#d2d1cb".into());
    assert_eq!(
        manifest.ui.background_rgb().unwrap(),
        Some((0xd2, 0xd1, 0xcb))
    );
    for bad in ["d2d1cb", "#d2d1c", "#gg0000", "#d2d1cbff", "red"] {
        manifest.ui.background = Some(bad.into());
        assert!(manifest.ui.background_rgb().is_err(), "{bad}");
    }
}

#[test]
fn non_finite_numbers_never_reach_generated_code() {
    for body in [
        "key = \"a\"\nrange = [0.0, 1.0]\nskew = nan",
        "key = \"a\"\nrange = [0.0, 1.0]\nskew = inf",
        "key = \"a\"\nrange = [0.0, 1.0]\nsmoothing_ms = nan",
        "key = \"a\"\nrange = [0.0, 1.0]\nsmoothing_ms = inf",
        "key = \"a\"\nrange = [0.0, 1.0]\nsmoothing_ms = -1.0",
        "key = \"a\"\nrange = [0.0, 1.0]\nlabels = { \"nan\" = \"x\" }",
        "key = \"a\"\nrange = [0.0, 1.0]\nlabels = { \"inf\" = \"x\" }",
    ] {
        assert!(with_param(body).is_err(), "{body}");
    }
    assert!(with_param("key = \"a\"\nrange = [0.0, 1.0]\nlabels = { \"-1e3\" = \"x\" }").is_ok());
}

#[test]
fn ui_min_size_and_max_size_bracket_size() {
    let ui = |extra: &str| {
        let text = format!("{MINIMAL}\n[ui]\nsize = [720, 480]\n{extra}\n");
        NovaManifest::parse(&text).map_err(|error| error.to_string())
    };
    let manifest = ui("").unwrap();
    assert_eq!(manifest.ui.min_size(), [720, 480]);
    assert_eq!(manifest.ui.max_size(), DEFAULT_UI_MAX_SIZE);
    assert!(ui("min_size = [400, 300]\nmax_size = [1440, 960]").is_ok());
    assert!(
        ui("min_size = [800, 300]")
            .unwrap_err()
            .contains("min_size")
    );
    assert!(
        ui("max_size = [700, 960]")
            .unwrap_err()
            .contains("max_size")
    );
    assert!(ui("min_size = [0, 300]").is_err());
    // A size above the default maximum grows the default.
    let big = NovaManifest::parse(&format!("{MINIMAL}\n[ui]\nsize = [3000, 480]\n")).unwrap();
    assert_eq!(big.ui.max_size(), [3000, 1600]);
}

#[test]
fn a_scaled_layout_keeps_its_aspect_ratio_unless_told_otherwise() {
    let ui = |extra: &str| {
        NovaManifest::parse(&format!("{MINIMAL}\n[ui]\nsize = [800, 450]\n{extra}\n"))
            .unwrap()
            .ui
    };
    let reflow = ui("");
    assert_eq!(reflow.layout, UiLayout::Reflow);
    assert!(!reflow.keeps_aspect_ratio());
    assert!(ui("keep_aspect_ratio = true").keeps_aspect_ratio());
    let scale = ui("layout = \"scale\"");
    assert_eq!(scale.layout, UiLayout::Scale);
    assert!(scale.keeps_aspect_ratio());
    assert!(!ui("layout = \"scale\"\nkeep_aspect_ratio = false").keeps_aspect_ratio());
    assert!(
        NovaManifest::parse(&format!("{MINIMAL}\n[ui]\nlayout = \"stretch\"\n")).is_err(),
        "an unknown layout is refused"
    );
}

#[test]
fn the_keyboard_default_is_host_and_editor_can_be_chosen() {
    let ui = |extra: &str| {
        NovaManifest::parse(&format!("{MINIMAL}\n[ui]\n{extra}\n")).map(|m| m.ui.keyboard)
    };
    assert_eq!(ui("").unwrap(), UiKeyboard::Host);
    assert_eq!(ui("keyboard = \"editor\"").unwrap(), UiKeyboard::Editor);
    assert_eq!(ui("keyboard = \"js\"").unwrap(), UiKeyboard::Js);
    assert!(ui("keyboard = \"native-space\"").is_err());
}

#[test]
fn no_url_means_empty_urls_not_a_placeholder() {
    let manifest = NovaManifest::parse(MINIMAL)
        .unwrap()
        .to_plugin_manifest()
        .unwrap();
    assert_eq!(manifest.homepage_url, "");
    assert_eq!(manifest.manual_url, "");
    assert_eq!(manifest.support_url, "");
}

#[test]
fn short_names_and_roles_resolve_and_are_checked() {
    let text = MINIMAL.replace(
        "default = 2000.0\n",
        "default = 2000.0\nshort_name = \"Cut\"\nrole = \"dry-wet\"\n",
    );
    let params = NovaManifest::parse(&text)
        .unwrap()
        .resolved_params()
        .unwrap();
    assert_eq!(params[0].short_name, "Cut");
    assert_eq!(params[0].role, Some(nova_params::ParamRole::DryWet));
    assert_eq!(params[1].short_name, "");
    assert_eq!(params[1].role, None);
    let cases = [
        (
            "role = \"dry-wet\"",
            "role = \"wet\"",
            "role must be one of",
        ),
        (
            "short_name = \"Cut\"",
            "short_name = \" \"",
            "1 to 31 characters",
        ),
        (
            "choices = [\"Clean\", \"Warm\"]",
            "choices = [\"Clean\", \"Warm\"]\nrole = \"dry-wet\"",
            "already has role",
        ),
    ];
    for (from, to, expected) in cases {
        let bad = text.replacen(from, to, 1);
        let error = NovaManifest::parse(&bad).unwrap_err().to_string();
        assert!(error.contains(expected), "{to:?}: {error}");
    }
}

/// A name that is more than one path component would make build, install and uninstall
/// write and delete outside their folders, so it fails when plugin.toml is read.
#[test]
fn names_that_become_file_names_are_checked_when_plugin_toml_is_read() {
    let with_name = |name: &str| {
        let text = MINIMAL.replacen("name = \"Test Delay\"", &format!("name = {name}"), 1);
        NovaManifest::parse(&text).map_err(|error| error.to_string())
    };
    for (name, why) in [
        ("\"../../x\"", "path separator"),
        ("'..\\x'", "path separator"),
        ("\"..\"", "\".\" or \"..\""),
        ("\"\"", "empty"),
        ("\" Delay\"", "space"),
        ("\"Delay.\"", "dot"),
        ("\"De\\u0007lay\"", "control character"),
        ("\"Delay: Pro\"", "':'"),
        ("\"What?\"", "'?'"),
        ("\"nul\"", "reserves"),
        ("\"COM1.5\"", "reserves"),
    ] {
        let error = with_name(name).unwrap_err();
        assert!(
            error.contains("plugin.name") && error.contains(why),
            "{name}: {error}"
        );
    }
    assert!(with_name("\"Röhre 2 (Mk II)\"").is_ok());

    for (key, file, why) in [
        ("aax_page_table", "../Pages.xml", "path separator"),
        ("aax_page_table", "C:Pages.xml", "':'"),
        ("vst3_snapshot", "..", "\".\" or \"..\""),
        ("vst3_snapshot", "shots/editor.png", "path separator"),
        ("vst3_snapshot", "editor.jpg", "PNG"),
        ("icon", "art/icon.png", "path separator"),
        ("icon", "icon.icns", "PNG"),
    ] {
        let text = MINIMAL.replace("[ids]", &format!("{key} = {file:?}\n\n[ids]"));
        let error = NovaManifest::parse(&text).unwrap_err().to_string();
        assert!(
            error.contains(&format!("plugin.{key}")) && error.contains(why),
            "{key} = {file}: {error}"
        );
    }
    let text = MINIMAL.replace("[ids]", "vst3_snapshot = \"Editor.PNG\"\n\n[ids]");
    assert!(NovaManifest::parse(&text).is_ok());
    let text = MINIMAL.replace("[ids]", "icon = \"Icon.png\"\n\n[ids]");
    let manifest = NovaManifest::parse(&text)
        .unwrap()
        .to_plugin_manifest()
        .unwrap();
    assert_eq!(manifest.plugins[0].icon.as_deref(), Some("Icon.png"));
}

/// The same check guards a [`PluginManifest`] that didn't come from plugin.toml.
#[test]
fn a_plugin_manifest_refuses_names_that_are_not_file_names() {
    let good = NovaManifest::parse(MINIMAL)
        .unwrap()
        .to_plugin_manifest()
        .unwrap();
    let mut manifest = good.clone();
    manifest.bundle_name = "../../x".into();
    let error = manifest.validate().unwrap_err().to_string();
    assert!(error.contains("plugin.name"), "{error}");
    let mut manifest = good.clone();
    manifest.plugins[0].standalone_name = "a/b".into();
    let error = manifest.validate().unwrap_err().to_string();
    assert!(error.contains("plugin.name"), "{error}");
    let mut manifest = good;
    manifest.plugins[0].aax_page_table = Some("..".into());
    let error = manifest.validate().unwrap_err().to_string();
    assert!(error.contains("plugin.aax_page_table"), "{error}");
}

#[test]
fn reversed_meta_hidden_from_generic_ui_and_choice_keys() {
    let text = MINIMAL
        .replace(
            "default = 2000.0\n",
            "default = 2000.0\nreversed = true\nmeta = true\nhide_in_generic_ui = true\n",
        )
        .replace(
            "choices = [\"Clean\", \"Warm\"]",
            "choices = [\"Clean\", \"Warm\"]\nchoice_keys = [\"clean\", \"warm\"]",
        );
    let params = NovaManifest::parse(&text)
        .unwrap()
        .resolved_params()
        .unwrap();
    assert!(params[0].reversed && params[0].meta && params[0].hide_in_generic_ui);
    assert_eq!(params[1].choice_keys, ["clean", "warm"]);
    assert!(!params[1].reversed && params[1].choice_keys.len() == 2);
    let cases = [
        (
            "choice_keys = [\"clean\", \"warm\"]",
            "choice_keys = [\"clean\"]",
            "one key per choice",
        ),
        (
            "choice_keys = [\"clean\", \"warm\"]",
            "choice_keys = [\"a\", \"a\"]",
            "unique",
        ),
        (
            "reversed = true",
            "reversed = true\nreadonly = true",
            "can't be reversed",
        ),
    ];
    for (from, to, expected) in cases {
        let bad = text.replacen(from, to, 1);
        let error = NovaManifest::parse(&bad).unwrap_err().to_string();
        assert!(error.contains(expected), "{to:?}: {error}");
    }
}

#[test]
fn a_meter_resolves_to_its_kind() {
    let text = format!(
        "{MINIMAL}\n[[param]]\nkey = \"reduction\"\nrange = [0.0, 30.0]\nunit = \"dB\"\nreadonly = true\nmeter = \"expander-gain-reduction\"\n"
    );
    let params = NovaManifest::parse(&text)
        .unwrap()
        .resolved_params()
        .unwrap();
    let meter = |key: &str| params.iter().find(|param| param.key == key).unwrap().meter;
    assert_eq!(
        meter("reduction"),
        Some(nova_params::MeterKind::ExpanderGainReduction)
    );
    assert_eq!(meter("cutoff"), None);
}

#[test]
fn every_meter_kind_has_its_aax_meter_code() {
    for (kind, code) in [
        ("input", 0),
        ("output", 1),
        ("gain-reduction", 2),
        ("expander-gain-reduction", 3),
        ("analysis", 4),
        ("other", 5),
    ] {
        assert_eq!(crate::aax::aax_meter_type(kind).unwrap(), code, "{kind}");
    }
    assert!(crate::aax::aax_meter_type("loudness").is_err());
}

#[test]
fn midi_maps_and_learn_need_a_note_input_and_a_known_controller() {
    let with_input = format!("{MINIMAL}\n[midi]\ninput = true\nlearn = true\nchannels = 16\n");
    let manifest = NovaManifest::parse(&with_input).unwrap();
    assert!(manifest.midi.learn);
    assert_eq!(manifest.midi.channels, Some(16));
    let key = &manifest.params[0].key;
    let map = |controller: &str, channel: &str| {
        format!(
            "{with_input}\n[[midi_map]]\nparam = \"{key}\"\ncontroller = \"{controller}\"\n{channel}"
        )
    };
    assert!(NovaManifest::parse(&map("cc74", "channel = 9")).is_ok());
    assert!(NovaManifest::parse(&map("pitch-bend", "")).is_ok());
    assert!(NovaManifest::parse(&map("registered-0-5", "")).is_ok());
    assert!(NovaManifest::parse(&map("assignable-127-127", "channel = 1")).is_ok());
    assert!(NovaManifest::parse(&map("assignable-128-0", "")).is_err());
    assert!(NovaManifest::parse(&map("registered-5", "")).is_err());
    assert!(NovaManifest::parse(&map("cc128", "")).is_err(), "no CC 128");
    assert!(NovaManifest::parse(&map("aftertouch", "")).is_err());
    assert!(NovaManifest::parse(&map("cc1", "channel = 16")).is_err());
    let twice = format!(
        "{}\n[[midi_map]]\nparam = \"{key}\"\ncontroller = \"cc74\"\n",
        map("cc74", "")
    );
    assert!(
        NovaManifest::parse(&twice).is_err(),
        "one controller, two parameters"
    );
    assert!(NovaManifest::parse(&format!("{MINIMAL}\n[midi]\nlearn = true\n")).is_err());
    assert!(
        NovaManifest::parse(&format!("{MINIMAL}\n[midi]\ninput = true\nchannels = 17\n")).is_err()
    );
}

#[test]
fn presets_section_sets_the_author_and_extra_tags() {
    let manifest = NovaManifest::parse(MINIMAL).unwrap();
    assert_eq!(manifest.preset_author(), "Test");
    assert!(manifest.is_known_preset_tag("Warm"));
    assert!(!manifest.is_known_preset_tag("Gritty"));
    let manifest = NovaManifest::parse(&format!(
        "{MINIMAL}\n[presets]\nauthor = \"Ann\"\ntags = [\"Gritty\"]\n"
    ))
    .unwrap();
    assert_eq!(manifest.preset_author(), "Ann");
    assert!(manifest.is_known_preset_tag("Gritty"));
    for bad in ["tags = [\"a|b\"]", "tags = [\"x\", \"x\"]", "author = \"\""] {
        assert!(
            NovaManifest::parse(&format!("{MINIMAL}\n[presets]\n{bad}\n")).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn a_native_editor_is_not_a_web_editor() {
    let manifest = NovaManifest::parse(&format!("{MINIMAL}\n[ui]\noption = \"native\"\n")).unwrap();
    assert_eq!(manifest.ui.option, UiOption::Native);
    assert_eq!(manifest.ui.option.as_str(), "native");
    assert!(!UiOption::Native.is_web());
    assert!(!UiOption::None.is_web());
    assert!(UiOption::Dom.is_web() && UiOption::R3fHybrid.is_web() && UiOption::R3fFull.is_web());
}

#[test]
fn every_example_manifest_reads_and_converts() {
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let mut read = 0;
    for entry in std::fs::read_dir(&examples).unwrap() {
        let manifest = entry
            .unwrap()
            .path()
            .join("src-plugin")
            .join(NOVA_MANIFEST_FILE);
        if !manifest.exists() {
            continue;
        }
        crate::CrateManifest::read(&manifest)
            .and_then(|manifest| manifest.to_plugin_manifest())
            .unwrap_or_else(|error| panic!("{}: {error}", manifest.display()));
        read += 1;
    }
    assert!(read >= 10, "found only {read} example manifests");
}

#[test]
fn errors_carry_the_key_and_the_file_they_are_about() {
    let text = MINIMAL.replacen("au_subtype = \"TsDl\"", "au_subtype = \"TsD\"", 1);
    let error = NovaManifest::parse(&text).unwrap_err();
    assert_eq!(error.key(), Some("ids.au_subtype"));
    assert_eq!(error.file(), None);
    assert!(matches!(error, crate::Error::Invalid { .. }));

    // A syntax error keeps the parser's own error as its source.
    let error = NovaManifest::parse("schema = ").unwrap_err();
    assert!(matches!(error, crate::Error::Parse { .. }));
    assert!(std::error::Error::source(&error).is_some());
    assert_eq!(error.key(), None);

    let dir = std::env::temp_dir().join(format!("nova_manifest_error_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(NOVA_MANIFEST_FILE);
    std::fs::write(&path, &text).unwrap();
    let error = NovaManifest::read(&path).unwrap_err();
    assert_eq!(error.file(), Some(path.as_path()));
    assert_eq!(error.key(), Some("ids.au_subtype"));
    assert!(error.to_string().starts_with(&path.display().to_string()));
    std::fs::remove_dir_all(&dir).unwrap();

    let missing = dir.join(NOVA_MANIFEST_FILE);
    assert!(matches!(
        NovaManifest::read(&missing).unwrap_err(),
        crate::Error::Read { .. }
    ));
    assert!(matches!(
        crate::discover_manifest(&dir.join("Cargo.toml")).unwrap_err(),
        crate::Error::Missing { .. }
    ));
}

mod aax;
mod ids;
mod remote_pages;
mod text;

#[test]
fn the_macos_build_settings_name_a_plist_and_entitlement_keys() {
    let with = |build: &str| NovaManifest::parse(&format!("{MINIMAL}\n[build]\n{build}\n"));
    let manifest = with(
        "macos_info_plist = \"Extra.plist\"\nmacos_entitlements = [\"com.apple.security.device.camera\"]",
    )
    .unwrap()
    .to_plugin_manifest()
    .unwrap();
    assert_eq!(manifest.macos.info_plist.as_deref(), Some("Extra.plist"));
    assert_eq!(
        manifest.macos.entitlements,
        ["com.apple.security.device.camera"]
    );
    assert_eq!(manifest.macos.minimum, None);

    for (build, why) in [
        (
            "macos_info_plist = \"plists/Extra.plist\"",
            "path separator",
        ),
        ("macos_info_plist = \"Extra.xml\"", ".plist"),
        ("macos_entitlements = [\"\"]", "entitlement key"),
        (
            "macos_entitlements = [\"com.apple.camera <true/>\"]",
            "entitlement key",
        ),
    ] {
        let error = with(build).unwrap_err().to_string();
        assert!(
            error.contains("build.macos_") && error.contains(why),
            "{build}: {error}"
        );
    }
}
