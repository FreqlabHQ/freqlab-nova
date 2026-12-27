use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use crate::process::run;
use crate::{
    BuildProfile, Result,
    context::BuildContext,
    paths::{ensure_exists, remove_inside},
    target_resolution::resolve_build_targets_from_metadata,
    targets::{MACOS_UNIVERSAL_TARGETS, Platform, Target},
};

use super::super::host_helper::{embed_helper, host_helper_binary, host_helper_cargo_command};
use super::super::macos_bundle::bundle_executable;
use super::super::rust_library::{
    SHIPPED_CRATE_TYPES, native_libraries_file, plugin_cargo_command_in, print_native_libraries,
};
use super::{
    WrapperBuild, WrapperBuildOptions, WrapperTarget, build_wrapper_target_in_dir,
    configure_wrapper_with_options, standalone_products,
};

/// Where the per-architecture and universal libraries are built. Not the native target
/// directory: cargo could otherwise take a host-architecture archive for current after a
/// switch between native and universal builds.
pub(crate) fn universal_cargo_root(ctx: &BuildContext) -> PathBuf {
    ctx.nova_dir().join("cargo/macos-universal")
}

/// The universal plugin-hosting helper `build_macos_universal_wrappers` builds.
fn universal_host_helper(ctx: &BuildContext) -> Result<PathBuf> {
    let profile = BuildProfile::Release;
    Ok(universal_cargo_root(ctx).join(profile.cargo_dir()).join(
        host_helper_binary(ctx, profile)
            .file_name()
            .ok_or("helper has no name")?,
    ))
}

/// Replaces the helper in `bundle` with the universal one.
pub(crate) fn embed_universal_host_helper(ctx: &BuildContext, bundle: &Path) -> Result<()> {
    embed_helper(ctx, &universal_host_helper(ctx)?, bundle)
}

/// Builds the selected macOS wrappers as x86_64/arm64 universal Release bundles.
///
/// It builds the cross-architecture Rust library and sets CMake's architectures itself,
/// since a wrapper is only valid when the two agree, and checks each wrapper's executable
/// with `lipo` for both. It takes no profile: distributable universal bundles are always
/// Release builds.
///
/// # Errors
///
/// - Not on macOS, or a target's format is built by its native backend, which
///   `make_universal_native` makes universal instead.
/// - A target isn't in plugin.toml's `formats` or doesn't build here
///   ([`resolve_build_targets_from_metadata`]).
/// - cargo, `lipo` or a CMake configure or build fails, or an expected library, helper or
///   bundle is missing afterwards.
/// - The VST3 or AU SDK submodule is missing, or the AAX SDK isn't configured, for a format
///   that needs it.
/// - A bundle's executable lacks one of the two architectures.
/// - Copying, stripping, signing or writing a bundle's files fails.
pub fn build_macos_universal_wrappers(ctx: &BuildContext, targets: &[WrapperTarget]) -> Result<()> {
    if ctx.platform != Platform::Macos {
        return Err("macOS universal wrappers can only be built on macOS".into());
    }
    let mut requested = Vec::new();
    for wrapper in targets {
        let (target, backend) = match wrapper {
            WrapperTarget::Vst3 => (Target::Vst3, ctx.vst3_backend()),
            WrapperTarget::Au => (Target::Au, ctx.au_backend()),
            WrapperTarget::Aax => (Target::Aax, ctx.aax_backend()),
            WrapperTarget::Standalone => (Target::Standalone, ctx.standalone_backend()),
        };
        if backend == nova_manifest::Backend::Native {
            return Err(format!(
                "the {} is built by its native backend, not the wrapper",
                target.display()
            )
            .into());
        }
        requested.push(target);
    }
    resolve_build_targets_from_metadata(ctx, &requested)?;

    let profile = BuildProfile::Release;
    let cargo_root = universal_cargo_root(ctx);
    let library_name = ctx.platform.static_library_name(&ctx.metadata.package_name);
    let mut architecture_libraries = Vec::new();

    for (rust_target, _) in MACOS_UNIVERSAL_TARGETS {
        let mut command = plugin_cargo_command_in(ctx, profile, &cargo_root, &SHIPPED_CRATE_TYPES);
        command.arg("--target").arg(rust_target);
        let library = cargo_root
            .join(rust_target)
            .join(profile.cargo_dir())
            .join(&library_name);
        print_native_libraries(ctx, &mut command, &library)?;
        run(&mut command)?;
        ensure_exists(&library, "architecture-specific static plugin library")?;
        architecture_libraries.push(library);
    }

    let universal_library = cargo_root.join(profile.cargo_dir()).join(&library_name);
    fs::create_dir_all(
        universal_library
            .parent()
            .ok_or("invalid universal static library path")?,
    )?;
    remove_inside(&cargo_root, &universal_library)?;
    run(Command::new("lipo")
        .arg("-create")
        .args(&architecture_libraries)
        .arg("-output")
        .arg(&universal_library))?;
    verify_universal_binary(&universal_library)?;
    // Both architectures link the same crates; the wrapper link takes either's list.
    fs::copy(
        native_libraries_file(&architecture_libraries[0]),
        native_libraries_file(&universal_library),
    )?;

    let helper = if ctx.hosts_plugins() {
        Some(build_universal_helper(ctx, &cargo_root, profile)?)
    } else {
        None
    };

    let builds = [
        (
            WrapperBuild::Plugins {
                vst3: targets.contains(&WrapperTarget::Vst3),
                au: targets.contains(&WrapperTarget::Au),
            },
            targets.contains(&WrapperTarget::Vst3) || targets.contains(&WrapperTarget::Au),
        ),
        (WrapperBuild::Aax, targets.contains(&WrapperTarget::Aax)),
        (
            WrapperBuild::Standalone,
            targets.contains(&WrapperTarget::Standalone),
        ),
    ];
    for (build, enabled) in builds {
        if !enabled {
            continue;
        }
        configure_wrapper_with_options(
            ctx,
            profile,
            build,
            WrapperBuildOptions {
                purpose_suffix: "-macos-universal",
                static_library: Some(&universal_library),
                macos_architectures: Some("x86_64;arm64"),
            },
        )?;
        build_and_verify_wrappers(ctx, targets, profile, build, helper.as_deref())?;
    }
    Ok(())
}

