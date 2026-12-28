//! The native standalone app (`[build] backends = { standalone = "native" }`): the plugin
//! crate compiled as a program (`--crate-type bin`, `--cfg nova_format_standalone`), whose
//! `export_entry!` then emits `fn main` running `nova_standalone`, with `nova_plugin`'s
//! `standalone` feature on so the app's code is compiled only here. One app per plugin of
//! the bundle: the plugin ID and its audio-input choice reach the crate as
//! `NOVA_STANDALONE_PLUGIN_ID` and `NOVA_STANDALONE_AUDIO_INPUT`.
//!
//! macOS gets an `.app` with an `Info.plist` written here (no xib, no CMake), Windows an
//! `.exe` with its version and icon resources, Linux a binary, in
//! `nova/standalone/<profile>/native/`.

use std::fs;

use crate::Result;
use crate::commands::build::app_icon::add_to_mac_app;
use crate::commands::build::host_helper::embed_host_helper;
use crate::commands::build::macos_bundle::MacBundle;
use crate::commands::build::resources::embed_resources;
use crate::commands::build::rust_library::native_cargo_command;
use crate::commands::build::standalone_products;
use crate::commands::build::windows_resource::{Binary, link_args};
use crate::commands::build::wrapper::standalone_asio_requested;
use crate::commands::build::{copy_windows_pdb_to, finish_release_binaries};
use crate::commands::codesign::{Signer, sign_bundle};
use crate::commands::plist::Dict;
use crate::context::BuildContext;
use crate::metadata::{PluginMetadata, PluginProductMetadata};
use crate::paths::ensure_exists;
use crate::paths::remove_inside;
use crate::process::run;
use crate::profile::BuildProfile;
use crate::targets::Platform;

/// The cfg the export macros read.
const FORMAT_CFG: &str = "nova_format_standalone";

pub(crate) fn build_native_standalone(
    ctx: &BuildContext,
    profile: BuildProfile,
    plugin_id: Option<&str>,
) -> Result<()> {
    for (_, plugin) in standalone_products(ctx, plugin_id)? {
        build_one(ctx, profile, plugin)?;
    }
    Ok(())
}

fn build_one(
    ctx: &BuildContext,
    profile: BuildProfile,
    plugin: &PluginProductMetadata,
) -> Result<()> {
    build_app(
        ctx,
        profile,
        plugin,
        &ctx.standalone_artifact_for(profile, plugin),
    )
}

/// Builds `plugin`'s native standalone app at `artifact` (also the AUv3's container app on
/// macOS).
pub(super) fn build_app(
    ctx: &BuildContext,
    profile: BuildProfile,
    plugin: &PluginProductMetadata,
    artifact: &std::path::Path,
) -> Result<()> {
    let mut command = cargo_command(ctx, profile, plugin, None);
    command.args(link_args(ctx, Binary::App(plugin))?);
    run(&mut command)?;
    let executable = ctx.cargo_profile_dir(profile).join(program_name(ctx));
    ensure_exists(&executable, "standalone executable")?;

    remove_inside(&ctx.nova_dir(), artifact)?;
    fs::create_dir_all(artifact.parent().ok_or("standalone path has no parent")?)?;
    match ctx.platform {
        Platform::Macos => {
            MacBundle {
                path: artifact,
                executable: &plugin.standalone_name,
                info: info_plist(&ctx.metadata, plugin),
                pkg_info: "APPL????",
            }
            .write(ctx, &executable)?;
            add_to_mac_app(ctx, plugin, artifact)?;
        }
        Platform::Windows | Platform::Linux => {
            fs::copy(&executable, artifact)?;
            // `--symbols`: the program's PDB, at once, since the library's has the same
            // name in cargo's folder.
            copy_windows_pdb_to(ctx, profile, artifact)?;
        }
    }
    finish_release_binaries(ctx, profile, artifact)?;
    embed_host_helper(ctx, profile, artifact)?;
    embed_resources(ctx, artifact)?;
    if ctx.platform == Platform::Macos {
        sign_bundle(artifact, Signer::AdHoc)?;
    }
    ensure_exists(artifact, "standalone app")
}

/// The program cargo writes for the plugin crate.
pub(crate) fn program_name(ctx: &BuildContext) -> String {
    ctx.platform
        .executable_name(&ctx.metadata.package_name.replace('-', "_"))
}

