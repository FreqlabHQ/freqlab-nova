//! The native formats as x86_64 and arm64 universal binaries, for a macOS release bundle.
//!
//! The release build has already made each native bundle for this Mac, with its
//! `Info.plist`, resources and helper. Here the format's own `cargo rustc` runs again once
//! per architecture, and `lipo` puts the two slices in the bundle in place of the one
//! binary, which is then stripped and signed again as the build signed it.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::Result;
use crate::commands::build::binaries::finish_release_binaries;
use crate::commands::build::macos_bundle::{bundle_executable, set_loader_relative_id};
use crate::commands::build::vst3_native;
use crate::commands::build::wrapper::{
    embed_universal_host_helper, universal_cargo_root, verify_universal_binary,
};
use crate::commands::build::{
    aax_native, au_native, lv2_native, standalone_native, standalone_products,
};
use crate::commands::codesign::{Signer, sign_bundle, sign_nested};
use crate::commands::sdk::aax_sdk_root;
use crate::context::BuildContext;
use crate::paths::{ensure_exists, remove_inside};
use crate::process::run;
use crate::profile::BuildProfile;
use crate::targets::{MACOS_UNIVERSAL_TARGETS, Platform, Target};

/// Makes the release build of `format`'s native backend universal: [`Target::Vst3`],
/// [`Target::Au`], [`Target::Aax`], [`Target::Lv2`] or [`Target::Standalone`] (each
/// plugin's app). Run it
/// after the universal CLAP is made, which reads the libraries these builds replace.
///
/// # Errors
///
/// - Not on macOS, or `format` has no native backend here.
/// - The release bundle is missing, or the AAX SDK isn't configured for an AAX.
/// - cargo, `lipo`, `install_name_tool`, `strip` or `codesign` fails, or the result lacks
///   an architecture.
pub fn make_universal_native(ctx: &BuildContext, format: Target) -> Result<()> {
    if ctx.platform != Platform::Macos {
        return Err("universal builds are made on macOS only".into());
    }
    let profile = BuildProfile::Release;
    let library = ctx
        .platform
        .dynamic_library_name(&ctx.metadata.package_name);
    match format {
        Target::Vst3 => universal(ctx, &ctx.vst3_bundle(profile), &library, |slice| {
            vst3_native::cargo_command(ctx, profile, Some(slice))
        }),
        Target::Au => universal(ctx, &ctx.au_bundle(profile), &library, |slice| {
            au_native::cargo_command(ctx, profile, Some(slice))
        }),
        Target::Aax => {
            let sdk = aax_sdk_root(ctx)?;
            universal(ctx, &ctx.aax_bundle(profile), &library, |slice| {
                aax_native::cargo_command(ctx, profile, &sdk, Some(slice))
            })
        }
        Target::Standalone => {
            let program = standalone_native::program_name(ctx);
            for (_, plugin) in standalone_products(ctx, None)? {
                let app = ctx.standalone_artifact_for(profile, plugin);
                universal(ctx, &app, &program, |slice| {
                    standalone_native::cargo_command(ctx, profile, plugin, Some(slice))
                })?;
            }
            Ok(())
        }
        Target::Lv2 => {
            let bundle = ctx.lv2_bundle(profile);
            let binary = bundle.join(lv2_native::binary_name(ctx));
            universal_at(ctx, &bundle, binary, &library, Signing::Nested, |slice| {
                lv2_native::cargo_command(ctx, profile, Some(slice))
            })
        }
        Target::Clap | Target::Auv3 => {
            Err(format!("{} has no native universal build", format.display()).into())
        }
    }
}

/// Builds `output` (the file cargo writes) for each architecture with `command`, and puts
/// the two in `bundle` in place of its binary.
fn universal(
    ctx: &BuildContext,
    bundle: &Path,
    output: &str,
    command: impl Fn((&Path, &str)) -> Command,
) -> Result<()> {
    ensure_exists(bundle, "release bundle (run the release build first)")?;
    let binary = bundle_executable(bundle)?;
    universal_at(ctx, bundle, binary, output, Signing::Bundle, command)
}

/// How a universal build's result is signed: a macOS bundle whole, or (a plain folder,
/// as an LV2 bundle is) each binary in it.
enum Signing {
    Bundle,
    Nested,
}

/// [`universal`] for a bundle whose binary is at `binary`.
fn universal_at(
    ctx: &BuildContext,
    bundle: &Path,
    binary: PathBuf,
    output: &str,
    signing: Signing,
    command: impl Fn((&Path, &str)) -> Command,
) -> Result<()> {
    ensure_exists(
        &binary,
        "release bundle's binary (run the release build first)",
    )?;
    let cargo_root = universal_cargo_root(ctx);
    let mut slices = Vec::new();
    for (triple, _) in MACOS_UNIVERSAL_TARGETS {
        run(&mut command((&cargo_root, triple)))?;
        let slice = slice_path(&cargo_root, triple, output);
        ensure_exists(&slice, "architecture-specific native build")?;
        slices.push(slice);
    }
    remove_inside(&ctx.nova_dir(), &binary)?;
    run(Command::new("lipo")
        .arg("-create")
        .args(&slices)
        .arg("-output")
        .arg(&binary))?;
    verify_universal_binary(&binary)?;
    if output.ends_with(".dylib") {
        set_loader_relative_id(ctx, &binary)?;
    }
    // Symbols and the strip before the helper goes in, as in a single-architecture build:
    // the helper's symbols would otherwise replace the plugin's.
    finish_release_binaries(ctx, BuildProfile::Release, bundle)?;
    if ctx.hosts_plugins() {
        embed_universal_host_helper(ctx, bundle)?;
    }
    // The new binary invalidated the build's ad-hoc signature.
    match signing {
        Signing::Bundle => sign_bundle(bundle, Signer::AdHoc),
        Signing::Nested => sign_nested(bundle, Signer::AdHoc),
    }
}

/// Where cargo writes `output` for `triple` under the universal build's target directory.
fn slice_path(cargo_root: &Path, triple: &str, output: &str) -> PathBuf {
    cargo_root
        .join(triple)
        .join(BuildProfile::Release.cargo_dir())
        .join(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_slice_is_built_into_its_own_target_folder() {
        let root = Path::new("/t/nova/cargo/macos-universal");
        let arm = slice_path(root, "aarch64-apple-darwin", "libgain.dylib");
        let intel = slice_path(root, "x86_64-apple-darwin", "libgain.dylib");
        assert_ne!(arm, intel);
        assert!(arm.ends_with("aarch64-apple-darwin/release/libgain.dylib"));
    }

    #[test]
    fn a_universal_build_runs_cargo_for_the_slice_target_before_the_rustc_arguments() {
        let root =
            std::env::temp_dir().join(format!("nova-universal-native-{}", std::process::id()));
        let ctx = BuildContext::for_tests(&root, Platform::Macos);
        let command = vst3_native::cargo_command(
            &ctx,
            BuildProfile::Release,
            Some((Path::new("/u"), "x86_64-apple-darwin")),
        );
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let target = args.iter().position(|arg| arg == "--target").unwrap();
        let separator = args.iter().position(|arg| arg == "--").unwrap();
        assert_eq!(args[target + 1], "x86_64-apple-darwin");
        assert!(target < separator, "{args:?}");
        let dir = args.iter().position(|arg| arg == "--target-dir").unwrap();
        assert_eq!(args[dir + 1], "/u");
    }
}