/// The plugin-hosting helper for both architectures, as one universal binary.
fn build_universal_helper(
    ctx: &BuildContext,
    cargo_root: &Path,
    profile: BuildProfile,
) -> Result<PathBuf> {
    let mut slices = Vec::new();
    for (rust_target, _) in MACOS_UNIVERSAL_TARGETS {
        let mut command = host_helper_cargo_command(ctx, cargo_root);
        command
            .arg("--release")
            .arg("--target")
            .arg(rust_target)
            .env("MACOSX_DEPLOYMENT_TARGET", ctx.metadata.macos_minimum());
        run(&mut command)?;
        let slice = cargo_root.join(rust_target).join(profile.cargo_dir()).join(
            host_helper_binary(ctx, profile)
                .file_name()
                .ok_or("helper has no name")?,
        );
        ensure_exists(&slice, "architecture-specific plugin-hosting helper")?;
        slices.push(slice);
    }
    let helper = universal_host_helper(ctx)?;
    remove_inside(cargo_root, &helper)?;
    run(Command::new("lipo")
        .arg("-create")
        .args(&slices)
        .arg("-output")
        .arg(&helper))?;
    verify_universal_binary(&helper)?;
    Ok(helper)
}

fn build_and_verify_wrappers(
    ctx: &BuildContext,
    targets: &[WrapperTarget],
    profile: BuildProfile,
    build: WrapperBuild,
    helper: Option<&Path>,
) -> Result<()> {
    let purpose = format!("{}-macos-universal", build.purpose());
    for target in targets.iter().copied().filter(|target| match build {
        WrapperBuild::Plugins { .. } => {
            matches!(target, WrapperTarget::Vst3 | WrapperTarget::Au)
        }
        WrapperBuild::Aax => matches!(target, WrapperTarget::Aax),
        WrapperBuild::Standalone => matches!(target, WrapperTarget::Standalone),
    }) {
        build_wrapper_target_in_dir(ctx, profile, build, target, None, &purpose, helper)?;
        let bundles = match target {
            WrapperTarget::Vst3 => vec![ctx.vst3_bundle(profile)],
            WrapperTarget::Au => vec![ctx.au_bundle(profile)],
            WrapperTarget::Aax => vec![ctx.aax_bundle(profile)],
            WrapperTarget::Standalone => standalone_products(ctx, None)?
                .into_iter()
                .map(|(_, plugin)| ctx.standalone_artifact_for(profile, plugin))
                .collect(),
        };
        for bundle in bundles {
            verify_universal_binary(&bundle_executable(&bundle)?)?;
        }
    }
    Ok(())
}

pub(crate) fn verify_universal_binary(binary: &Path) -> Result<()> {
    // One architecture per call: some lipo versions take only one per `-verify_arch`.
    for (_, architecture) in MACOS_UNIVERSAL_TARGETS {
        run(Command::new("lipo")
            .arg(binary)
            .arg("-verify_arch")
            .arg(architecture))?;
    }
    Ok(())
}
