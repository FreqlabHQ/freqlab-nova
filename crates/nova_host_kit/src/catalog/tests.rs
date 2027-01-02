use super::*;
use nova_plugin_host::PortSummary;

fn plugin(
    format: PluginFormat,
    id: &str,
    name: &str,
    vendor: &str,
    features: &[&str],
    outputs: Option<Vec<u32>>,
) -> PluginDescription {
    PluginDescription {
        format,
        id: id.into(),
        name: name.into(),
        vendor: vendor.into(),
        version: "1.0".into(),
        description: String::new(),
        url: String::new(),
        manual_url: String::new(),
        support_url: String::new(),
        features: features.iter().map(|f| (*f).to_owned()).collect(),
        path: PathBuf::from(format!("/plugins/{name}")),
        index: 0,
        clap_version: String::new(),
        modified: None,
        ports: outputs.map(|outputs| PortSummary {
            audio_inputs: vec![2],
            audio_outputs: outputs,
            note_inputs: 1,
            ..PortSummary::default()
        }),
    }
}

fn entries(library: &UserLibrary) -> Vec<CatalogEntry> {
    let v3 = HashSet::from(["aumu:Syn3:Demo".to_owned()]);
    [
        plugin(
            PluginFormat::Clap,
            "com.a.verb",
            "Hall Verb",
            "Acme",
            &["audio-effect"],
            Some(vec![2]),
        ),
        plugin(
            PluginFormat::Vst3,
            "com.a.verb",
            "Hall Verb",
            "Acme",
            &["audio-effect"],
            Some(vec![2]),
        ),
        plugin(
            PluginFormat::Clap,
            "com.b.synth",
            "Big Synth",
            "Beta",
            &["instrument"],
            Some(vec![2, 2]),
        ),
        plugin(
            PluginFormat::Clap,
            "com.b.up",
            "Upmix",
            "Beta",
            &["audio-effect"],
            Some(vec![6]),
        ),
        plugin(
            PluginFormat::Au,
            "aumu:Syn3:Demo",
            "Tiny",
            "Demo",
            &[],
            None,
        ),
    ]
    .iter()
    .map(|d| entry(d, library, &v3))
    .collect()
}

fn names(found: Vec<&CatalogEntry>) -> Vec<String> {
    found
        .iter()
        .map(|e| format!("{} {}", e.name, e.format))
        .collect()
}

#[test]
fn entries_describe_kind_layout_and_format() {
    let all = entries(&UserLibrary::default());
    assert_eq!(all[2].kind, Kind::Instrument);
    assert_eq!(all[3].layout, LayoutClass::Surround);
    assert_eq!(all[4].format, "AUv3");
    assert_eq!(all[4].kind, Kind::Instrument, "from the AU type");
    assert_eq!(all[4].layout, LayoutClass::Unknown);
    assert_eq!(all[0].identifier, "clap:com.a.verb");
}

#[test]
fn search_and_filters_combine() {
    let all = entries(&UserLibrary::default());
    let q = |query: CatalogQuery| names(query_fn(&all, &query));
    fn query_fn<'a>(all: &'a [CatalogEntry], q: &CatalogQuery) -> Vec<&'a CatalogEntry> {
        query(all, q)
    }
    assert_eq!(
        q(CatalogQuery {
            text: "verb".into(),
            ..Default::default()
        }),
        ["Hall Verb CLAP", "Hall Verb VST3"]
    );
    assert_eq!(
        q(CatalogQuery {
            text: "hall vst3".into(),
            ..Default::default()
        }),
        ["Hall Verb VST3"]
    );
    assert_eq!(
        q(CatalogQuery {
            kinds: vec![Kind::Instrument],
            ..Default::default()
        }),
        ["Big Synth CLAP", "Tiny AUv3"]
    );
    assert_eq!(
        q(CatalogQuery {
            vendor: Some("beta".into()),
            layouts: vec![LayoutClass::Surround],
            ..Default::default()
        }),
        ["Upmix CLAP"]
    );
    assert_eq!(
        q(CatalogQuery {
            formats: vec!["auv3".into()],
            ..Default::default()
        }),
        ["Tiny AUv3"]
    );
    assert_eq!(vendors(&all), ["Acme", "Beta", "Demo"]);
}

