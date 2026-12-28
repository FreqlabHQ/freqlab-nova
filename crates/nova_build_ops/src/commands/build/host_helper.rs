//! The helper program a plugin that hosts plugins runs to scan them and to run them out of
//! process (`nova-plugin-scanner`, from nova_plugin_host). A plugin's binary is a library, so
//! it can't re-run itself as an application can: `nova build` builds the helper and puts it
//! where nova_host_kit's `locate_helper` looks in a release build, inside the bundle.
//!
//! - A bundle (every macOS format, and the VST3 everywhere): `Contents/Helpers`, signed on
//!   macOS with the rest of the bundle's code (`codesign::sign_bundle`).
//! - A single-file artifact (the CLAP and the standalone app on Windows and Linux): beside
//!   it, named after it (`Rack Plugin Scanner.exe` beside `Rack.clap`), so plugins sharing
//!   a plug-in folder each keep their own.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::Result;
use crate::context::BuildContext;
use crate::paths::ensure_exists;
use crate::paths::remove_inside;
use crate::process::run;
use crate::profile::BuildProfile;
use crate::targets::Platform;

/// The crate whose out-of-process scanner and runner start the helper: a plugin that depends
/// on it hosts plugins.
pub(crate) const HOSTING_CRATE: &str = "nova_plugin_host";

/// The helper's binary target in [`HOSTING_CRATE`].
pub(crate) const HELPER_BINARY: &str = "nova-plugin-scanner";

/// The features of [`HOSTING_CRATE`] the helper is built with.
const HELPER_FEATURES: &str = "vst3";

/// The helper's file name in a bundle; nova_host_kit's `HELPER_NAME` is the same.
fn helper_file_name(platform: Platform) -> String {
    match platform {
        Platform::Windows => format!("{HELPER_BINARY}.exe"),
        Platform::Macos | Platform::Linux => HELPER_BINARY.to_string(),
    }
}

/// The helper `build_host_helper` builds for `profile`.
pub(crate) fn host_helper_binary(ctx: &BuildContext, profile: BuildProfile) -> PathBuf {
    ctx.cargo_profile_dir(profile)
        .join(helper_file_name(ctx.platform))
}

/// `cargo build` of the helper, with the plugin's lockfile and target directory, so it is
/// the nova_plugin_host the plugin links.
pub(crate) fn build_host_helper(ctx: &BuildContext, profile: BuildProfile) -> Result<()> {
    let mut command = host_helper_cargo_command(ctx, &ctx.target_dir);
    if let Some(flag) = profile.cargo_flag() {
        command.arg(flag);
    }
    if let Some(triple) = ctx.windows_arch.rust_target() {
        command.arg("--target").arg(triple);
    }
    run(&mut command)?;
    ensure_exists(&host_helper_binary(ctx, profile), "plugin-hosting helper")
}

/// `cargo build` of the helper into `target_dir`; the caller adds the profile and target.
/// The helper is built with VST3 hosting whatever the plugin asked for.
pub(crate) fn host_helper_cargo_command(ctx: &BuildContext, target_dir: &Path) -> Command {
    let mut command = Command::new("cargo");
    command
        .args(["build", "-p", HOSTING_CRATE, "--bin", HELPER_BINARY])
        .args(["--features", HELPER_FEATURES])
        .arg("--manifest-path")
        .arg(ctx.plugin_manifest())
        .arg("--target-dir")
        .arg(target_dir)
        .current_dir(&ctx.root);
    // As the plugin it ships with, which shares its target directory.
    super::rust_library::link_c_runtime(&mut command, ctx);
    command
}

/// Puts the `profile` helper into `artifact` when the plugin hosts plugins; nothing
/// otherwise. Goes before `artifact` is signed.
pub(crate) fn embed_host_helper(
    ctx: &BuildContext,
    profile: BuildProfile,
    artifact: &Path,
) -> Result<()> {
    if !ctx.hosts_plugins() {
        return Ok(());
    }
    embed_helper(ctx, &host_helper_binary(ctx, profile), artifact)
}

/// Puts `helper` into `artifact`.
pub(crate) fn embed_helper(ctx: &BuildContext, helper: &Path, artifact: &Path) -> Result<()> {
    ensure_exists(helper, "plugin-hosting helper")?;
    let destination = artifact_helper(ctx, artifact)?;
    let folder = destination
        .parent()
        .ok_or("the helper's destination has no folder")?;
    fs::create_dir_all(folder)?;
    remove_inside(folder, &destination)?;
    fs::copy(helper, &destination)?;
    #[cfg(unix)]
    {
        // nova_host_kit refuses a helper that another user could replace.
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&destination, fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

/// Where the helper is for `artifact`.
pub(crate) fn artifact_helper(ctx: &BuildContext, artifact: &Path) -> Result<PathBuf> {
    helper_destination(artifact, ctx.platform)
}

/// Where the helper goes for `artifact`: `Contents/Helpers` of a bundle, beside a single
/// file under a name of its own ([`nova_files::helper_beside`]).
fn helper_destination(artifact: &Path, platform: Platform) -> Result<PathBuf> {
    if artifact.is_dir() {
        return Ok(artifact
            .join("Contents")
            .join("Helpers")
            .join(helper_file_name(platform)));
    }
    let extension = if platform == Platform::Windows {
        ".exe"
    } else {
        ""
    };
    nova_files::helper_beside(artifact, extension)
        .ok_or_else(|| format!("{} has no file name", artifact.display()).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_helper_goes_in_a_bundle_and_beside_a_single_file_named_after_it() {
        let root = std::env::temp_dir().join(format!("nova-host-helper-{}", std::process::id()));
        let bundle = root.join("Rack.vst3");
        fs::create_dir_all(bundle.join("Contents")).unwrap();
        let library = root.join("Rack.clap");
        fs::write(&library, b"").unwrap();

        assert_eq!(
            helper_destination(&bundle, Platform::Macos).unwrap(),
            bundle.join("Contents/Helpers/nova-plugin-scanner")
        );
        assert_eq!(
            helper_destination(&library, Platform::Windows).unwrap(),
            root.join("Rack Plugin Scanner.exe")
        );
        assert_eq!(
            helper_destination(&library, Platform::Linux).unwrap(),
            root.join("Rack Plugin Scanner")
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_helper_is_named_as_nova_host_kit_looks_for_it() {
        assert_eq!(
            helper_file_name(Platform::Windows),
            "nova-plugin-scanner.exe"
        );
        assert_eq!(helper_file_name(Platform::Macos), "nova-plugin-scanner");
    }
}
