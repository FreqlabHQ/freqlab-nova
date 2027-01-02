//! The operations behind `nova`'s commands: build, install, launch, validate, bundle.

use std::process::Command;

use crate::console::{print_detail, print_section};
use crate::context::BuildContext;
use crate::paths::remove_inside;
use crate::process::run;
use crate::targets::{Platform, Target};
use crate::{BuildProfile, ErrorKind, OpsError, Result};

mod build;
mod bundle;
mod cmake;
mod codesign;
mod install;
mod pinned;
mod plist;
mod pluginval;
mod report;
mod sdk;
mod validation;

pub(crate) use self::build::{EDITOR_HELPER_PACKAGE, HOSTING_CRATE, standalone_products};
pub use self::build::{
    RustPluginBuild, WrapperBuild, WrapperTarget, build_macos_universal_wrappers,
    hot_reload_library, installed_rust_targets, make_universal_native, package_clap,
    rebuild_hot_reload_library, retired_key_warning, run_codegen, sync_codegen, tool_command,
};
pub use self::bundle::{
    BundleReport, BundledFormat, InstallerReport, NoticesReport, bundle_package,
    check_bundle_credentials, make_universal_clap,
};
pub use self::install::{
    Uninstalled, check_install_dir, install_plugin_target, uninstall_plugin_target,
};
pub use self::pluginval::{PluginvalConfig, PluginvalRtcheck};
pub use self::report::{REPORT_SCHEMA, reset_validation_report};
pub use self::validation::{
    AaxValidatorConfig, ClapValidatorConfig, ClapValidatorTestExclusion, ExternalValidatorConfig,
    SkippedValidatorTest, validate_plugin_target,
};

// A build step's failure is typed `ErrorKind::Build`, keeping any more specific kind (a
// manifest problem, a missing program) inside it.
fn build_step<T>(result: Result<T>) -> Result<T> {
    result.map_err(|error| OpsError::wrap(ErrorKind::Build, error))
}

/// Regenerates the bindings, then builds the editor (`src-gui`) with pnpm in a pnpm
/// workspace or npm otherwise, installing packages first when they're out of date. Skipped
/// without `src-gui/package.json` or a `build` script in it.
///
/// # Errors
///
/// Every failure is typed [`ErrorKind::Build`]:
/// - Regenerating the bindings fails ([`run_codegen`]; a plugin.toml problem keeps its
///   [`ErrorKind::Manifest`]).
/// - `package.json` can't be read or parsed, or names no package in a pnpm workspace.
/// - pnpm or npm isn't installed ([`ErrorKind::ToolMissing`]) or fails.
pub fn build_gui(ctx: &BuildContext) -> Result<nova_workflow::TaskOutcome> {
    build_step(build::build_gui(ctx))
}

/// Builds the plugin crate's dynamic library, and its static library where wrapper
/// formats build, with `cargo rustc` into `kind`'s target directory.
///
/// # Errors
///
/// Every failure is typed [`ErrorKind::Build`]:
/// cargo doesn't start or fails, a stale static library can't be removed, or a library or
/// the static library's native library list is missing afterwards.
pub fn build_rust_plugin(
    ctx: &BuildContext,
    profile: BuildProfile,
    kind: RustPluginBuild,
) -> Result<()> {
    build_step(build::build_rust_plugin(ctx, profile, kind))
}

/// Builds the Linux editor helper the plugin embeds (its WebView runs in it).
///
/// # Errors
///
/// Every failure is typed [`ErrorKind::Build`]:
/// the helper's crate isn't beside `nova_webview`, cargo or `strip` fails, or the helper
/// is missing afterwards.
pub fn build_editor_helper(ctx: &BuildContext, profile: BuildProfile) -> Result<()> {
    build_step(build::build_editor_helper(ctx, profile))
}

/// Builds the helper that a plugin which hosts plugins carries in its bundles.
///
/// # Errors
///
/// Every failure is typed [`ErrorKind::Build`]:
/// cargo fails or the helper is missing afterwards.
pub fn build_host_helper(ctx: &BuildContext, profile: BuildProfile) -> Result<()> {
    build_step(build::build_host_helper(ctx, profile))
}

/// Builds the plugin crate for VST3 and packages the native VST3 bundle.
///
/// # Errors
///
/// Every failure is typed [`ErrorKind::Build`]:
/// - cargo fails, or the library is missing or doesn't export `GetPluginFactory`.
/// - A configured `vst3_snapshot` is missing.
/// - Writing, stripping or signing the bundle fails.
pub fn build_native_vst3(ctx: &BuildContext, profile: BuildProfile) -> Result<()> {
    build_step(build::build_native_vst3(ctx, profile))
}

