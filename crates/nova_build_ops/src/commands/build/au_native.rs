//! The native AU v2 bundle (`[build] backends = { au = "native" }`): the plugin crate
//! built for AU alone (`--cfg nova_format_au`: it exports its AU factory, not
//! `clap_entry`), packaged as `<Name>.component` with an `Info.plist` whose
//! `AudioComponents` are written here from plugin.toml. No CMake, no C++, no AudioUnitSDK.

use crate::Result;
use crate::commands::build::binaries::ensure_exported;
use crate::commands::build::finish_release_binaries;
use crate::commands::build::host_helper::embed_host_helper;
use crate::commands::build::macos_bundle::{MacBundle, set_loader_relative_id};
use crate::commands::build::resources::embed_resources;
use crate::commands::build::rust_library::{RustPluginBuild, native_cargo_command};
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
const FORMAT_CFG: &str = "nova_format_au";

pub(crate) fn build_native_au(ctx: &BuildContext, profile: BuildProfile) -> Result<()> {
    if ctx.platform != Platform::Macos {
        return Err("the native AU builds on macOS only".into());
    }
    run(&mut cargo_command(ctx, profile, None))?;
    let library = RustPluginBuild::Default.dynamic_library(ctx, profile);
    ensure_exists(&library, "AU plugin library")?;
    ensure_exported(
        ctx.platform,
        &library,
        &nova_manifest::au_factory_symbol(&ctx.metadata.bundle_identifier),
        "AU",
    )?;

    // The library has the CLAP build's name in cargo's output directory, so it's packaged
    // at once, before another format's build replaces it.
    let bundle = ctx.au_bundle(profile);
    remove_inside(&ctx.nova_dir(), &bundle)?;
    let binary = MacBundle {
        path: &bundle,
        executable: &ctx.metadata.bundle_name,
        info: info_plist(&ctx.metadata, ctx.needs_network_client(), ctx.opens_sockets),
        pkg_info: "BNDL????",
    }
    .write(ctx, &library)?;
    set_loader_relative_id(ctx, &binary)?;
    finish_release_binaries(ctx, profile, &bundle)?;
    embed_host_helper(ctx, profile, &bundle)?;
    embed_resources(ctx, &bundle)?;
    sign_bundle(&bundle, Signer::AdHoc)?;
    ensure_exists(&bundle, "AU bundle")
}

/// The component version AU hosts compare: `major << 16 | minor << 8 | patch`, at least 1,
/// as clap-wrapper's build helper computes it from the bundle version.
/// The AU library's `cargo rustc`, for this machine or for one `slice` of a universal
/// build ([`native_cargo_command`]).
pub(crate) fn cargo_command(
    ctx: &BuildContext,
    profile: BuildProfile,
    slice: Option<(&std::path::Path, &str)>,
) -> std::process::Command {
    let mut command = native_cargo_command(ctx, profile, "cdylib", slice);
    command.args(["--", "--cfg", FORMAT_CFG]);
    command
}

pub(super) fn component_version(version: &str) -> u32 {
    let mut parts = version
        .split('.')
        .map(|part| part.trim().parse::<u32>().unwrap_or(0));
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    ((major << 16) + (minor << 8) + patch).max(1)
}

/// A CLAP feature as an AU tag: its first letter capitalised ("Audio-effect").
pub(super) fn tag(feature: &str) -> String {
    let mut characters = feature.chars();
    match characters.next() {
        Some(first) => first.to_ascii_uppercase().to_string() + characters.as_str(),
        None => String::new(),
    }
}

/// Whether a sandboxed host may load `plugin` into its own process (`sandboxSafe`, "can be
/// loaded directly into a sandboxed process" in Apple's `AudioComponent.h`): only when it
/// reaches no network of its own, through sockets or origins its editor declares. A host
/// whose sandbox denies the network (Final Cut Pro) then loads the rest out of process. A
/// web editor that loads only its own bundle stays sandbox-safe.
pub(crate) fn sandbox_safe(plugin: &PluginProductMetadata, opens_sockets: bool) -> bool {
    !opens_sockets && !plugin.editor_network
}

/// One `AudioComponents` entry: the AU codes, name, description, version and tags a host
/// lists the plugin by, made by `factory`. `resource_usage` is what the plugin needs from
/// a host that sandboxes Audio Units; `None` for an app extension, whose entitlements say it.
pub(super) fn audio_component(
    metadata: &PluginMetadata,
    plugin: &PluginProductMetadata,
    factory: &str,
    sandbox_safe: bool,
    resource_usage: Option<Dict>,
) -> Dict {
    let mut component = Dict::new()
        .string(
            "name",
            format!("{}: {}", metadata.company_name, plugin.plugin_name),
        )
        .string("description", &plugin.description)
        .string("factoryFunction", factory)
        .string("manufacturer", &metadata.auv2_manufacturer_code)
        .string("subtype", &plugin.auv2_subtype)
        .string("type", &plugin.auv2_type)
        .integer("version", u64::from(component_version(&metadata.version)))
        .when(sandbox_safe, |component| {
            component.bool("sandboxSafe", true)
        });
    if let Some(resource_usage) = resource_usage {
        component = component.dict("resourceUsage", resource_usage);
    }
    component.when(!plugin.clap_features.is_empty(), |component| {
        component.strings(
            "tags",
            plugin.clap_features.iter().map(|feature| tag(feature)),
        )
    })
}

