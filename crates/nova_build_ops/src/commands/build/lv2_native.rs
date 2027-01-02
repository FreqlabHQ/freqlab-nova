//! The LV2 bundle: the plugin crate built for LV2 alone (`--cfg nova_format_lv2`: it
//! exports `lv2_descriptor`, not `clap_entry`), in a `<slug>.lv2` folder with the Turtle
//! files describing it, written here from plugin.toml and params.lock (`nova_lv2_gen`),
//! and its factory presets (`nova_export::pset`).

use std::fs;
use std::path::Path;

use crate::Result;
use crate::commands::build::binaries::ensure_exported;
use crate::commands::build::macos_bundle::set_loader_relative_id;
use crate::commands::build::resources::embed_resources;
use crate::commands::build::rust_library::{RustPluginBuild, native_cargo_command};
use crate::commands::build::windows_resource::{Binary, link_args};
use crate::commands::build::{copy_windows_pdb_to, finish_release_binaries};
use crate::commands::codesign::{Signer, sign_nested};
use crate::console::print_warning;
use crate::context::BuildContext;
use crate::paths::{ensure_exists, remove_inside};
use crate::process::run;
use crate::profile::BuildProfile;
use crate::targets::Platform;

/// The cfg the export macros read.
const FORMAT_CFG: &str = "nova_format_lv2";

pub(crate) fn build_native_lv2(ctx: &BuildContext, profile: BuildProfile) -> Result<()> {
    for plugin in ctx
        .metadata
        .plugins
        .iter()
        .filter(|plugin| plugin.lv2_uri_derived)
    {
        print_warning(&format!(
            "{}: LV2 URI {} is derived from the plugin's ID; set [ids] lv2_uri to keep it \
             once released",
            plugin.plugin_name, plugin.lv2_uri
        ));
    }
    let mut command = cargo_command(ctx, profile, None);
    command.args(link_args(ctx, Binary::Plugins)?);
    run(&mut command)?;
    let library = RustPluginBuild::Default.dynamic_library(ctx, profile);
    ensure_exists(&library, "LV2 plugin library")?;
    ensure_exported(ctx.platform, &library, "lv2_descriptor", "LV2")?;

    // The library has the CLAP build's name in cargo's output directory, so it's packaged
    // at once, before another format's build replaces it.
    let bundle = ctx.lv2_bundle(profile);
    remove_inside(&ctx.nova_dir(), &bundle)?;
    fs::create_dir_all(&bundle)?;
    let binary_name = binary_name(ctx);
    let binary = bundle.join(&binary_name);
    fs::copy(&library, &binary)?;
    if ctx.platform == Platform::Macos {
        set_loader_relative_id(ctx, &binary)?;
    }
    write_turtle(ctx, &bundle, &binary_name)?;
    finish_release_binaries(ctx, profile, &bundle)?;
    embed_resources(ctx, &bundle)?;
    if ctx.platform == Platform::Windows {
        copy_windows_pdb_to(ctx, profile, &bundle)?;
    }
    if ctx.platform == Platform::Macos {
        // A plain folder isn't a code bundle: only the library in it is signed.
        sign_nested(&bundle, Signer::AdHoc)?;
    }
    ensure_exists(&bundle, "LV2 bundle")
}

/// The LV2 library's `cargo rustc`.
pub(crate) fn cargo_command(
    ctx: &BuildContext,
    profile: BuildProfile,
    slice: Option<(&Path, &str)>,
) -> std::process::Command {
    let mut command = native_cargo_command(ctx, profile, "cdylib", slice);
    command.args(["--", "--cfg", FORMAT_CFG]);
    command
}

/// The library's file name in the bundle: the bundle's slug and the platform's extension.
pub(crate) fn binary_name(ctx: &BuildContext) -> String {
    let extension = match ctx.platform {
        Platform::Macos => "dylib",
        Platform::Windows => "dll",
        Platform::Linux => "so",
    };
    format!("{}.{extension}", ctx.metadata.lv2_bundle_name)
}

/// `manifest.ttl`, each plugin's description and the factory presets.
fn write_turtle(ctx: &BuildContext, bundle: &Path, binary: &str) -> Result<()> {
    let crate_dir = ctx
        .manifest_path
        .parent()
        .ok_or("plugin.toml has no folder")?;
    let presets = nova_export::pset::crate_bundle_presets(crate_dir)
        .map_err(|error| format!("LV2 presets: {error}"))?;
    let files = nova_lv2_gen::crate_bundle_files(crate_dir, binary, Some(&presets))
        .map_err(|error| format!("LV2 description: {error}"))?;
    for (name, text) in files {
        fs::write(bundle.join(name), text)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_binary_is_named_after_the_bundle_with_the_platforms_extension() {
        let root = std::env::temp_dir().join(format!("nova-lv2-native-{}", std::process::id()));
        for (platform, name) in [
            (Platform::Linux, "test-plugin.so"),
            (Platform::Macos, "test-plugin.dylib"),
            (Platform::Windows, "test-plugin.dll"),
        ] {
            let ctx = BuildContext::for_tests(&root, platform);
            assert_eq!(binary_name(&ctx), name);
            assert!(
                ctx.lv2_bundle(BuildProfile::Release)
                    .ends_with("test-plugin.lv2")
            );
        }
    }
}