/// Builds the plugin crate for LV2 and packages the LV2 bundle with its Turtle description.
///
/// # Errors
///
/// Every failure is typed [`ErrorKind::Build`]:
/// - cargo fails, or the library is missing or doesn't export `lv2_descriptor`.
/// - plugin.toml or params.lock can't be described.
/// - Writing, stripping or signing the bundle fails.
pub fn build_native_lv2(ctx: &BuildContext, profile: BuildProfile) -> Result<()> {
    build_step(build::build_native_lv2(ctx, profile))
}

/// Builds the plugin crate for AU and packages the native AU bundle, warning first about
/// what plugin.toml declares that Logic handles differently.
///
/// # Errors
///
/// Every failure is typed [`ErrorKind::Build`]:
/// - Not on macOS.
/// - cargo fails, or the library is missing or doesn't export the AU factory.
/// - Writing, stripping or signing the bundle fails.
pub fn build_native_au(ctx: &BuildContext, profile: BuildProfile) -> Result<()> {
    build::warn_logic_limits(&ctx.metadata);
    build_step(build::build_native_au(ctx, profile))
}

/// Builds the plugin crate for AAX and packages the native AAX bundle (needs the AAX SDK).
///
/// # Errors
///
/// Every failure is typed [`ErrorKind::Build`]:
/// - Not on macOS or x64 Windows, or the AAX SDK isn't configured.
/// - cargo fails, or the library is missing or doesn't export `ACFRegisterPlugin`.
/// - A configured `aax_page_table` is missing.
/// - Writing, stripping or signing the bundle fails.
pub fn build_native_aax(ctx: &BuildContext, profile: BuildProfile) -> Result<()> {
    build_step(build::build_native_aax(ctx, profile))
}

/// Builds the AUv3 app extension and its container app for the context's platform.
///
/// # Errors
///
/// Every failure is typed [`ErrorKind::Build`]:
/// - Not on macOS, or plugin.toml's `formats` has no `au` (the AUv3 registers its codes).
/// - cargo fails or its program is missing afterwards.
/// - Writing, stripping or signing the app or extension fails.
pub fn build_native_auv3(ctx: &BuildContext, profile: BuildProfile) -> Result<()> {
    build::warn_logic_limits(&ctx.metadata);
    build_step(build::build_native_auv3(ctx, profile))
}

/// Builds the native standalone app of each plugin, or of `plugin_id` alone.
///
/// # Errors
///
/// Every failure is typed [`ErrorKind::Build`]:
/// - `plugin_id` names no plugin.
/// - cargo fails or the executable is missing afterwards.
/// - Writing, stripping or signing the app fails.
pub fn build_native_standalone(
    ctx: &BuildContext,
    profile: BuildProfile,
    plugin_id: Option<&str>,
) -> Result<()> {
    build_step(build::build_native_standalone(ctx, profile, plugin_id))
}

/// Configures `build`'s clap-wrapper CMake tree from the plugin's static library; skipped
/// when the tree was configured with the same arguments.
///
/// # Errors
///
/// Every failure is typed [`ErrorKind::Build`]:
/// - The clap-wrapper sources, the CLAP SDK, or an SDK `build` needs (VST3, AudioUnitSDK,
///   AAX) is missing.
/// - The static library or its native library list is missing or unreadable.
/// - CMake isn't installed or the configure fails, or its stamp can't be written.
pub fn configure_wrapper(
    ctx: &BuildContext,
    profile: BuildProfile,
    build: WrapperBuild,
) -> Result<nova_workflow::TaskOutcome> {
    build_step(build::configure_wrapper(ctx, profile, build))
}

/// Builds `target` in `build`'s configured clap-wrapper tree (each plugin's standalone, or
/// `standalone_plugin_id`'s alone), then finishes its bundle: stripped in release, the
/// hosting helper embedded, ad hoc signed on macOS.
///
/// # Errors
///
/// Every failure is typed [`ErrorKind::Build`]:
/// - `standalone_plugin_id` names no plugin.
/// - The CMake build fails, or the bundle or app is missing afterwards.
/// - Writing, stripping or signing the bundle fails.
pub fn build_wrapper_target(
    ctx: &BuildContext,
    profile: BuildProfile,
    build: WrapperBuild,
    target: WrapperTarget,
    standalone_plugin_id: Option<&str>,
) -> Result<()> {
    if target == WrapperTarget::Au {
        build::warn_logic_limits(&ctx.metadata);
    }
    build_step(build::build_wrapper_target(
        ctx,
        profile,
        build,
        target,
        standalone_plugin_id,
    ))
}

