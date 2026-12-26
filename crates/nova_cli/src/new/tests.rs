//! Creating projects from the templates: each kind and rack variant, what is refused
//! before anything is written, and every template placeholder having a value.

use super::*;

#[test]
fn the_copyright_year_is_this_year() {
    assert!((2026..2200).contains(&current_year()));
}

#[test]
fn a_rack_with_another_editor_is_refused_before_anything_is_written() {
    let path = std::env::temp_dir().join(format!("nova-new-rack-ui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    let error = create(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .as_path(),
        &NewOptions {
            path: path.clone(),
            name: None,
            kind: Kind::Rack,
            ui: UiOption::Native,
            vendor: "You".into(),
            id: None,
            rack_variant: None,
        },
    )
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::Usage);
    assert_eq!(
        error.message,
        "a rack's editor is the host kit's web page: leave out `--ui native`"
    );
    assert!(!path.exists());
}

#[test]
fn placeholders_fill_and_unknown_ones_fail() {
    let values = BTreeMap::from([("NAME", "Delay".to_string())]);
    assert_eq!(fill("a {{NAME}} b", &values).unwrap(), "a Delay b");
    assert!(fill("{{NOPE}}", &values).is_err());
    assert_eq!(fill("no braces", &values).unwrap(), "no braces");
}

