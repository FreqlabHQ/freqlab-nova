//! Names from plugin.toml that become file names, deletes that stay inside their folder,
//! and the copies and checks every command makes of its paths.
//!
//! A bundle is `<name>.clap`, an app `<standalone_name>.app`, a release folder
//! `<package>-<version>`; build, install and uninstall replace or remove what is at those
//! paths. So a name is checked to be one file-name component before any path is made from
//! it ([`check_file_name`], when the manifest is read), and every delete names the folder
//! it must stay inside ([`remove_inside`]).

use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::Result;

/// Why `name` can't be a file name on every system Nova builds for, or `None` when it
/// can. The rule is `nova_manifest`'s, the one plugin.toml is read with, so a name is
/// judged the same way wherever it comes from (`nova new --name`, a company name for an
/// installer).
pub fn file_name_problem(name: &str) -> Option<String> {
    nova_manifest::file_name::check_file_name(name)
        .err()
        .map(|problem| problem.to_string())
}

/// Fails, as a manifest error, unless `name` (plugin.toml's `key`) can be a file name.
pub(crate) fn check_file_name(key: &str, name: &str) -> Result<()> {
    match file_name_problem(name) {
        None => Ok(()),
        Some(problem) => Err(crate::error::manifest(format!(
            "{key} {name:?} names files and folders, so it {problem}"
        ))),
    }
}

/// Fails, naming what was refused (`action`: "remove"), unless `path` is strictly inside
/// `root` by its components.
fn ensure_inside(root: &Path, path: &Path, action: &str) -> Result<()> {
    let inside = path.strip_prefix(root).is_ok_and(|rest| {
        let mut components = rest.components().peekable();
        components.peek().is_some()
            && components.all(|component| matches!(component, Component::Normal(_)))
    });
    if inside {
        Ok(())
    } else {
        Err(format!(
            "refusing to {action} {}: it is not inside {}",
            path.display(),
            root.display()
        )
        .into())
    }
}

