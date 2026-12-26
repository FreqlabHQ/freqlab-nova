//! plugin.toml `[resources] bundled`: the folder whose contents go into every built plugin,
//! where nova_plugin's `paths::Resources` looks for them.
//!
//! - A bundle (every macOS format, and the VST3 and AAX everywhere):
//!   `Contents/Resources/Bundled`, or `Bundled` at the top of an iOS bundle, which has no
//!   `Contents`. A folder of their own, so no resource can replace one of the bundle's
//!   files. Signed with the bundle: on macOS `codesign::sign_bundle` signs any program among
//!   them first, and on Windows the release signer signs every `.dll` and `.exe` in it.
//! - A plugin or program that is one file (the CLAP and the standalone app on Windows and
//!   Linux): the `<Name> Resources` folder beside it ([`nova_files::resources_beside`]).
//!
//! The folder is made anew on every build, so a file taken out of the project leaves the
//! plugin too. Files are copied as they are, links followed, so a bundle holds no link out
//! of it.

use std::fs;
use std::path::{Path, PathBuf};

use crate::Result;
use crate::context::BuildContext;
use crate::paths::{ensure_exists, remove_inside};

/// The bundled resources' folder in a bundle's resources; nova_plugin's
/// `paths::Resources` looks in the same.
const BUNDLED: &str = "Bundled";

/// Finder's folder settings, which are no resource.
const IGNORED: [&str; 1] = [".DS_Store"];

/// Copies the bundled resources into `artifact`, a bundle or a one-file plugin, replacing
/// what an earlier build put there; removes them when plugin.toml no longer names a folder.
/// Goes before the artifact is signed.
///
/// # Errors
///
/// The bundled folder is missing or not a folder, or copying fails.
pub(crate) fn embed_resources(ctx: &BuildContext, artifact: &Path) -> Result<()> {
    let source = bundled_folder(ctx)?;
    let (root, folder) = if artifact.is_dir() {
        let contents = artifact.join("Contents");
        let folder = if contents.is_dir() {
            contents.join("Resources").join(BUNDLED)
        } else {
            artifact.join(BUNDLED)
        };
        (artifact.to_path_buf(), folder)
    } else {
        let parent = artifact
            .parent()
            .ok_or_else(|| format!("{} has no folder", artifact.display()))?;
        (parent.to_path_buf(), artifact_resources(artifact)?)
    };
    remove_inside(&root, &folder)?;
    if let Some(source) = source {
        copy_followed(&source, &folder)?;
    }
    Ok(())
}

/// The resource folder beside a one-file `artifact`.
pub(crate) fn artifact_resources(artifact: &Path) -> Result<PathBuf> {
    nova_files::resources_beside(artifact)
        .ok_or_else(|| format!("{} has no file name", artifact.display()).into())
}

/// The `[resources] bundled` folder, when plugin.toml names one.
fn bundled_folder(ctx: &BuildContext) -> Result<Option<PathBuf>> {
    let Some(folder) = &ctx.metadata.resources.bundled else {
        return Ok(None);
    };
    let source = ctx
        .manifest_path
        .parent()
        .ok_or("plugin.toml has no folder")?
        .join(folder);
    ensure_exists(&source, "[resources] bundled folder")?;
    if !source.is_dir() {
        return Err(format!("[resources] bundled: {} is not a folder", source.display()).into());
    }
    Ok(Some(source))
}

/// Copies `from` to `to`, a file or a whole folder, with links replaced by what they point
/// to and Finder's folder settings left out.
pub(crate) fn copy_followed(from: &Path, to: &Path) -> Result<()> {
    if fs::metadata(from)?.is_dir() {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let name = entry?.file_name();
            if IGNORED.iter().any(|ignored| name == *ignored) {
                continue;
            }
            copy_followed(&from.join(&name), &to.join(&name))?;
        }
    } else {
        fs::copy(from, to)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("nova-resources-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn folders_are_copied_whole_without_finders_files() {
        let root = folder("copy");
        let source = root.join("resources");
        fs::create_dir_all(source.join("ir")).unwrap();
        fs::write(source.join("ir/hall.wav"), b"hall").unwrap();
        fs::write(source.join(".DS_Store"), b"").unwrap();
        fs::write(source.join("ir/.DS_Store"), b"").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(source.join("ir/hall.wav"), source.join("linked.wav")).unwrap();

        let copy = root.join("Gain Resources");
        copy_followed(&source, &copy).unwrap();
        assert_eq!(fs::read(copy.join("ir/hall.wav")).unwrap(), b"hall");
        assert!(!copy.join(".DS_Store").exists());
        assert!(!copy.join("ir/.DS_Store").exists());
        #[cfg(unix)]
        {
            let linked = copy.join("linked.wav");
            assert!(!fs::symlink_metadata(&linked).unwrap().is_symlink());
            assert_eq!(fs::read(linked).unwrap(), b"hall");
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_one_file_plugins_folder_is_beside_it() {
        assert_eq!(
            artifact_resources(Path::new("/b/plugins/Gain.clap")).unwrap(),
            Path::new("/b/plugins/Gain Resources")
        );
    }
}
