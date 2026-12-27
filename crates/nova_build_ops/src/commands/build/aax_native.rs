//! The native AAX bundle (`[build] backends = { aax = "native" }`): the plugin crate built
//! for AAX alone (`--cfg nova_format_aax` with `nova_plugin`'s `aax` feature: it exports
//! the ACF entry points, not `clap_entry`), packaged as `<Name>.aaxplugin`. No CMake, no
//! C++ and no AAX Library: the backend's bindings are generated from the developer's AAX
//! SDK (`NOVA_AAX_SDK`) by its build script.
//!
//! macOS: `Contents/MacOS/<Name>`, an `Info.plist` with Pro Tools' package type and
//! creator (`TDMw`, `PTul`), `PkgInfo`, and the page table in `Contents/Resources`, ad-hoc
//! signed for local use. Windows: `Contents/x64/<Name>.aaxplugin` (the DLL) and
//! `Contents/Resources`. PACE signing (`wraptool`) is the developer's step on top of this.

use std::fs;

use crate::Result;
use crate::commands::build::binaries::ensure_exported;
use crate::commands::build::host_helper::embed_host_helper;
use crate::commands::build::macos_bundle::{MacBundle, set_loader_relative_id};
use crate::commands::build::resources::embed_resources;
use crate::commands::build::rust_library::{RustPluginBuild, native_cargo_command};
use crate::commands::build::windows_resource::{Binary, link_args};
use crate::commands::build::{copy_windows_pdb_to, finish_release_binaries};
use crate::commands::codesign::{Signer, sign_bundle};
use crate::commands::plist::Dict;
use crate::commands::sdk::aax_sdk_root;
use crate::context::BuildContext;
use crate::metadata::PluginMetadata;
use crate::paths::ensure_exists;
use crate::paths::remove_inside;
use crate::process::run;
use crate::profile::BuildProfile;
use crate::targets::{Platform, WindowsArch};

/// The cfg the export macros read.
const FORMAT_CFG: &str = "nova_format_aax";

pub(crate) fn build_native_aax(ctx: &BuildContext, profile: BuildProfile) -> Result<()> {
    if ctx.platform == Platform::Linux {
        return Err("AAX builds on macOS and Windows only".into());
    }
    if ctx.platform == Platform::Windows && ctx.windows_arch != WindowsArch::X64 {
        return Err("AAX on Windows is x64 only (NOVA_WINDOWS_ARCH=x64)".into());
    }
    let sdk = aax_sdk_root(ctx)?;
    let mut command = cargo_command(ctx, profile, &sdk, None);
    command.args(link_args(ctx, Binary::Plugins)?);
    run(&mut command)?;
    let library = RustPluginBuild::Default.dynamic_library(ctx, profile);
    ensure_exists(&library, "AAX plug-in library")?;
    ensure_exported(ctx.platform, &library, "ACFRegisterPlugin", "AAX")?;

    // The library has the CLAP build's name in cargo's output directory, so it's packaged
    // at once, before another format's build replaces it.
    let bundle = ctx.aax_bundle(profile);
    remove_inside(&ctx.nova_dir(), &bundle)?;
    let contents = bundle.join("Contents");
    if ctx.platform == Platform::Macos {
        let binary = MacBundle {
            path: &bundle,
            executable: &ctx.metadata.bundle_name,
            info: info_plist(&ctx.metadata),
            pkg_info: &format!("{PACKAGE_TYPE}{CREATOR}"),
        }
        .write(ctx, &library)?;
        set_loader_relative_id(ctx, &binary)?;
    } else {
        let binary = contents
            .join("x64")
            .join(format!("{}.aaxplugin", ctx.metadata.bundle_name));
        fs::create_dir_all(binary.parent().ok_or("AAX binary path has no parent")?)?;
        fs::copy(&library, &binary)?;
    }
    let resources = contents.join("Resources");
    fs::create_dir_all(&resources)?;
    copy_page_tables(ctx, &resources)?;
    finish_release_binaries(ctx, profile, &bundle)?;
    embed_host_helper(ctx, profile, &bundle)?;
    embed_resources(ctx, &bundle)?;
    if ctx.platform == Platform::Windows {
        copy_windows_pdb_to(ctx, profile, &bundle.with_extension("pdb"))?;
    }
    if ctx.platform == Platform::Macos {
        // Ad hoc, for Pro Tools Developer on this machine; release builds are PACE-wrapped
        // and signed with the developer's identities afterwards.
        sign_bundle(&bundle, Signer::AdHoc)?;
    }
    ensure_exists(&bundle, "AAX bundle")
}