/// The runtime feature the app is built with: `standalone`, or `standalone-asio` with
/// `NOVA_STANDALONE_ASIO`. ASIO is opt-in, as for the wrapper standalone: shipping it
/// needs Steinberg's licence.
pub(crate) fn runtime_feature(ctx: &BuildContext) -> String {
    let asio = standalone_asio_requested(
        ctx.platform,
        std::env::var("NOVA_STANDALONE_ASIO").ok().as_deref(),
    );
    ctx.runtime_feature(if asio {
        "standalone-asio"
    } else {
        "standalone"
    })
}

/// `plugin`'s app's `cargo rustc`, for this machine or for one `slice` of a universal
/// build ([`native_cargo_command`]).
pub(crate) fn cargo_command(
    ctx: &BuildContext,
    profile: BuildProfile,
    plugin: &PluginProductMetadata,
    slice: Option<(&std::path::Path, &str)>,
) -> std::process::Command {
    let mut command = native_cargo_command(ctx, profile, "bin", slice);
    command
        .arg("--features")
        .arg(runtime_feature(ctx))
        .env("NOVA_STANDALONE_PLUGIN_ID", &plugin.plugin_id)
        .env(
            "NOVA_STANDALONE_AUDIO_INPUT",
            if plugin.standalone_audio_input {
                "1"
            } else {
                "0"
            },
        )
        .args(["--", "--cfg", FORMAT_CFG]);
    if ctx.platform == Platform::Windows {
        // A GUI app: no console window opens from Explorer. Its `--report-param` and
        // `--list-audio-devices` output still reach a terminal or a pipe (the app attaches
        // to its parent's console).
        command.args([
            "-C",
            "link-arg=/SUBSYSTEM:WINDOWS",
            "-C",
            "link-arg=/ENTRY:mainCRTStartup",
        ]);
    }
    command
}

/// The app's bundle identifier: the plugin's ID, which is reverse-DNS, with `.standalone`.
pub(super) fn bundle_identifier(plugin: &PluginProductMetadata) -> String {
    let id: String = plugin
        .plugin_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("{id}.standalone")
}

/// The app's `Info.plist`. The microphone usage description is there only when the app
/// may open an input (plugin.toml `standalone_audio_input`).
pub(crate) fn info_plist(metadata: &PluginMetadata, plugin: &PluginProductMetadata) -> Dict {
    Dict::new()
        .string("CFBundleDevelopmentRegion", "en")
        .string("CFBundleExecutable", &plugin.standalone_name)
        .string("CFBundleIdentifier", bundle_identifier(plugin))
        .string("CFBundleInfoDictionaryVersion", "6.0")
        .string("CFBundleName", &plugin.standalone_name)
        .string("CFBundleDisplayName", &plugin.standalone_name)
        .string("CFBundlePackageType", "APPL")
        .string("CFBundleSignature", "????")
        .string("CFBundleShortVersionString", &metadata.version)
        .string("CFBundleVersion", &metadata.version)
        // The system the binary was built for: an older one couldn't load it.
        .string("LSMinimumSystemVersion", metadata.macos_minimum())
        .string("LSApplicationCategoryType", "public.app-category.music")
        .bool("NSHighResolutionCapable", true)
        .string("NSHumanReadableCopyright", &metadata.copyright)
        .string("NSPrincipalClass", "NSApplication")
        .bool("NSSupportsAutomaticGraphicsSwitching", true)
        .when(plugin.standalone_audio_input, |info| {
            info.string(
                "NSMicrophoneUsageDescription",
                format!(
                    "{} processes the sound from your audio input.",
                    plugin.plugin_name
                ),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_info_plist_names_the_app_and_asks_for_the_microphone_only_when_it_may() {
        let metadata = crate::metadata::tests::metadata();
        let mut plugin = metadata.plugins[0].clone();
        let plist = info_plist(&metadata, &plugin).to_document();
        for expected in [
            "<string>Test Plugin Standalone</string>",
            "<key>NSMicrophoneUsageDescription</key>",
            "<string>APPL</string>",
            "<key>LSMinimumSystemVersion</key>",
        ] {
            assert!(plist.contains(expected), "{expected} missing from\n{plist}");
        }
        assert!(plist.contains(&format!("<string>{}.standalone</string>", plugin.plugin_id)));
        plugin.standalone_audio_input = false;
        assert!(
            !info_plist(&metadata, &plugin)
                .to_document()
                .contains("NSMicrophoneUsageDescription")
        );
    }

    #[test]
    fn bundle_identifiers_keep_only_the_characters_apple_allows() {
        let metadata = crate::metadata::tests::metadata();
        let mut plugin = metadata.plugins[0].clone();
        plugin.plugin_id = "com.example.my_plugin v2".into();
        assert_eq!(
            bundle_identifier(&plugin),
            "com.example.my-plugin-v2.standalone"
        );
    }
}
