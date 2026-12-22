//! `nova dev --hot`: the debug library a running debug plugin watches, rebuilt as the
//! installed build made it.
//!
//! A debug plugin watches its own library in the cargo profile directory it was built in
//! (`NOVA_HOT_PROFILE_DIR`, from its build script's `OUT_DIR`). Every plugin build goes
//! through [`plugin_cargo_command`], so the rebuild does too: the same target directory,
//! manifest, features and environment, which is what puts the new library at the watched
//! path with its dependencies compiled the same way.

use std::path::PathBuf;
use std::process::Command;

use super::rust_library::{RustPluginBuild, plugin_cargo_command};
use crate::Result;
use crate::context::BuildContext;
use crate::paths::ensure_exists;
use crate::process::Run;
use crate::profile::BuildProfile;

/// The library debug builds of this plugin watch for DSP hot reload.
pub fn hot_reload_library(ctx: &BuildContext) -> PathBuf {
    RustPluginBuild::Default.dynamic_library(ctx, BuildProfile::Debug)
}

/// Rebuilds [`hot_reload_library`]. Cargo's output goes to stderr: stdout belongs to the
/// command the rebuilds run beside.
///
/// # Errors
///
/// cargo doesn't start or fails, or the library isn't there afterwards.
pub fn rebuild_hot_reload_library(ctx: &BuildContext) -> Result<()> {
    Run::new(&mut hot_reload_command(ctx))
        .quiet()
        .stdout_to_stderr(true)
        .status()?;
    ensure_exists(&hot_reload_library(ctx), "dynamic plugin library")
}

/// Only the dynamic library: a reload reads nothing from the static one the wrapper
/// formats link.
fn hot_reload_command(ctx: &BuildContext) -> Command {
    plugin_cargo_command(
        ctx,
        BuildProfile::Debug,
        RustPluginBuild::Default,
        &["--crate-type", "cdylib"],
    )
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::Path;

    use super::*;
    use crate::targets::Platform;

    fn value_after<'a>(command: &'a Command, flag: &str) -> Option<&'a OsStr> {
        let mut args = command.get_args();
        args.find(|arg| *arg == flag)?;
        args.next()
    }

    #[test]
    fn the_rebuild_writes_the_library_the_installed_plugin_watches() {
        let root = Path::new("/work/project");
        let ctx = BuildContext::for_tests(root, Platform::Macos);
        let command = hot_reload_command(&ctx);

        // The installed build's target directory, not the workspace's `target/debug`.
        let target_dir = Path::new(value_after(&command, "--target-dir").expect("--target-dir"));
        assert_eq!(target_dir, ctx.target_dir);
        assert_eq!(
            hot_reload_library(&ctx),
            target_dir.join("debug").join("libtest_plugin.dylib"),
            "cargo's debug profile directory under the rebuild's target directory"
        );
        assert_eq!(
            value_after(&command, "--manifest-path"),
            Some(ctx.plugin_manifest().as_os_str())
        );
        assert_eq!(command.get_current_dir(), Some(root));
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(&args[..4], ["rustc", "--lib", "--crate-type", "cdylib"]);
        assert!(!args.contains(&OsStr::new("--release")));
        assert!(!args.contains(&OsStr::new("--features")));
    }

    #[test]
    fn the_rebuild_keeps_the_features_of_the_installed_build() {
        let ctx = BuildContext::for_tests(Path::new("/work/project"), Platform::Linux)
            .with_cargo_features(vec!["diagnostics".into(), "extra".into()]);
        assert_eq!(
            value_after(&hot_reload_command(&ctx), "--features"),
            Some(OsStr::new("diagnostics,extra"))
        );
    }
}
