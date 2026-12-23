//! Parameter and signal bindings from plugin.toml, regenerated before the editor build.

use std::path::Path;

use nova_workflow::TaskOutcome;

use crate::Result;
use crate::console::{print_detail, print_warning};
use crate::context::BuildContext;

/// Regenerates `params.lock` and `src-gui/src/nova.generated.ts` from plugin.toml. Runs
/// before the GUI build so the UI compiles against current bindings. Skipped when
/// `src-plugin` has no plugin.toml.
///
/// # Errors
///
/// As [`sync_codegen`].
pub fn run_codegen(ctx: &BuildContext) -> Result<TaskOutcome> {
    let crate_dir = ctx.plugin_root.join("src-plugin");
    if !crate_dir.join(nova_manifest::NOVA_MANIFEST_FILE).is_file() {
        return Ok(TaskOutcome::skipped("no plugin.toml"));
    }
    let report = sync_codegen(&crate_dir, nova_codegen::Mode::Write)?;
    for path in &report.changed {
        print_detail(&format!("updated {}", path.display()));
    }
    for key in &report.retired {
        print_warning(&retired_key_warning(key));
    }
    Ok(TaskOutcome::Completed)
}

/// What every command that regenerates bindings says about a parameter key that left
/// plugin.toml. A rename breaks saved sessions and automation, so it never passes
/// silently.
pub fn retired_key_warning(key: &str) -> String {
    format!(
        "parameter {key:?} is no longer in plugin.toml, so its ID is retired in params.lock. \
         If you renamed it, saved sessions and automation lose it: rename `name` instead and keep the key."
    )
}

/// `nova_codegen::sync_crate` for the plugin crate at `crate_dir`, with a
/// plugin.toml that doesn't read, parse or resolve reported as [`ErrorKind::Manifest`]
/// (other codegen failures stay untyped). Messages are `sync`'s own.
///
/// # Errors
///
/// - [`ErrorKind::Manifest`]: plugin.toml doesn't read, parse or resolve its parameters.
/// - Any other `nova_codegen` failure: reading or writing the generated files, or, in
///   `Check` mode, files that are out of date.
///
/// [`ErrorKind::Manifest`]: crate::ErrorKind::Manifest
pub fn sync_codegen(crate_dir: &Path, mode: nova_codegen::Mode) -> Result<nova_codegen::Report> {
    // `sync` reads the manifest too but stringifies these errors; reading it here keeps
    // their kind. A `[bundle]` plugin.toml stands for each of its plugins' plugin.toml.
    let manifest =
        nova_manifest::CrateManifest::read(&crate_dir.join(nova_manifest::NOVA_MANIFEST_FILE))
            .map_err(crate::error::manifest)?;
    for (_, plugin) in manifest.plugins() {
        plugin.resolved_params().map_err(crate::error::manifest)?;
    }
    Ok(nova_codegen::sync_crate(crate_dir, mode)?)
}
