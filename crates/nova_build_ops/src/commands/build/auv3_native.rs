//! The AUv3 (`nova build -t auv3`, for macOS or, with `--platform ios` or
//! `--platform ios-simulator`, iOS): the plugin crate compiled as a program
//! (`--crate-type bin`, `--cfg nova_format_auv3`), whose `export_entry!` emits the app
//! extension's `main` (`nova_auv3`), packaged as `<Bundle>.appex` with an `NSExtension`
//! `Info.plist` written here, inside its container app:
//!
//! - macOS: the native standalone app of the bundle's first plugin, so installing the app
//!   installs the extension, and the app is the plugin's standalone too.
//! - iOS: the same program as a minimal app (`nova_auv3` runs it as the container when it
//!   isn't inside an `.appex`); it has no touch-friendly standalone.
//!
//! The extension is sandboxed, as app extensions must be. Both are signed ad-hoc, which runs
//! on this Mac and in the simulator; a device or the App Store needs a team's identity and
//! provisioning profiles. No Xcode project, no xib, no C++.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::Result;
use crate::commands::build::au_native::audio_component;
use crate::commands::build::finish_release_binaries;
use crate::commands::build::resources::embed_resources;
use crate::commands::build::rust_library::{RustPluginBuild, plugin_cargo_command};
use crate::commands::build::standalone_native::{self, bundle_identifier};
use crate::commands::codesign::{Signer, sign, sign_nested};
use crate::commands::plist::Dict;
use crate::context::BuildContext;
use crate::metadata::PluginMetadata;
use crate::paths::ensure_exists;
use crate::paths::remove_inside;
use crate::process::run;
use crate::profile::BuildProfile;
use crate::targets::{Auv3Platform, Platform, PluginFormat};

/// The cfg the export macros read.
const FORMAT_CFG: &str = "nova_format_auv3";

/// The oldest iOS the extension runs on: the AUv3 MIDI 2.0 event lists
/// (`MIDIOutputEventListBlock`, `AURenderEventMIDIEventList`) arrived in iOS 15. On macOS
/// the minimum is the deployment target the binary is built for.
const MINIMUM_IOS: &str = "15.0";

/// What the extension is allowed: the App Sandbox, which every app extension needs, and,
/// with `network_client`, outgoing connections. WebKit's helper processes (WebContent, GPU,
/// Networking) refuse to start in a sandboxed app without `network.client` ("Application
/// does not have permission to communicate with network resources"), even for a web editor
/// that loads only its own bundle. A plugin that opens sockets (OSC) needs it too.
fn extension_entitlements(network_client: bool) -> Dict {
    Dict::new()
        .bool("com.apple.security.app-sandbox", true)
        .when(network_client, |entitlements| {
            entitlements.bool("com.apple.security.network.client", true)
        })
}

pub(crate) fn build_native_auv3(ctx: &BuildContext, profile: BuildProfile) -> Result<()> {
    if ctx.platform != Platform::Macos {
        return Err("the AUv3 builds on macOS (for macOS and iOS)".into());
    }
    if !ctx.metadata.supports_format(PluginFormat::Au) {
        return Err(format!(
            "the AUv3 registers the plugin's AU codes: add \"au\" to [plugin] formats for {}",
            ctx.package_name
        )
        .into());
    }
    let platform = ctx.auv3_platform();
    let app = ctx.auv3_app(profile);
    remove_inside(&ctx.nova_dir(), &app)?;
    fs::create_dir_all(app.parent().ok_or("AUv3 app path has no parent")?)?;
    let first = ctx
        .metadata
        .plugins
        .first()
        .ok_or("the bundle has no plugin")?;
    if platform == Auv3Platform::Macos {
        // The container first: its build and the extension's write the same program path.
        standalone_native::build_app(ctx, profile, first, &app)?;
    }
    let program = build_program(ctx, profile, platform)?;
    let container_id = bundle_identifier(first);
    let appex = match platform {
        Auv3Platform::Macos => app
            .join("Contents/PlugIns")
            .join(format!("{}.appex", ctx.metadata.bundle_name)),
        Auv3Platform::Ios | Auv3Platform::IosSimulator => {
            write_ios_app(ctx, profile, &app, &program, &container_id, platform)?;
            embed_resources(ctx, &app)?;
            app.join("PlugIns")
                .join(format!("{}.appex", ctx.metadata.bundle_name))
        }
    };
    write_appex(ctx, profile, &appex, &program, &container_id, platform)?;
    embed_resources(ctx, &appex)?;
    let entitlements = ctx
        .auv3_dir(profile)
        .join(format!("{}.appex.entitlements", ctx.metadata.bundle_name));
    fs::write(
        &entitlements,
        extension_entitlements(ctx.needs_network_client()).to_document(),
    )?;
    // Inside out: the code in the extension's resources, the extension (sandboxed), then
    // the app that contains it.
    sign_nested(&appex, Signer::AdHoc)?;
    sign(
        &appex,
        Signer::AdHoc,
        (platform == Auv3Platform::Macos).then_some(&*entitlements),
    )?;
    // Not `sign_bundle`: re-signing the extension would drop its entitlements.
    sign(&app, Signer::AdHoc, None)?;
    ensure_exists(&appex, "AUv3 app extension")?;
    ensure_exists(&app, "AUv3 container app")
}

