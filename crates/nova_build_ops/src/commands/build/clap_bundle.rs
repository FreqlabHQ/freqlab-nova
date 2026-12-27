//! The `.clap` artifact: a signed bundle on macOS, the renamed dynamic library elsewhere.

use std::fs;

use crate::Result;
use crate::commands::build::host_helper::embed_host_helper;
use crate::commands::build::macos_bundle::{MacBundle, set_loader_relative_id};
use crate::commands::build::resources::embed_resources;
use crate::commands::build::{copy_windows_pdb, finish_release_binaries};
use crate::commands::codesign::{Signer, sign_bundle};
use crate::commands::plist::Dict;
use crate::context::BuildContext;
use crate::metadata::PluginMetadata;
use crate::paths::ensure_exists;
use crate::paths::remove_inside;
use crate::profile::BuildProfile;
use crate::targets::Platform;

/// Packages the built dynamic library as the `.clap` at [`BuildContext::clap_bundle`]:
/// an ad hoc signed bundle on macOS, the library renamed elsewhere (with its PDB on
/// Windows). Release binaries are stripped, a plugin that hosts plugins gets its helper,
/// and the bundled resources go in.
///
/// # Errors
///
/// - Clearing, creating or copying into the bundle fails (the library hasn't been built,
///   for one).
/// - A program the step runs (`install_name_tool`, `strip`, `objcopy`, `dsymutil`,
///   `codesign`) fails.
/// - The `.clap` isn't there afterwards.
pub fn package_clap(ctx: &BuildContext, profile: BuildProfile) -> Result<()> {
    let bundle = ctx.clap_bundle(profile);
    remove_inside(&ctx.nova_dir(), &bundle)?;
    fs::create_dir_all(ctx.plugins_dir(profile))?;

    match ctx.platform {
        Platform::Macos => {
            // A CLAP is a bundle on macOS, not a bare dylib.
            let binary = MacBundle {
                path: &bundle,
                executable: &ctx.metadata.bundle_name,
                info: info_plist(&ctx.metadata),
                pkg_info: "BNDL????",
            }
            .write(ctx, &ctx.dynamic_library(profile))?;
            set_loader_relative_id(ctx, &binary)?;
            finish_release_binaries(ctx, profile, &bundle)?;
            embed_host_helper(ctx, profile, &bundle)?;
            embed_resources(ctx, &bundle)?;
            sign_bundle(&bundle, Signer::AdHoc)?;
        }
        Platform::Windows | Platform::Linux => {
            // On Windows and Linux a CLAP is the dynamic library with a .clap extension, which
            // is what hosts there scan for.
            fs::copy(ctx.dynamic_library(profile), &bundle)?;
            finish_release_binaries(ctx, profile, &bundle)?;
            embed_host_helper(ctx, profile, &bundle)?;
            embed_resources(ctx, &bundle)?;
            copy_windows_pdb(ctx, profile)?;
        }
    }

    ensure_exists(&bundle, "CLAP artifact")?;
    Ok(())
}

pub(crate) fn info_plist(metadata: &PluginMetadata) -> Dict {
    Dict::new()
        .string("CFBundleExecutable", &metadata.bundle_name)
        .string("CFBundleIconFile", "")
        // One identifier for the bundle however many plugins its factory has, so adding
        // a plugin doesn't change the identity of an installed bundle.
        .string("CFBundleIdentifier", &metadata.bundle_identifier)
        .string("CFBundleName", &metadata.bundle_name)
        .string("CFBundleDisplayName", &metadata.bundle_name)
        .string("CFBundlePackageType", "BNDL")
        .string("CFBundleSignature", "????")
        .string("CFBundleShortVersionString", &metadata.version)
        .string("CFBundleVersion", &metadata.version)
        // The system the binary was built for: an older one couldn't load it.
        .string("LSMinimumSystemVersion", metadata.macos_minimum())
        .string("NSHumanReadableCopyright", &metadata.copyright)
        .bool("NSHighResolutionCapable", true)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn a_build_never_removes_outside_its_output_folder() {
        let base =
            std::env::temp_dir().join(format!("nova-contained-build-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let victim: PathBuf = base.join("victim");
        fs::create_dir_all(&victim).unwrap();
        // Metadata refuses such a name when plugin.toml is read; this is the second guard,
        // for a context that somehow carries one.
        let mut ctx = BuildContext::for_tests(&base, Platform::Linux);
        ctx.metadata.bundle_name = "../../../../victim/keep".into();
        fs::write(victim.join("keep.clap"), "").unwrap();
        fs::create_dir_all(ctx.plugins_dir(BuildProfile::Debug)).unwrap();
        assert!(
            ctx.clap_bundle(BuildProfile::Debug).exists(),
            "the name reaches the victim"
        );

        let error = package_clap(&ctx, BuildProfile::Debug).unwrap_err();
        assert!(error.to_string().contains("refusing to remove"), "{error}");
        assert!(crate::commands::clean(&ctx).is_ok());
        assert!(victim.join("keep.clap").exists());
        fs::remove_dir_all(base).unwrap();
    }
}