/// Each plug-in's `aax_page_table`, next to plugin.toml, into `Contents/Resources`, where
/// the describe phase names it.
/// The AAX library's `cargo rustc` against the AAX SDK at `sdk`, for this machine or for
/// one `slice` of a universal build ([`native_cargo_command`]).
pub(crate) fn cargo_command(
    ctx: &BuildContext,
    profile: BuildProfile,
    sdk: &std::path::Path,
    slice: Option<(&std::path::Path, &str)>,
) -> std::process::Command {
    let mut command = native_cargo_command(ctx, profile, "cdylib", slice);
    command
        .arg("--features")
        .arg(ctx.runtime_feature("aax"))
        // nova_aax's build script generates its bindings from this SDK.
        .env("NOVA_AAX_SDK", sdk)
        .args(["--", "--cfg", FORMAT_CFG]);
    command
}

fn copy_page_tables(ctx: &BuildContext, resources: &std::path::Path) -> Result<()> {
    let dir = ctx
        .manifest_path
        .parent()
        .ok_or("plugin.toml has no folder")?;
    for plugin in &ctx.metadata.plugins {
        let Some(file) = &plugin.aax_page_table else {
            continue;
        };
        let source = dir.join(file);
        ensure_exists(&source, "aax_page_table")?;
        let name = std::path::Path::new(file)
            .file_name()
            .ok_or("aax_page_table names no file")?;
        fs::copy(&source, resources.join(name))?;
    }
    Ok(())
}

/// Pro Tools' package type and creator, in `Info.plist` and `PkgInfo` alike.
const PACKAGE_TYPE: &str = "TDMw";
const CREATOR: &str = "PTul";

pub(super) fn info_plist(metadata: &PluginMetadata) -> Dict {
    Dict::new()
        .string("CFBundleDevelopmentRegion", "English")
        .string("CFBundleExecutable", &metadata.bundle_name)
        // Its own identifier: the CLAP bundle of the same plug-in may load in the same process.
        .string(
            "CFBundleIdentifier",
            format!("{}.aax", metadata.bundle_identifier),
        )
        .string("CFBundleInfoDictionaryVersion", "6.0")
        .string("CFBundleName", &metadata.bundle_name)
        .string("CFBundlePackageType", PACKAGE_TYPE)
        .string("CFBundleSignature", CREATOR)
        .string("CFBundleShortVersionString", &metadata.version)
        .string("CFBundleVersion", &metadata.version)
        .strings("CFBundleSupportedPlatforms", ["MacOSX"])
        .string("LSMinimumSystemVersion", metadata.macos_minimum())
        .bool("CSResourcesFileMapped", true)
        .bool("NSHighResolutionCapable", true)
        .string("NSHumanReadableCopyright", &metadata.copyright)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_info_plist_is_a_pro_tools_package() {
        let metadata = crate::metadata::tests::metadata();
        let plist = info_plist(&metadata).to_document();
        for expected in [
            "<string>TDMw</string>",
            "<string>PTul</string>",
            "<string>com.example.test-plugin.aax</string>",
        ] {
            assert!(plist.contains(expected), "{expected} missing from\n{plist}");
        }
    }
}
