//! The Linux editor helper (`nova-webview-helper`, crate `nova_webview_helper`): the
//! program a plugin's WebView editor runs in on Linux. `nova build` builds
//! it before the plugin, and the plugin's build script embeds it
//! (`nova_build::EDITOR_HELPER_ENV`), so a `.clap`, which is one file on Linux, carries it.
//!
//! The helper comes from the Nova checkout the plugin depends on: its manifest sits beside
//! `nova_webview`'s, found through cargo metadata
//! ([`crate::context::BuildContext::needs_editor_helper`]).

use std::path::PathBuf;
use std::process::Command;

use crate::Result;
use crate::context::BuildContext;
use crate::paths::ensure_exists;
use crate::process::run;
use crate::profile::BuildProfile;

/// The helper's package and binary.
pub(crate) const EDITOR_HELPER_PACKAGE: &str = "nova_webview_helper";
const EDITOR_HELPER_BINARY: &str = "nova-webview-helper";

/// Where [`build_editor_helper`] puts the helper for `profile`: its own target directory
/// under the plugin's, since it may belong to another workspace (the Nova checkout).
pub(crate) fn editor_helper_binary(ctx: &BuildContext, profile: BuildProfile) -> PathBuf {
    ctx.cargo_output_dir(&ctx.target_dir.join("editor-helper"), profile)
        .join(EDITOR_HELPER_BINARY)
}

/// `cargo build` of the helper, stripped in release builds (it is embedded in every
/// plugin binary, so its size counts).
pub(crate) fn build_editor_helper(ctx: &BuildContext, profile: BuildProfile) -> Result<()> {
    let manifest = ctx.editor_helper_manifest().ok_or(
        "the editor helper's crate (nova_webview_helper) wasn't found beside nova_webview",
    )?;
    let mut command = Command::new("cargo");
    command
        .args(["build", "--bin", EDITOR_HELPER_BINARY])
        .arg("--manifest-path")
        .arg(manifest)
        .arg("--target-dir")
        .arg(ctx.target_dir.join("editor-helper"))
        .current_dir(&ctx.root);
    if let Some(flag) = profile.cargo_flag() {
        command.arg(flag);
    }
    run(&mut command)?;
    let binary = editor_helper_binary(ctx, profile);
    ensure_exists(&binary, "editor helper")?;
    if profile == BuildProfile::Release {
        run(Command::new("strip").arg("--strip-unneeded").arg(&binary))?;
    }
    Ok(())
}

/// Names the helper for the plugin's build script to embed, when this build has one.
pub(crate) fn editor_helper_env(command: &mut Command, ctx: &BuildContext, profile: BuildProfile) {
    if ctx.needs_editor_helper() {
        command.env(
            nova_build::EDITOR_HELPER_ENV,
            editor_helper_binary(ctx, profile),
        );
    }
}