/// Compiles the plugin crate as the extension's program; returns where cargo put it.
fn build_program(
    ctx: &BuildContext,
    profile: BuildProfile,
    platform: Auv3Platform,
) -> Result<PathBuf> {
    let mut command = plugin_cargo_command(
        ctx,
        profile,
        RustPluginBuild::Default,
        &["--crate-type", "bin"],
    );
    if let Some(triple) = platform.rust_target() {
        command
            .arg("--target")
            .arg(triple)
            .env("IPHONEOS_DEPLOYMENT_TARGET", MINIMUM_IOS);
    }
    command
        .env(
            "NOVA_AUV3_CLASS_PREFIX",
            nova_manifest::auv3_class_prefix(
                &ctx.metadata.bundle_identifier,
                &ctx.metadata.version,
            ),
        )
        .args(["--", "--cfg", FORMAT_CFG]);
    run(&mut command)?;
    let output = match platform.rust_target() {
        Some(triple) => ctx.target_dir.join(triple).join(profile.cargo_dir()),
        None => ctx.cargo_profile_dir(profile),
    };
    let program = output.join(ctx.metadata.package_name.replace('-', "_"));
    ensure_exists(&program, "AUv3 program")?;
    Ok(program)
}

/// The `.appex`: on macOS `Contents/{Info.plist,MacOS/<name>}`, on iOS flat.
fn write_appex(
    ctx: &BuildContext,
    profile: BuildProfile,
    appex: &Path,
    program: &Path,
    container_id: &str,
    platform: Auv3Platform,
) -> Result<()> {
    remove_inside(&ctx.nova_dir(), appex)?;
    let name = &ctx.metadata.bundle_name;
    // An extension has no `PkgInfo`.
    let (plist, binary) = match platform {
        Auv3Platform::Macos => {
            let contents = appex.join("Contents");
            (
                contents.join("Info.plist"),
                contents.join("MacOS").join(name),
            )
        }
        Auv3Platform::Ios | Auv3Platform::IosSimulator => {
            (appex.join("Info.plist"), appex.join(name))
        }
    };
    fs::create_dir_all(binary.parent().ok_or("appex binary path has no parent")?)?;
    fs::copy(program, &binary)?;
    fs::write(
        &plist,
        appex_info_plist(&ctx.metadata, container_id, platform).to_document(),
    )?;
    match platform {
        Auv3Platform::Macos => finish_release_binaries(ctx, profile, appex),
        Auv3Platform::Ios | Auv3Platform::IosSimulator => strip(profile, &binary),
    }
}

/// The iOS container app: the same program, which runs as the app outside an `.appex`.
fn write_ios_app(
    ctx: &BuildContext,
    profile: BuildProfile,
    app: &Path,
    program: &Path,
    container_id: &str,
    platform: Auv3Platform,
) -> Result<()> {
    fs::create_dir_all(app)?;
    let binary = app.join(&ctx.metadata.bundle_name);
    fs::copy(program, &binary)?;
    strip(profile, &binary)?;
    fs::write(
        app.join("Info.plist"),
        ios_app_info_plist(&ctx.metadata, container_id, platform).to_document(),
    )?;
    fs::write(app.join("PkgInfo"), "APPL????")?;
    Ok(())
}

fn strip(profile: BuildProfile, binary: &Path) -> Result<()> {
    if profile == BuildProfile::Release {
        run(Command::new("strip").arg("-x").arg(binary))?;
    }
    Ok(())
}

