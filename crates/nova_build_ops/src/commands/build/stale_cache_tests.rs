use std::fs;
use std::path::PathBuf;

use super::cmake_cache::remove_stale_cmake_cache;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nova-stale-cache-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn removes_a_cache_configured_from_another_source() {
    let root = temp_dir("moved");
    let (old, new, build) = (root.join("old"), root.join("new"), root.join("build"));
    for dir in [&old, &new, &build] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(
        build.join("CMakeCache.txt"),
        format!("CMAKE_HOME_DIRECTORY:INTERNAL={}\n", old.display()),
    )
    .unwrap();
    remove_stale_cmake_cache(&root, &build, &new).unwrap();
    assert!(!build.exists());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn refuses_to_remove_a_stale_cache_outside_its_root() {
    let root = temp_dir("outside");
    let (old, new) = (root.join("old"), root.join("new"));
    let (inside, build) = (root.join("inside"), root.join("build"));
    for dir in [&old, &new, &inside, &build] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(
        build.join("CMakeCache.txt"),
        format!("CMAKE_HOME_DIRECTORY:INTERNAL={}\n", old.display()),
    )
    .unwrap();
    assert!(remove_stale_cmake_cache(&inside, &build, &new).is_err());
    assert!(build.join("CMakeCache.txt").exists());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn keeps_a_matching_cache_and_ignores_missing_ones() {
    let root = temp_dir("same");
    let (source, build) = (root.join("source"), root.join("build"));
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(&build).unwrap();
    remove_stale_cmake_cache(&root, &build, &source).unwrap();
    assert!(build.exists(), "no cache: nothing to do");
    fs::write(
        build.join("CMakeCache.txt"),
        format!("CMAKE_HOME_DIRECTORY:INTERNAL={}\n", source.display()),
    )
    .unwrap();
    remove_stale_cmake_cache(&root, &build, &source).unwrap();
    assert!(build.join("CMakeCache.txt").exists());
    let _ = fs::remove_dir_all(root);
}
