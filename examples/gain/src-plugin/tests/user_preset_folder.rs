//! The user preset folder in CLAP preset discovery. Its own test binary: it points
//! `NOVA_USER_PRESETS` at a temporary folder, which no other test in the process sees.

#[test]
fn the_user_folder_is_offered_once_it_exists() {
    use nova::plugin::testing::clap_sys::factory::preset_discovery::{
        CLAP_PRESET_DISCOVERY_IS_USER_CONTENT, CLAP_PRESET_DISCOVERY_LOCATION_FILE,
    };
    let dir = std::env::temp_dir().join(format!("nova-user-folder-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    // SAFETY: set before any plugin code runs in this test binary, and only read after.
    unsafe { std::env::set_var("NOVA_USER_PRESETS", &dir) };
    let host = nova::test_host!(nova_gain, inactive);
    let user_folder = |locations: &[(u32, u32, Option<String>)]| {
        locations.iter().any(|(kind, flags, path)| {
            *kind == CLAP_PRESET_DISCOVERY_LOCATION_FILE
                && flags & CLAP_PRESET_DISCOVERY_IS_USER_CONTENT != 0
                && path.as_deref() == Some(dir.to_str().unwrap())
        })
    };
    // Missing: not declared (discovery requires locations to exist; scanning doesn't
    // create folders).
    let (locations, _) = host.discover_presets();
    assert!(!user_folder(&locations), "{locations:?}");
    assert!(!dir.exists(), "discovery didn't create it");
    // Once it exists (the first saved preset creates it), it's offered.
    std::fs::create_dir_all(&dir).unwrap();
    let (locations, _) = host.discover_presets();
    assert!(user_folder(&locations), "{locations:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