/// The extension's `Info.plist`: an Audio Unit extension with a UI
/// (`com.apple.AudioUnit-UI`) whose principal class is the view controller `nova_auv3`
/// registers under the bundle's class prefix. Its `AudioComponents` carry the AU v2
/// build's codes, name, version and tags, each made by that class.
pub(crate) fn appex_info_plist(
    metadata: &PluginMetadata,
    container_id: &str,
    platform: Auv3Platform,
) -> Dict {
    let principal_class = format!(
        "{}_ViewController",
        nova_manifest::auv3_class_prefix(&metadata.bundle_identifier, &metadata.version)
    );
    let components = metadata
        .plugins
        .iter()
        // The extension runs in its own sandbox, whose entitlements say what it reaches.
        .map(|plugin| audio_component(metadata, plugin, &principal_class, true, None));
    Dict::new()
        .string("CFBundleDevelopmentRegion", "en")
        .string("CFBundleDisplayName", &metadata.bundle_name)
        .string("CFBundleExecutable", &metadata.bundle_name)
        // An extension's identifier extends its container's.
        .string("CFBundleIdentifier", format!("{container_id}.auv3"))
        .string("CFBundleInfoDictionaryVersion", "6.0")
        .string("CFBundleName", &metadata.bundle_name)
        .string("CFBundlePackageType", "XPC!")
        .string("CFBundleShortVersionString", &metadata.version)
        .string("CFBundleVersion", &metadata.version)
        .strings("CFBundleSupportedPlatforms", [platform.bundle_platform()])
        .when(platform == Auv3Platform::Macos, |info| {
            info.string("LSMinimumSystemVersion", metadata.macos_minimum())
        })
        .when(platform != Auv3Platform::Macos, |info| {
            info.string("MinimumOSVersion", MINIMUM_IOS)
                .integers("UIDeviceFamily", IOS_DEVICE_FAMILIES)
        })
        .string("NSHumanReadableCopyright", &metadata.copyright)
        .dict(
            "NSExtension",
            Dict::new()
                .dict(
                    "NSExtensionAttributes",
                    Dict::new().dicts("AudioComponents", components),
                )
                .string("NSExtensionPointIdentifier", "com.apple.AudioUnit-UI")
                .string("NSExtensionPrincipalClass", &principal_class),
        )
}

/// `UIDeviceFamily`: iPhone and iPad.
const IOS_DEVICE_FAMILIES: [u64; 2] = [1, 2];

pub(super) fn ios_app_info_plist(
    metadata: &PluginMetadata,
    container_id: &str,
    platform: Auv3Platform,
) -> Dict {
    Dict::new()
        .string("CFBundleDevelopmentRegion", "en")
        .string("CFBundleDisplayName", &metadata.bundle_name)
        .string("CFBundleExecutable", &metadata.bundle_name)
        .string("CFBundleIdentifier", container_id)
        .string("CFBundleInfoDictionaryVersion", "6.0")
        .string("CFBundleName", &metadata.bundle_name)
        .string("CFBundlePackageType", "APPL")
        .string("CFBundleShortVersionString", &metadata.version)
        .string("CFBundleVersion", &metadata.version)
        .strings("CFBundleSupportedPlatforms", [platform.bundle_platform()])
        .bool("LSRequiresIPhoneOS", true)
        .string("MinimumOSVersion", MINIMUM_IOS)
        .integers("UIDeviceFamily", IOS_DEVICE_FAMILIES)
        .dict("UILaunchScreen", Dict::new())
        .strings("UIRequiredDeviceCapabilities", ["arm64"])
        .string("NSHumanReadableCopyright", &metadata.copyright)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_extension_plist_names_the_principal_class_and_every_component() {
        let metadata = crate::metadata::tests::metadata();
        let plist = appex_info_plist(
            &metadata,
            "com.example.test.standalone",
            Auv3Platform::Macos,
        )
        .to_document();
        for expected in [
            "<string>XPC!</string>",
            "<string>com.apple.AudioUnit-UI</string>",
            "<string>NovaAUv3_com_example_test_plugin_1_0_0_ViewController</string>",
            "<string>com.example.test.standalone.auv3</string>",
            "<string>aufx</string>",
            "<string>TstP</string>",
            "<string>Audio-effect</string>",
            "<key>LSMinimumSystemVersion</key>",
            "<string>MacOSX</string>",
        ] {
            assert!(plist.contains(expected), "{expected} missing from\n{plist}");
        }
        assert_eq!(
            plist.matches("<key>factoryFunction</key>").count(),
            metadata.plugins.len()
        );
    }

    #[test]
    fn ios_bundles_name_their_platform_and_minimum_system() {
        let metadata = crate::metadata::tests::metadata();
        let appex = appex_info_plist(&metadata, "com.example.app", Auv3Platform::IosSimulator)
            .to_document();
        assert!(appex.contains("<string>iPhoneSimulator</string>"));
        assert!(appex.contains("<key>MinimumOSVersion</key>"));
        let app = ios_app_info_plist(&metadata, "com.example.app", Auv3Platform::Ios).to_document();
        for expected in [
            "<string>iPhoneOS</string>",
            "<string>APPL</string>",
            "<key>UILaunchScreen</key>",
            "<string>com.example.app</string>",
        ] {
            assert!(app.contains(expected), "{expected} missing from\n{app}");
        }
    }

    #[test]
    fn the_extension_is_sandboxed_and_reaches_the_network_only_when_it_must() {
        let offline = extension_entitlements(false).to_document();
        assert!(offline.contains("com.apple.security.app-sandbox"));
        assert_eq!(offline.matches("<key>").count(), 1);
        let web = extension_entitlements(true).to_document();
        assert!(web.contains("com.apple.security.network.client"));
        assert_eq!(web.matches("<key>").count(), 2);
    }
}