#[test]
fn values_are_escaped_for_the_file_they_land_in() {
    let values = BTreeMap::from([("VENDOR", r#"Dave "Wave" \ Audio"#.to_string())]);
    let fill_as = |extension: &str, text: &str| {
        fill_with(text, &values, |before, value| {
            escape_for(extension, before, value)
        })
        .unwrap()
    };
    let toml = fill_as(
        "toml",
        "# {{VENDOR}}\nvendor = \"{{VENDOR}}\"\ncopyright = \"(c) {{VENDOR}}\"\n",
    );
    assert!(
        toml.contains(r#"vendor = "Dave \"Wave\" \\ Audio""#),
        "{toml}"
    );
    assert!(
        toml.contains(r#"copyright = "(c) Dave \"Wave\" \\ Audio""#),
        "{toml}"
    );
    assert!(
        toml.starts_with(r#"# Dave "Wave" \ Audio"#),
        "comments stay readable"
    );
    let json = fill_as("json", "{ \"description\": \"{{VENDOR}} editor\" }");
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed["description"], r#"Dave "Wave" \ Audio editor"#);
    assert_eq!(
        fill_as("html", "<title>{{VENDOR}}</title>"),
        r#"<title>Dave &quot;Wave&quot; \ Audio</title>"#
    );
    assert_eq!(fill_as("md", "# {{VENDOR}}"), r#"# Dave "Wave" \ Audio"#);
}

#[test]
fn bad_inputs_are_refused_before_anything_is_written() {
    assert!(check_inputs("Delay", "You", "com.you.delay").is_ok());
    assert!(check_inputs("Delay", r#"Dave "Wave" Audio"#, "com.davewave.delay").is_ok());
    for id in ["delay", "com.you.my delay", "com..delay", "com.you.d\"x"] {
        assert_eq!(
            check_inputs("Delay", "You", id).unwrap_err().code,
            ErrorCode::Usage,
            "{id}"
        );
    }
    assert!(check_inputs("De\nlay", "You", "com.you.delay").is_err());
    assert!(check_inputs("Delay", "  ", "com.you.delay").is_err());
    for name in ["../../x", "A/B", "a\\b", "x:y", "CON"] {
        assert_eq!(
            check_inputs(name, "You", "com.you.delay").unwrap_err().code,
            ErrorCode::Usage,
            "{name}"
        );
    }
}

#[test]
fn a_failed_create_leaves_nothing_behind() {
    let root = std::env::temp_dir().join(format!("nova-new-discard-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let home = root.join("home");
    let options = |path: PathBuf| NewOptions {
        path,
        name: None,
        kind: Kind::Effect,
        ui: UiOption::Dom,
        vendor: "You".into(),
        id: Some("bad id".into()),
        rack_variant: None,
    };
    // Refused before writing: the directory is never made.
    let target = root.join("delay");
    assert!(create(&home, &options(target.clone())).is_err());
    assert!(!target.exists());
    // discard: a directory it made goes; a directory that was there stays, emptied.
    std::fs::create_dir_all(target.join("src-plugin")).unwrap();
    std::fs::write(target.join("src-plugin/plugin.toml"), "").unwrap();
    discard(&target, false);
    assert!(target.is_dir() && std::fs::read_dir(&target).unwrap().next().is_none());
    discard(&target, true);
    assert!(!target.exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_rack_project_is_built_from_the_kits_layers() {
    let root = std::env::temp_dir().join(format!("nova-new-rack-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let home = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let project = create(
        &home,
        &NewOptions {
            path: root.join("my-rack"),
            name: None,
            kind: Kind::Rack,
            ui: UiOption::Dom,
            vendor: "You".into(),
            id: None,
            rack_variant: None,
        },
    )
    .expect("a rack project");
    // The kit's layer writes over files of the layers under it: each is listed once.
    let mut listed = project.files.clone();
    listed.dedup();
    assert_eq!(listed, project.files);
    assert!(project.files.iter().all(|file| file.is_file()));
    let read = |file: &str| std::fs::read_to_string(project.path.join(file)).unwrap();
    assert!(
        read("src-plugin/Cargo.toml").contains(r#"features = ["rack", "hosting-vst3"]"#),
        "the kit, through the facade"
    );
    assert!(read("src-plugin/src/lib.rs").contains("RackSpec"));
    assert!(read("src-gui/package.json").contains("@freqlab/nova-host-kit"));
    assert!(read("src-gui/src/main.tsx").contains("RackApp"));
    // No Dsp template files: the rack's editor and plugin are the kit's.
    assert!(!project.path.join("src-gui/src/components").exists());
    assert!(!project.path.join("src-plugin/tests").exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn each_rack_variant_writes_its_plugin_toml_and_spec() {
    let home = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for (variant, kind, spec) in [
        (
            RackVariant::Effect,
            "kind = \"effect\"",
            "RackKind::Effect,",
        ),
        (RackVariant::Surround, "\"7.1.4\"", ".with_any_pair()"),
        (
            RackVariant::NoteEffect,
            "kind = \"note-effect\"",
            "RackAudio::NONE",
        ),
    ] {
        let root = std::env::temp_dir().join(format!(
            "nova-new-rack-{}-{}",
            variant.name(),
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let project = create(
            &home,
            &NewOptions {
                path: root.join("my-rack"),
                name: None,
                kind: Kind::Rack,
                ui: UiOption::Dom,
                vendor: "You".into(),
                id: None,
                rack_variant: Some(variant),
            },
        )
        .expect("a rack project");
        let read = |file: &str| std::fs::read_to_string(project.path.join(file)).unwrap();
        assert!(read("src-plugin/plugin.toml").contains(kind), "{variant:?}");
        let lib = read("src-plugin/src/lib.rs");
        assert!(lib.contains(spec), "{variant:?}: {lib}");
        assert!(!lib.contains("{{"), "{variant:?}: a placeholder left");
        let _ = std::fs::remove_dir_all(&root);
    }
    // Only a rack has variants.
    let refused = create(
        &home,
        &NewOptions {
            path: std::env::temp_dir().join("nova-new-variant-refused"),
            name: None,
            kind: Kind::Effect,
            ui: UiOption::Dom,
            vendor: "You".into(),
            id: None,
            rack_variant: Some(RackVariant::Surround),
        },
    );
    assert!(refused.is_err_and(|error| error.message.contains("--kind rack")));
}

/// A project of `kind` with editor `ui`, made in a fresh folder named after both.
fn project_with(kind: Kind, ui: UiOption) -> NewProject {
    let root = std::env::temp_dir().join(format!(
        "nova-new-{}-{}-{}",
        format!("{kind:?}").to_lowercase(),
        ui.name(),
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let home = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    create(
        &home,
        &NewOptions {
            path: root.join("my-plugin"),
            name: None,
            kind,
            ui,
            vendor: "You".into(),
            id: None,
            rack_variant: None,
        },
    )
    .expect("a project")
}

#[test]
fn each_editor_choice_gets_its_features_files_and_ui_option() {
    for kind in [Kind::Effect, Kind::Instrument] {
        for (ui, feature, option) in [
            (UiOption::Dom, "editor", "dom"),
            (UiOption::R3fFull, "editor", "r3f-full"),
            (UiOption::Native, "native-editor", "native"),
            (UiOption::None, "plugin", "none"),
        ] {
            let project = project_with(kind, ui);
            let read = |file: &str| std::fs::read_to_string(project.path.join(file)).unwrap();
            let cargo = read("src-plugin/Cargo.toml");
            // The plugin's own dependency is the first of the three `nova` lines.
            let dependency = cargo
                .lines()
                .find(|line| line.starts_with("nova = "))
                .unwrap();
            assert_eq!(
                dependency,
                format!(r#"nova = {{ workspace = true, features = ["{feature}"] }}"#),
                "{kind:?} {ui:?}"
            );
            // Nova is the facade and nothing else.
            assert!(!cargo.contains("nova_"), "{kind:?} {ui:?}: {cargo}");
            let manifest =
                nova_manifest::NovaManifest::parse(&read("src-plugin/plugin.toml")).unwrap();
            assert_eq!(manifest.ui.option.as_str(), option, "{kind:?} {ui:?}");
            let web = ui.is_web();
            assert_eq!(
                project.path.join("src-gui").exists(),
                web,
                "{kind:?} {ui:?}"
            );
            assert_eq!(project.path.join("package.json").exists(), web);
            let lib = read("src-plugin/src/lib.rs");
            let native = ui == UiOption::Native;
            assert_eq!(lib.contains("fn editor()"), native, "{kind:?} {ui:?}");
            assert_eq!(lib.contains("mod editor;"), native);
            assert_eq!(
                project.path.join("src-plugin/src/editor.rs").exists(),
                native
            );
            assert_eq!(cargo.contains("objc2-app-kit"), native);
            assert_eq!(cargo.contains("x11-dl"), native);
            assert_eq!(
                project
                    .path
                    .join("src-plugin/src/editor/view_x11.rs")
                    .exists(),
                native
            );
            assert!(!lib.contains("{{") && !read("AGENTS.md").contains("{{"));
            assert_eq!(read("AGENTS.md").contains("nova dev"), web);
            let _ = std::fs::remove_dir_all(project.path.parent().unwrap());
        }
    }
}

#[test]
fn every_template_placeholder_has_a_value() {
    let home = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates");
    let known = [
        "NAME",
        "CRATE",
        "SLUG",
        "ID",
        "VENDOR",
        "AU_MANUFACTURER",
        "AU_SUBTYPE",
        "VST3_COMPONENT",
        "NOVA_PATH",
        "YEAR",
        "RUST_TOOLCHAIN",
        "NOVA_FEATURE",
        "UI_SECTION",
        "NATIVE_EDITOR_DEPENDENCIES",
        "DSP_EDITOR",
        "EDITOR_MODULE",
        "EDITOR_SUMMARY",
        "EDITOR_LAYOUT_ROWS",
        "EDITOR_COMMAND_ROWS",
        "EDITOR_RULES",
        "README_EDITOR",
        "RACK_KIND",
        "RACK_AUDIO",
        "RACK_LATENCY",
    ];
    let values: BTreeMap<&str, String> = known.iter().map(|key| (*key, String::new())).collect();
    let mut stack = vec![home];
    let mut checked = 0;
    while let Some(directory) = stack.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "tmpl") {
                let text = std::fs::read_to_string(&path).unwrap();
                fill(&text, &values)
                    .unwrap_or_else(|error| panic!("{}: {}", path.display(), error.message));
                checked += 1;
            }
        }
    }
    assert!(checked > 10, "templates found: {checked}");
}