/// Removes the file or folder at `path` if there is one. `path` must be strictly inside
/// `root`, by its components: anything else (a `..`, another folder, `root` itself) is an
/// error and nothing is removed.
pub(crate) fn remove_inside(root: &Path, path: &Path) -> Result<()> {
    ensure_inside(root, path, "remove")?;
    // Not `exists()`: a dangling symlink is still something to remove, and a symlink to a
    // folder is removed as the link it is.
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    if metadata.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

/// Makes the folder `dir` (inside `root`) whole or not at all. `fill` is given an empty
/// folder beside it, `<dir>.partial`, which takes `dir`'s place once `fill` succeeds. A
/// run that fails or is killed part-way leaves no `dir` for a later run to take as made,
/// only the partial folder, which the next call clears.
pub(crate) fn make_dir_whole(
    root: &Path,
    dir: &Path,
    fill: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let mut partial = dir.as_os_str().to_owned();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    remove_inside(root, &partial)?;
    fs::create_dir_all(&partial)?;
    fill(&partial)?;
    remove_inside(root, dir)?;
    fs::rename(&partial, dir)?;
    Ok(())
}

/// Copies the file or folder at `from` to `to`. A file replaces a file at `to`; a folder
/// needs `to` free, so two trees are never merged.
///
/// A folder is copied as it is: a symlink in it stays a link with the same target (it is
/// never followed), and each file keeps its permissions and, on macOS, its extended
/// attributes. So a signed bundle is still validly signed where it lands, and a framework's
/// `Versions/Current` link is not turned into a second copy of the framework.
pub(crate) fn copy_path(from: &Path, to: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(from)?;
    if metadata.is_symlink() {
        copy_link(from, to)?;
    } else if metadata.is_dir() {
        fs::create_dir(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_path(&entry.path(), &to.join(entry.file_name()))?;
        }
        fs::set_permissions(to, metadata.permissions())?;
    } else {
        fs::copy(from, to)?;
    }
    Ok(())
}

#[cfg(unix)]
fn copy_link(from: &Path, to: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(fs::read_link(from)?, to)
}

#[cfg(windows)]
fn copy_link(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::{symlink_dir, symlink_file};
    let target = fs::read_link(from)?;
    if fs::metadata(from).is_ok_and(|target| target.is_dir()) {
        symlink_dir(target, to)
    } else {
        symlink_file(target, to)
    }
}

/// Replaces the file or folder at `path`, which must be strictly inside `root` (as for
/// [`remove_inside`]), with what `fill` puts at the path it is given.
///
/// `fill` works on a hidden sibling of `path`, and only when it has succeeded is the old
/// entry moved aside and the new one renamed into place. So a failure leaves what was at
/// `path` untouched, and nothing reading the folder meets a half-written entry under the
/// real name. The sibling's name starts with a dot and ends in `.nova-staged` (or
/// `.nova-retired` for the old entry on its way out): no plug-in scanner takes either for
/// a plug-in.
pub(crate) fn replace_inside(
    root: &Path,
    path: &Path,
    fill: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| format!("no file name in {}", path.display()))?
        .to_string_lossy();
    let staged = path.with_file_name(format!(".{name}.nova-staged"));
    let retired = path.with_file_name(format!(".{name}.nova-retired"));
    ensure_inside(root, path, "replace")?;
    // Left by a run that was killed part-way. One killed between the two renames left
    // the old entry retired with nothing under the real name: it goes back first, so a
    // failure below still leaves it in place.
    remove_inside(root, &staged)?;
    if fs::symlink_metadata(path).is_err() && fs::symlink_metadata(&retired).is_ok() {
        fs::rename(&retired, path)?;
    } else {
        remove_inside(root, &retired)?;
    }

    if let Err(error) = fill(&staged) {
        remove_inside(root, &staged)?;
        return Err(error);
    }
    let had_old = fs::symlink_metadata(path).is_ok();
    if had_old {
        // A folder can't be renamed over one that isn't empty, so the old entry steps
        // aside first.
        if let Err(error) = fs::rename(path, &retired) {
            remove_inside(root, &staged)?;
            return Err(error.into());
        }
    }
    if let Err(error) = fs::rename(&staged, path) {
        if had_old {
            fs::rename(&retired, path)?;
        }
        remove_inside(root, &staged)?;
        return Err(error.into());
    }
    remove_inside(root, &retired)
}

/// The file at `path`, or every file under the folder at `path`, sorted.
pub(crate) fn files_in(path: &Path) -> Result<Vec<PathBuf>> {
    fn collect(path: &Path, files: &mut Vec<PathBuf>) -> std::io::Result<()> {
        if path.is_dir() {
            for entry in fs::read_dir(path)? {
                collect(&entry?.path(), files)?;
            }
        } else {
            files.push(path.to_path_buf());
        }
        Ok(())
    }
    let mut files = Vec::new();
    collect(path, &mut files)?;
    files.sort();
    Ok(files)
}