#[test]
fn favourites_sort_first_and_recent_keeps_pick_order() {
    let mut library = UserLibrary::default();
    library.set_favourite("clap:com.b.up", true);
    library.picked("clap:com.a.verb");
    library.picked("clap:com.b.synth");
    library.picked("clap:com.a.verb");
    let all = entries(&library);
    assert_eq!(
        names(query(&all, &CatalogQuery::default()))[0],
        "Upmix CLAP"
    );
    assert_eq!(
        names(query(
            &all,
            &CatalogQuery {
                recent_only: true,
                ..Default::default()
            }
        )),
        ["Hall Verb CLAP", "Big Synth CLAP"]
    );
    assert_eq!(
        names(query(
            &all,
            &CatalogQuery {
                favourites_only: true,
                ..Default::default()
            }
        )),
        ["Upmix CLAP"]
    );
    for n in 0..30 {
        library.picked(&format!("clap:{n}"));
    }
    assert_eq!(library.recent.len(), RECENT_LIMIT);
}

#[test]
fn the_library_survives_a_bad_file_and_round_trips() {
    let dir = std::env::temp_dir().join(format!("nova-host-kit-library-{}", std::process::id()));
    let path = dir.join("library.json");
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(&path, b"{ not json").unwrap();
    assert_eq!(UserLibrary::load(&path), UserLibrary::default());
    let mut library = UserLibrary::default();
    library.set_favourite("clap:x", true);
    library.picked("clap:y");
    library.save(&path).unwrap();
    assert_eq!(UserLibrary::load(&path), library);
    assert_eq!(
        UserLibrary::load(&dir.join("missing.json")),
        UserLibrary::default()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn two_catalogs_on_one_folder_keep_each_others_favourites() {
    let dir = crate::testing::scratch("shared-library");
    let config = || CatalogConfig {
        helper: Err(HelperError::Missing),
        ..CatalogConfig::in_folder(&dir)
    };
    let (mut one, mut two) = (Catalog::open(config()), Catalog::open(config()));
    one.set_favourite("clap:a", true);
    two.set_favourite("clap:b", true);
    one.picked("clap:c");
    let saved = UserLibrary::load(&dir.join("library.json"));
    assert!(saved.favourites.contains("clap:a") && saved.favourites.contains("clap:b"));
    assert_eq!(saved.recent, vec!["clap:c"]);
    // Each write went through a file of its own, and none is left.
    let left: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name())
        .filter(|name| name.to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
    // The registry's Audio Units are listed straight after opening, without a scan.
    #[cfg(target_os = "macos")]
    assert!(
        Catalog::open(config())
            .plugins()
            .iter()
            .any(|plugin| plugin.format == PluginFormat::Au)
    );
}

#[test]
fn the_first_change_in_a_new_data_folder_is_locked_and_saved() {
    let dir = crate::testing::scratch("new-library").join("not/made/yet");
    let mut catalog = Catalog::open(CatalogConfig {
        helper: Err(HelperError::Missing),
        ..CatalogConfig::in_folder(&dir)
    });
    catalog.set_favourite("clap:a", true);
    assert!(
        dir.join("library.json.lock").is_file(),
        "the lock was taken"
    );
    let saved = UserLibrary::load(&dir.join("library.json"));
    assert!(saved.favourites.contains("clap:a"));
}

#[test]
fn a_library_file_that_cant_be_read_is_never_written_over() {
    let dir = crate::testing::scratch("unreadable-library");
    let path = dir.join("library.json");
    let unreadable = br#"{ "favourites": "from a newer version" }"#;
    std::fs::write(&path, unreadable).unwrap();
    let mut catalog = Catalog::open(CatalogConfig {
        helper: Err(HelperError::Missing),
        ..CatalogConfig::in_folder(&dir)
    });
    catalog.set_favourite("clap:a", true);
    catalog.picked("clap:b");
    assert_eq!(std::fs::read(&path).unwrap(), unreadable);
    // The changes still hold in this instance.
    assert!(catalog.library().favourites.contains("clap:a"));
    assert_eq!(catalog.library().recent, vec!["clap:b"]);
}

#[test]
fn a_favourite_is_saved_where_the_lock_cant_be_taken() {
    let dir = crate::testing::scratch("unlocked-library");
    std::fs::create_dir(dir.join("library.json.lock")).unwrap();
    let mut catalog = Catalog::open(CatalogConfig {
        helper: Err(HelperError::Missing),
        ..CatalogConfig::in_folder(&dir)
    });
    catalog.set_favourite("clap:a", true);
    let saved = UserLibrary::load(&dir.join("library.json"));
    assert!(saved.favourites.contains("clap:a"));
}

#[test]
fn a_rescan_without_a_helper_says_so() {
    let dir = std::env::temp_dir().join(format!("nova-host-kit-nohelper-{}", std::process::id()));
    let mut config = CatalogConfig::in_folder(&dir);
    config.helper = Err(HelperError::Untrusted(vec![
        crate::helper::UntrustedHelper {
            path: "/shared/nova-plugin-scanner".into(),
            reason: "owned by user 502, not by this user or root".into(),
        },
    ]));
    let mut catalog = Catalog::open(config);
    catalog.rescan(false, &[]);
    assert_eq!(
        catalog.progress().error.as_deref(),
        Some(
            "no scanner helper: /shared/nova-plugin-scanner isn't used: owned by user \
             502, not by this user or root"
        )
    );
    assert!(!catalog.poll());
}

/// A catalog in `dir` that scans no folders, with a helper that is never run.
fn quiet_catalog(dir: &Path) -> Catalog {
    Catalog::open(CatalogConfig {
        search_paths: Vec::new(),
        helper: Ok(dir.join("nova-plugin-scanner")),
        ..CatalogConfig::in_folder(dir)
    })
}

/// Polls until the running scan has been picked up.
fn finish(catalog: &mut Catalog) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while catalog.progress().running {
        assert!(std::time::Instant::now() < deadline, "the scan never ended");
        catalog.poll();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn one_instance_scans_at_a_time_and_the_other_starts_from_its_list() {
    let dir = crate::testing::scratch("shared-scan");
    let cache = dir.join("plugins.json");
    let file = dir.join("Found.clap");
    std::fs::write(&file, b"").unwrap();
    // Opened before the other instance's scan ends: its list is empty.
    let mut catalog = quiet_catalog(&dir);
    let other = ScanLock::try_take(&cache).expect("the lock is free");
    assert!(ScanLock::try_take(&cache).is_none(), "the lock is held");

    catalog.rescan(false, &[]);
    let progress = catalog.progress();
    assert!(progress.running && progress.waiting, "{progress:?}");
    assert!(!catalog.poll(), "still waiting");

    // The other instance saves what it found and lets go.
    let mut found = plugin(PluginFormat::Clap, "found", "Found", "Acme", &[], None);
    found.path = file;
    let mut list = KnownPluginList::new();
    list.add(found);
    list.save(&cache).unwrap();
    drop(other);

    assert!(catalog.poll(), "the other instance's list is shown");
    assert!(!catalog.progress().waiting);
    assert!(catalog.find("clap:found").is_some());
    finish(&mut catalog);
    assert!(catalog.find("clap:found").is_some());
    assert!(
        KnownPluginList::load(&cache)
            .unwrap()
            .find_identifier("clap:found")
            .is_some()
    );
    assert!(
        ScanLock::try_take(&cache).is_some(),
        "the scan let go of the lock"
    );
}

#[test]
fn giving_up_a_wait_stops_it_and_a_later_rescan_reads_the_list_again() {
    let dir = crate::testing::scratch("shared-scan-stop");
    let cache = dir.join("plugins.json");
    let mut catalog = quiet_catalog(&dir);
    let other = ScanLock::try_take(&cache).expect("the lock is free");
    catalog.rescan(true, &[]);
    catalog.stop_scan();
    let progress = catalog.progress();
    assert!(
        !progress.running && !progress.waiting && progress.stopped,
        "{progress:?}"
    );
    assert!(!catalog.poll());
    drop(other);

    // Saved by another instance after this one opened.
    let file = dir.join("Later.clap");
    std::fs::write(&file, b"").unwrap();
    let mut later = plugin(PluginFormat::Clap, "later", "Later", "Acme", &[], None);
    later.path = file;
    let mut list = KnownPluginList::new();
    list.add(later);
    list.save(&cache).unwrap();
    catalog.rescan(false, &[]);
    assert!(
        catalog.find("clap:later").is_some(),
        "shown as soon as the scan starts"
    );
    finish(&mut catalog);
    assert!(catalog.find("clap:later").is_some());
}

#[test]
fn an_added_plugin_stays_listed_when_the_list_is_read_again() {
    let dir = crate::testing::scratch("added-survives");
    let mut catalog = quiet_catalog(&dir);
    let mut build = plugin(PluginFormat::Clap, "dev", "Dev Build", "Acme", &[], None);
    build.path = dir.join("elsewhere/Dev Build.clap");
    catalog.add(build);
    catalog.rescan(false, &[]);
    finish(&mut catalog);
    assert!(catalog.find("clap:dev").is_some());
}