/// What a sandboxed host must let the component do (`resourceUsage`).
fn resource_usage(network_client: bool) -> Dict {
    Dict::new()
        // WebKit's helper processes don't start in a sandbox without outgoing
        // connections, so a web editor needs this although it loads only its own
        // bundle; so does a plugin that opens sockets (OSC).
        .when(network_client, |usage| usage.bool("network.client", true))
        // Presets, samples and recordings are read and written where the user keeps
        // them, and a plugin that hosts plugins loads theirs from the plug-in folders.
        .bool("temporary-exception.files.all.read-write", true)
}

/// The bundle's `Info.plist`: one `AudioComponents` entry per plugin, all naming the
/// bundle's one factory function. `network_client`: a sandbox must allow outgoing
/// connections; `opens_sockets`: the plugin opens its own.
pub(crate) fn info_plist(
    metadata: &PluginMetadata,
    network_client: bool,
    opens_sockets: bool,
) -> Dict {
    let factory = nova_manifest::au_factory_symbol(&metadata.bundle_identifier);
    Dict::new()
        .string("CFBundleDevelopmentRegion", "English")
        .string("CFBundleExecutable", &metadata.bundle_name)
        // Its own identifier: the CLAP bundle of the same plugin may load in the same process.
        .string(
            "CFBundleIdentifier",
            format!("{}.component", metadata.bundle_identifier),
        )
        .string("CFBundleInfoDictionaryVersion", "6.0")
        .string("CFBundleName", &metadata.bundle_name)
        .string("CFBundlePackageType", "BNDL")
        .string("CFBundleSignature", "????")
        .string("CFBundleShortVersionString", &metadata.version)
        .string("CFBundleVersion", &metadata.version)
        .strings("CFBundleSupportedPlatforms", ["MacOSX"])
        .string("LSMinimumSystemVersion", metadata.macos_minimum())
        .bool("NSHighResolutionCapable", true)
        .string("NSHumanReadableCopyright", &metadata.copyright)
        .dicts(
            "AudioComponents",
            metadata.plugins.iter().map(|plugin| {
                audio_component(
                    metadata,
                    plugin,
                    &factory,
                    sandbox_safe(plugin, opens_sockets),
                    Some(resource_usage(network_client)),
                )
            }),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_tags_follow_the_wrapper_builds() {
        assert_eq!(component_version("0.1.0"), 256);
        assert_eq!(component_version("1.2.3"), 0x010203);
        assert_eq!(component_version("0.0.0"), 1);
        assert_eq!(tag("audio-effect"), "Audio-effect");
    }

    #[test]
    fn the_info_plist_lists_every_plugin_with_the_bundles_factory() {
        let metadata = crate::metadata::tests::metadata();
        let plist = info_plist(&metadata, true, false).to_document();
        for expected in [
            "<string>aufx</string>",
            "<string>TstP</string>",
            "<string>Example: Test Plugin</string>",
            "<string>NovaAUFactory_com_example_test_plugin</string>",
            "<string>Audio-effect</string>",
            "<integer>65536</integer>",
            "<string>com.example.test-plugin.component</string>",
        ] {
            assert!(plist.contains(expected), "{expected} missing from\n{plist}");
        }
        assert_eq!(plist.matches("<key>factoryFunction</key>").count(), 1);
    }

    #[test]
    fn only_a_plugin_that_reaches_the_network_is_not_sandbox_safe() {
        let mut metadata = crate::metadata::tests::metadata();
        let safe = |metadata: &PluginMetadata, sockets| {
            info_plist(metadata, true, sockets)
                .to_document()
                .contains("<key>sandboxSafe</key>")
        };
        // A web editor that loads only its own bundle.
        assert!(metadata.plugins[0].web_editor);
        assert!(safe(&metadata, false));
        assert!(!safe(&metadata, true));
        metadata.plugins[0].editor_network = true;
        assert!(!safe(&metadata, false));
        // The sandbox's exceptions are still described for hosts that check them.
        let plist = info_plist(&metadata, true, false).to_document();
        assert!(plist.contains("<key>network.client</key>"), "{plist}");
    }
}