/// Runs the standalone app of the package's only plugin, or of `plugin_id`, and waits for
/// it to quit (on macOS through `open -W -n`).
///
/// # Errors
///
/// - `plugin_id` names no plugin, or none is given and the package has several.
/// - The app hasn't been built for `profile`.
/// - The app doesn't start or exits with a failing status.
pub fn launch(ctx: &BuildContext, profile: BuildProfile, plugin_id: Option<&str>) -> Result<()> {
    let plugin = standalone_plugin_to_launch(ctx, plugin_id)?;
    let artifact = ctx.standalone_artifact_for(profile, plugin);
    if !artifact.exists() {
        let release = if profile == BuildProfile::Release {
            " --release"
        } else {
            ""
        };
        return Err(format!(
            "standalone artifact not found: {}\nRun `nova build -p {} --target standalone{release}` first.",
            artifact.display(),
            ctx.package_name
        )
        .into());
    }

    print_detail(&format!(
        "Launching standalone artifact: {}",
        artifact.display()
    ));
    match ctx.platform {
        Platform::Macos => run(Command::new("open").arg("-W").arg("-n").arg(&artifact))?,
        Platform::Windows | Platform::Linux => run(&mut Command::new(&artifact))?,
    }
    Ok(())
}

fn standalone_plugin_to_launch<'a>(
    ctx: &'a BuildContext,
    plugin_id: Option<&str>,
) -> Result<&'a crate::metadata::PluginProductMetadata> {
    if let Some(plugin_id) = plugin_id {
        return ctx
            .metadata
            .plugins
            .iter()
            .find(|plugin| plugin.plugin_id == plugin_id)
            .ok_or_else(|| format!("no plugin with ID {plugin_id} ([plugin] id)").into());
    }
    match ctx.metadata.plugins.as_slice() {
        [plugin] => Ok(plugin),
        // Never pick the first of several standalone products.
        plugins => Err(format!(
            "multiple plugin products found: {}. Use --plugin-id <PLUGIN_ID>.",
            plugins
                .iter()
                .map(|plugin| plugin.plugin_id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
        .into()),
    }
}

/// Removes Nova's own output for this plugin (`nova/` under its target directory); cargo's
/// output stays.
///
/// # Errors
///
/// The folder exists but can't be removed.
pub fn clean(ctx: &BuildContext) -> Result<()> {
    remove_inside(&ctx.target_dir, &ctx.nova_dir())?;
    Ok(())
}

/// Prints where each of `targets`' artifacts is for `profile`.
///
/// # Errors
///
/// `standalone_plugin_id` names no plugin (only with [`Target::Standalone`]).
pub fn print_build_outputs(
    ctx: &BuildContext,
    profile: BuildProfile,
    targets: &[Target],
    standalone_plugin_id: Option<&str>,
) -> Result<()> {
    print_section("Artifacts");
    for target in targets {
        let artifacts = match target {
            Target::Clap => vec![ctx.clap_bundle(profile)],
            Target::Vst3 => vec![ctx.vst3_bundle(profile)],
            Target::Aax => vec![ctx.aax_bundle(profile)],
            Target::Au => vec![ctx.au_bundle(profile)],
            Target::Lv2 => vec![ctx.lv2_bundle(profile)],
            Target::Auv3 => vec![ctx.auv3_app(profile)],
            Target::Standalone => standalone_products(ctx, standalone_plugin_id)?
                .into_iter()
                .map(|(_, plugin)| ctx.standalone_artifact_for(profile, plugin))
                .collect(),
        };
        for artifact in artifacts {
            print_detail(&format!("{}: {}", target.display(), artifact.display()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_build_step_is_typed_build_and_keeps_its_message_and_inner_kind() {
        let plain: Result<()> = Err("command failed with status 1: cargo build".into());
        let error = build_step(plain).unwrap_err();
        assert_eq!(
            error.to_string(),
            "command failed with status 1: cargo build"
        );
        assert_eq!(error.kinds(), [ErrorKind::Build]);

        let missing: Result<()> = Err(OpsError::new(ErrorKind::ToolMissing, "no pnpm"));
        let error = build_step(missing).unwrap_err();
        assert_eq!(error.kinds(), [ErrorKind::Build, ErrorKind::ToolMissing]);
    }
}
