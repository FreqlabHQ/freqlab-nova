//! Where CLAP plugins live, per the CLAP spec (`entry.h`): the OS's standard folders plus
//! every folder in `CLAP_PATH`, each searched recursively for `.clap` files or bundles.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Folders deeper than this under a search path aren't searched (a guard against symlink
/// loops and runaway trees).
const MAX_DEPTH: usize = 16;

/// The standard CLAP folders for this OS, then `CLAP_PATH`'s folders, without duplicates.
/// Folders that don't exist are included (a host may show them); [`find_plugins`] skips
/// them.
///
/// - macOS: `~/Library/Audio/Plug-Ins/CLAP`, `/Library/Audio/Plug-Ins/CLAP`
/// - Windows: `%LOCALAPPDATA%\Programs\Common\CLAP`, `%COMMONPROGRAMFILES%\CLAP`
/// - Linux: `~/.clap`, `/usr/lib/clap`
pub fn default_search_paths() -> Vec<PathBuf> {
    let mut paths = standard_paths(|name| std::env::var_os(name));
    for path in clap_path(std::env::var_os("CLAP_PATH").as_deref()) {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

/// The folders listed in a `CLAP_PATH` value (`:`-separated on Unix, `;` on Windows).
pub fn clap_path(value: Option<&OsStr>) -> Vec<PathBuf> {
    value
        .map(|value| {
            std::env::split_paths(value)
                .filter(|path| !path.as_os_str().is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn standard_paths(var: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    format_folders(var, "CLAP", ".clap", &["/usr/lib/clap"])
}

/// A format's standard folders for this OS: `folder` in the user's and then the system's
/// plug-in folders on macOS and Windows; on Linux `linux_home` in the home folder, then
/// `linux_system`.
fn format_folders(
    var: impl Fn(&str) -> Option<OsString>,
    folder: &str,
    linux_home: &str,
    linux_system: &[&str],
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if cfg!(target_os = "macos") {
        if let Some(home) = var("HOME") {
            paths.push(
                PathBuf::from(home)
                    .join("Library/Audio/Plug-Ins")
                    .join(folder),
            );
        }
        paths.push(PathBuf::from("/Library/Audio/Plug-Ins").join(folder));
    } else if cfg!(windows) {
        if let Some(local) = var("LOCALAPPDATA") {
            paths.push(
                PathBuf::from(local)
                    .join("Programs")
                    .join("Common")
                    .join(folder),
            );
        }
        if let Some(common) = var("COMMONPROGRAMFILES") {
            paths.push(PathBuf::from(common).join(folder));
        }
    } else {
        if let Some(home) = var("HOME") {
            paths.push(PathBuf::from(home).join(linux_home));
        }
        paths.extend(linux_system.iter().map(PathBuf::from));
    }
    paths
}

impl crate::PluginFormat {
    /// The plugin format a file or bundle is, by its extension (`.clap`, `.vst3`, `.lv2`,
    /// and on macOS `.component`).
    pub fn from_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "clap" => Some(Self::Clap),
            "vst3" => Some(Self::Vst3),
            "lv2" => Some(Self::Lv2),
            "component" if cfg!(target_os = "macos") => Some(Self::Au),
            _ => None,
        }
    }
}

/// The standard VST3 folders for this OS (Steinberg's "Plug-in Locations").
pub fn vst3_search_paths() -> Vec<PathBuf> {
    vst3_paths(|name| std::env::var_os(name))
}

fn vst3_paths(var: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    format_folders(
        var,
        "VST3",
        ".vst3",
        &["/usr/lib/vst3", "/usr/local/lib/vst3"],
    )
}

/// The folders of every format this host loads: CLAP's ([`default_search_paths`]),
/// VST3's, LV2's and, on macOS, the Audio Unit folders.
pub fn all_search_paths() -> Vec<PathBuf> {
    let mut paths = default_search_paths();
    paths.extend(vst3_search_paths());
    paths.extend(crate::lv2::lv2_search_paths());
    #[cfg(target_os = "macos")]
    paths.extend(crate::au::default_search_paths());
    paths.dedup();
    paths
}

/// Every plugin file or bundle of a format this host loads (`.clap`, `.vst3`, `.lv2`,
/// `.component`) under `paths`, searched recursively but not inside bundles, sorted and
/// without duplicates. Unreadable folders are skipped.
pub fn find_plugins(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for path in paths {
        if crate::PluginFormat::from_path(path).is_some() && path.exists() {
            found.push(path.clone());
        } else {
            walk(path, 0, &mut found);
        }
    }
    found.sort();
    found.dedup();
    found
}

fn walk(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if crate::PluginFormat::from_path(&path).is_some() {
            found.push(path);
        } else if path.is_dir() {
            walk(&path, depth + 1, found);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clap_path_splits_like_the_os_path_and_skips_empty_entries() {
        let joined = std::env::join_paths(["/a/b", "/c"]).unwrap();
        assert_eq!(
            clap_path(Some(&joined)),
            [PathBuf::from("/a/b"), PathBuf::from("/c")]
        );
        assert!(clap_path(None).is_empty());
        assert!(clap_path(Some(OsStr::new(""))).is_empty());
    }

    #[test]
    fn the_standard_folders_follow_the_clap_spec() {
        let paths = standard_paths(|name| match name {
            "HOME" => Some("/home/u".into()),
            "LOCALAPPDATA" => Some("C:\\Users\\u\\AppData\\Local".into()),
            "COMMONPROGRAMFILES" => Some("C:\\Program Files\\Common Files".into()),
            _ => None,
        });
        if cfg!(target_os = "macos") {
            assert_eq!(
                paths,
                [
                    PathBuf::from("/home/u/Library/Audio/Plug-Ins/CLAP"),
                    PathBuf::from("/Library/Audio/Plug-Ins/CLAP")
                ]
            );
        } else if cfg!(windows) {
            assert_eq!(paths.len(), 2);
            assert!(paths[0].ends_with("Programs\\Common\\CLAP"));
            assert!(paths[1].ends_with("Common Files\\CLAP"));
        } else {
            assert_eq!(
                paths,
                [
                    PathBuf::from("/home/u/.clap"),
                    PathBuf::from("/usr/lib/clap")
                ]
            );
        }
    }

    #[test]
    fn the_standard_vst3_folders_follow_steinbergs_plug_in_locations() {
        let paths = vst3_paths(|name| match name {
            "HOME" => Some("/home/u".into()),
            "LOCALAPPDATA" => Some("C:\\Users\\u\\AppData\\Local".into()),
            "COMMONPROGRAMFILES" => Some("C:\\Program Files\\Common Files".into()),
            _ => None,
        });
        if cfg!(target_os = "macos") {
            assert_eq!(
                paths,
                [
                    PathBuf::from("/home/u/Library/Audio/Plug-Ins/VST3"),
                    PathBuf::from("/Library/Audio/Plug-Ins/VST3")
                ]
            );
        } else if cfg!(windows) {
            assert_eq!(paths.len(), 2);
            assert!(paths[0].ends_with("Programs\\Common\\VST3"));
            assert!(paths[1].ends_with("Common Files\\VST3"));
        } else {
            assert_eq!(
                paths,
                [
                    PathBuf::from("/home/u/.vst3"),
                    PathBuf::from("/usr/lib/vst3"),
                    PathBuf::from("/usr/local/lib/vst3")
                ]
            );
        }
    }

    #[test]
    fn plugins_are_found_recursively_but_not_inside_bundles() {
        let root = std::env::temp_dir().join(format!("nova-clap-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Vendor/Sub")).unwrap();
        std::fs::create_dir_all(root.join("Bundle.clap/Contents/MacOS")).unwrap();
        std::fs::write(root.join("Bundle.clap/Contents/MacOS/Inner.clap"), b"").unwrap();
        std::fs::write(root.join("Vendor/Sub/Deep.CLAP"), b"").unwrap();
        std::fs::write(root.join("Vendor/readme.txt"), b"").unwrap();
        std::fs::create_dir_all(root.join("Effect.vst3/Contents/MacOS")).unwrap();
        let found = find_plugins(&[root.clone(), root.join("missing")]);
        assert_eq!(
            found,
            [
                root.join("Bundle.clap"),
                root.join("Effect.vst3"),
                root.join("Vendor/Sub/Deep.CLAP")
            ]
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