/// Fails, naming `description`, unless there is something at `path`.
pub(crate) fn ensure_exists(path: &Path, description: &str) -> Result<()> {
    if path.exists() {
        Ok(())
    } else {
        Err(format!("{description} not found: {}", path.display()).into())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_folder_is_made_whole_or_not_at_all() {
        let root = nova_files::PrivateTempDir::new("nova-whole-dir").unwrap();
        let dir = root.path().join("tools").join("1.2.3");
        let partial = root.path().join("tools").join("1.2.3.partial");

        // A fill that fails leaves no folder to take for a finished one.
        let failed = make_dir_whole(root.path(), &dir, |partial| {
            fs::write(partial.join("half"), b"x")?;
            Err("the archive was cut short".into())
        });
        assert_eq!(failed.unwrap_err().to_string(), "the archive was cut short");
        assert!(!dir.exists());
        assert!(partial.join("half").exists());

        // The next run starts from an empty folder and puts it in place.
        make_dir_whole(root.path(), &dir, |partial| {
            assert_eq!(fs::read_dir(partial)?.count(), 0);
            fs::write(partial.join("tool"), b"whole")?;
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read(dir.join("tool")).unwrap(), b"whole");
        assert!(!partial.exists());

        // An older folder at the place is replaced, not merged into.
        make_dir_whole(root.path(), &dir, |partial| {
            fs::write(partial.join("newer"), b"n")?;
            Ok(())
        })
        .unwrap();
        assert!(dir.join("newer").exists());
        assert!(!dir.join("tool").exists());

        // Never outside the folder it is told to stay in.
        let outside = std::env::temp_dir().join("nova-whole-dir-elsewhere");
        assert!(make_dir_whole(root.path(), &outside, |_| Ok(())).is_err());
        assert!(!outside.exists());
    }

    #[test]
    fn files_in_lists_a_file_or_a_folders_files_in_order() {
        let root = nova_files::PrivateTempDir::new("nova-files-in").unwrap();
        let bundle = root.path().join("Gain.vst3");
        fs::create_dir_all(bundle.join("Contents/x86_64-win")).unwrap();
        fs::write(bundle.join("Contents/x86_64-win/Gain.vst3"), b"").unwrap();
        fs::write(bundle.join("Contents/a.json"), b"").unwrap();
        assert_eq!(
            files_in(&bundle).unwrap(),
            [
                bundle.join("Contents/a.json"),
                bundle.join("Contents/x86_64-win/Gain.vst3")
            ]
        );
        let file = bundle.join("Contents/a.json");
        assert_eq!(files_in(&file).unwrap(), vec![file]);
    }

    pub(crate) const HOSTILE_NAMES: [&str; 12] = [
        "",
        ".",
        "..",
        "../../x",
        "a/b",
        "a\\b",
        "x:y",
        "CON",
        "nul.txt",
        "tab\there",
        "trailing.",
        " padded ",
    ];

    #[test]
    fn ordinary_product_names_are_file_names() {
        for name in [
            "Nova Gain",
            "Tone & Drive",
            "Délai 2.0",
            "AC-DC (Mk II)",
            "1.0.0-beta.1+build5",
            "Console",
        ] {
            assert_eq!(file_name_problem(name), None, "{name}");
        }
    }

    #[test]
    fn names_that_would_leave_their_folder_or_fail_on_windows_are_refused() {
        for name in HOSTILE_NAMES {
            assert!(file_name_problem(name).is_some(), "{name:?}");
            let error = check_file_name("[plugin] name", name).unwrap_err();
            assert_eq!(error.kinds(), [crate::ErrorKind::Manifest]);
        }
    }

    #[test]
    fn a_delete_outside_its_root_removes_nothing() {
        let base = std::env::temp_dir().join(format!("nova-remove-inside-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("root");
        let outside = base.join("outside");
        fs::create_dir_all(root.join("bundle")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep"), "").unwrap();

        for path in [
            root.clone(),
            outside.clone(),
            root.join(".."),
            root.join("../outside"),
            root.join("bundle/../../outside"),
            base.clone(),
        ] {
            assert!(remove_inside(&root, &path).is_err(), "{}", path.display());
        }
        assert!(outside.join("keep").exists());
        assert!(root.join("bundle").exists());

        remove_inside(&root, &root.join("bundle")).unwrap();
        assert!(!root.join("bundle").exists());
        // Nothing there is not an error.
        remove_inside(&root, &root.join("bundle")).unwrap();
        fs::remove_dir_all(&base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_link_inside_the_root_is_removed_without_touching_what_it_points_to() {
        let base = std::env::temp_dir().join(format!("nova-remove-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("root");
        let outside = base.join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep"), "").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();

        remove_inside(&root, &root.join("link")).unwrap();
        assert!(!root.join("link").exists());
        assert!(outside.join("keep").exists());
        fs::remove_dir_all(&base).unwrap();
    }

    /// The names in `folder`, sorted.
    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_failed_replacement_leaves_the_old_entry_and_nothing_else() {
        let base = std::env::temp_dir().join(format!("nova-replace-fail-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let bundle = base.join("Plugin.clap");
        fs::create_dir_all(&bundle).unwrap();
        fs::write(bundle.join("binary"), "old").unwrap();

        let error = replace_inside(&base, &bundle, |staged| {
            fs::create_dir(staged)?;
            fs::write(staged.join("binary"), "half")?;
            Err("the disk filled up".into())
        })
        .unwrap_err();

        assert_eq!(error.to_string(), "the disk filled up");
        assert_eq!(fs::read_to_string(bundle.join("binary")).unwrap(), "old");
        assert_eq!(names(&base), ["Plugin.clap"]);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_bundle_retired_by_a_killed_run_is_put_back_before_replacing() {
        let base = std::env::temp_dir().join(format!("nova-replace-kill-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        // Killed between the two renames: the old bundle retired, nothing at the name.
        let retired = base.join(".Plugin.clap.nova-retired");
        fs::create_dir_all(&retired).unwrap();
        fs::write(retired.join("binary"), "old").unwrap();
        let bundle = base.join("Plugin.clap");

        let error = replace_inside(&base, &bundle, |_| Err("the build failed".into())).unwrap_err();

        assert_eq!(error.to_string(), "the build failed");
        assert_eq!(names(&base), ["Plugin.clap"]);
        assert_eq!(fs::read_to_string(bundle.join("binary")).unwrap(), "old");

        // With a bundle at the name, a retired one is only a leftover.
        fs::create_dir_all(&retired).unwrap();
        replace_inside(&base, &bundle, |staged| Ok(fs::write(staged, "new")?)).unwrap();
        assert_eq!(names(&base), ["Plugin.clap"]);
        assert_eq!(fs::read_to_string(&bundle).unwrap(), "new");
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_replacement_swaps_the_whole_entry_and_leaves_no_sibling() {
        let base = std::env::temp_dir().join(format!("nova-replace-ok-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let bundle = base.join("Plugin.clap");
        fs::create_dir_all(&bundle).unwrap();
        fs::write(bundle.join("stale"), "").unwrap();
        // What a killed run leaves is cleared, not built on.
        fs::create_dir_all(base.join(".Plugin.clap.nova-staged")).unwrap();
        fs::write(base.join(".Plugin.clap.nova-staged/leftover"), "").unwrap();

        replace_inside(&base, &bundle, |staged| {
            assert_eq!(
                staged.file_name().unwrap(),
                ".Plugin.clap.nova-staged",
                "hidden, and not a plug-in extension"
            );
            assert!(
                bundle.join("stale").exists(),
                "the old bundle is still whole"
            );
            fs::create_dir(staged)?;
            fs::write(staged.join("binary"), "new")?;
            Ok(())
        })
        .unwrap();

        assert_eq!(names(&base), ["Plugin.clap"]);
        assert_eq!(names(&bundle), ["binary"]);

        // With nothing there yet, the new entry is put in place.
        let file = base.join("Plugin.dll");
        replace_inside(&base, &file, |staged| Ok(fs::write(staged, "dll")?)).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "dll");
        assert_eq!(names(&base), ["Plugin.clap", "Plugin.dll"]);
        assert!(replace_inside(&base, &base.join("../x"), |_| Ok(())).is_err());
        fs::remove_dir_all(&base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_copied_bundle_keeps_its_links_and_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("nova-copy-bundle-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let versions = base.join("from/Frameworks/Lib.framework/Versions");
        fs::create_dir_all(versions.join("A")).unwrap();
        let binary = versions.join("A/Lib");
        fs::write(&binary, "binary").unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("A", versions.join("Current")).unwrap();
        std::os::unix::fs::symlink("nowhere", base.join("from/dangling")).unwrap();

        copy_path(&base.join("from"), &base.join("to")).unwrap();

        let copied = base.join("to/Frameworks/Lib.framework/Versions");
        let link = copied.join("Current");
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read_link(&link).unwrap(), Path::new("A"));
        assert_eq!(fs::read_to_string(link.join("Lib")).unwrap(), "binary");
        let mode = fs::metadata(copied.join("A/Lib"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
        assert_eq!(
            fs::read_link(base.join("to/dangling")).unwrap(),
            Path::new("nowhere")
        );
        // Copying onto something is refused, never merged into it.
        assert!(copy_path(&base.join("from"), &base.join("to")).is_err());
        fs::remove_dir_all(&base).unwrap();
    }
}
