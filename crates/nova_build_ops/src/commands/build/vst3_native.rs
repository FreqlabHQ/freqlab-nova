//! The native VST3 bundle (`[build] backends = { vst3 = "native" }`): the plugin crate
//! built for VST3 alone (`--cfg nova_format_vst3`: it exports `GetPluginFactory` and the
//! module entry points, not `clap_entry`), packaged as `<Name>.vst3` with a
//! `moduleinfo.json` written here from plugin.toml. No CMake, no C++, no SDK.

use std::fs;

use nova_manifest::vst3;
use serde::Serialize;

use crate::Result;
use crate::commands::build::binaries::ensure_exported;
use crate::commands::build::host_helper::embed_host_helper;
use crate::commands::build::macos_bundle::{MacBundle, set_loader_relative_id};
use crate::commands::build::moduleinfo::{Compatibility, compatibility};
use crate::commands::build::resources::embed_resources;
use crate::commands::build::rust_library::{RustPluginBuild, native_cargo_command};
use crate::commands::build::windows_resource::{Binary, link_args};
use crate::commands::build::{copy_windows_pdb_to, finish_release_binaries};
use crate::commands::codesign::{Signer, sign_bundle};
use crate::commands::plist::Dict;
use crate::context::BuildContext;
use crate::metadata::PluginMetadata;
use crate::paths::ensure_exists;
use crate::paths::remove_inside;
use crate::process::run;
use crate::profile::BuildProfile;
use crate::targets::{Platform, WindowsArch};

/// The cfg the export macros read.
const FORMAT_CFG: &str = "nova_format_vst3";

pub(crate) fn build_native_vst3(ctx: &BuildContext, profile: BuildProfile) -> Result<()> {
    let mut command = cargo_command(ctx, profile, None);
    command.args(link_args(ctx, Binary::Plugins)?);
    run(&mut command)?;
    let library = RustPluginBuild::Default.dynamic_library(ctx, profile);
    ensure_exists(&library, "VST3 plugin library")?;
    ensure_exported(ctx.platform, &library, "GetPluginFactory", "VST3")?;

    // The library has the CLAP build's name in cargo's output directory, so it's packaged
    // at once, before another format's build replaces it.
    let bundle = ctx.vst3_bundle(profile);
    remove_inside(&ctx.nova_dir(), &bundle)?;
    let contents = bundle.join("Contents");
    match ctx.platform {
        Platform::Macos => {
            let binary = MacBundle {
                path: &bundle,
                executable: &ctx.metadata.bundle_name,
                info: info_plist(&ctx.metadata),
                pkg_info: "BNDL????",
            }
            .write(ctx, &library)?;
            set_loader_relative_id(ctx, &binary)?;
        }
        Platform::Windows | Platform::Linux => {
            let binary = match ctx.platform {
                Platform::Windows => contents
                    .join(windows_folder(ctx.windows_arch))
                    .join(format!("{}.vst3", ctx.metadata.bundle_name)),
                _ => contents
                    .join(format!("{}-linux", std::env::consts::ARCH))
                    .join(format!("{}.so", ctx.metadata.bundle_name)),
            };
            fs::create_dir_all(binary.parent().ok_or("VST3 binary path has no parent")?)?;
            fs::copy(&library, &binary)?;
        }
    }
    let resources = contents.join("Resources");
    fs::create_dir_all(&resources)?;
    let snapshots = copy_snapshots(ctx, &resources)?;
    fs::write(
        resources.join("moduleinfo.json"),
        module_info(&ctx.metadata, &snapshots)?,
    )?;
    finish_release_binaries(ctx, profile, &bundle)?;
    embed_host_helper(ctx, profile, &bundle)?;
    embed_resources(ctx, &bundle)?;
    if ctx.platform == Platform::Windows {
        copy_windows_pdb_to(ctx, profile, &bundle.with_extension("pdb"))?;
    }
    if ctx.platform == Platform::Macos {
        sign_bundle(&bundle, Signer::AdHoc)?;
    }
    ensure_exists(&bundle, "VST3 bundle")
}

/// The VST3 library's `cargo rustc`, for this machine or for one `slice` of a universal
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

/// A snapshot copied into the bundle: the plugin's index, the scale and the file name, as
/// moduleinfo.json lists it.
#[derive(Serialize)]
pub(crate) struct Snapshot {
    #[serde(skip)]
    plugin: usize,
    #[serde(rename = "Scale Factor")]
    scale: f64,
    #[serde(rename = "Path")]
    file: String,
}

/// Copies each plugin's `vst3_snapshot` (and its `@2x` twin) into `Resources/Snapshots` under
/// the names Steinberg's hosts look for: `<CID>_snapshot.png` and `<CID>_snapshot_2.0x.png`.
fn copy_snapshots(ctx: &BuildContext, resources: &std::path::Path) -> Result<Vec<Snapshot>> {
    let dir = ctx
        .manifest_path
        .parent()
        .ok_or("plugin.toml has no folder")?;
    let mut copied = Vec::new();
    for (index, plugin) in ctx.metadata.plugins.iter().enumerate() {
        let Some(file) = &plugin.vst3_snapshot else {
            continue;
        };
        let source = dir.join(file);
        ensure_exists(&source, "vst3_snapshot")?;
        let twice = dir.join(file.replace(".png", "@2x.png"));
        let cid = &plugin.vst3_class_id;
        let snapshots = resources.join("Snapshots");
        fs::create_dir_all(&snapshots)?;
        for (scale, from, name) in [
            (1.0, Some(source), format!("{cid}_snapshot.png")),
            (
                2.0,
                twice.exists().then_some(twice),
                format!("{cid}_snapshot_2.0x.png"),
            ),
        ] {
            if let Some(from) = from {
                fs::copy(&from, snapshots.join(&name))?;
                copied.push(Snapshot {
                    plugin: index,
                    scale,
                    file: name,
                });
            }
        }
    }
    Ok(copied)
}

/// The SDK's architecture folder inside `Contents` on Windows.
fn windows_folder(arch: WindowsArch) -> &'static str {
    match arch {
        WindowsArch::X64 => "x86_64-win",
        WindowsArch::Arm64 => "arm64-win",
    }
}

pub(super) fn info_plist(metadata: &PluginMetadata) -> Dict {
    Dict::new()
        .string("CFBundleDevelopmentRegion", "English")
        .string("CFBundleExecutable", &metadata.bundle_name)
        // Its own identifier: the CLAP bundle of the same plugin may load in the same process.
        .string(
            "CFBundleIdentifier",
            format!("{}.vst3", metadata.bundle_identifier),
        )
        .string("CFBundleInfoDictionaryVersion", "6.0")
        .string("CFBundleName", &metadata.bundle_name)
        .string("CFBundlePackageType", "BNDL")
        .string("CFBundleSignature", "????")
        .string("CFBundleShortVersionString", &metadata.version)
        .string("CFBundleVersion", &metadata.version)
        .strings("CFBundleSupportedPlatforms", ["MacOSX"])
        .string("LSMinimumSystemVersion", metadata.macos_minimum())
        .string("NSHumanReadableCopyright", &metadata.copyright)
        .bool("CSResourcesFileMapped", true)
}

/// The SDK version the native factory reports (`nova_vst3`'s `SDK_VERSION`).
const SDK_VERSION: &str = "VST 3.8.0";
/// `PClassInfo::kManyInstances`.
const MANY_INSTANCES: i32 = 0x7FFF_FFFF;

/// `Contents/Resources/moduleinfo.json`.
#[derive(Serialize)]
struct ModuleInfo<'a> {
    #[serde(rename = "Name")]
    name: &'a str,
    #[serde(rename = "Version")]
    version: &'a str,
    #[serde(rename = "Factory Info")]
    factory_info: FactoryInfo<'a>,
    #[serde(rename = "Compatibility", skip_serializing_if = "Vec::is_empty")]
    compatibility: Vec<Compatibility<'a>>,
    #[serde(rename = "Classes")]
    classes: Vec<ClassInfo<'a>>,
}

#[derive(Serialize)]
struct FactoryInfo<'a> {
    #[serde(rename = "Vendor")]
    vendor: &'a str,
    #[serde(rename = "URL")]
    url: &'a str,
    #[serde(rename = "E-Mail")]
    email: &'a str,
    #[serde(rename = "Flags")]
    flags: FactoryFlags,
}

#[derive(Serialize)]
struct FactoryFlags {
    #[serde(rename = "Unicode")]
    unicode: bool,
    #[serde(rename = "Classes Discardable")]
    classes_discardable: bool,
    #[serde(rename = "Component Non Discardable")]
    component_non_discardable: bool,
}

#[derive(Serialize)]
struct ClassInfo<'a> {
    #[serde(rename = "CID")]
    cid: String,
    #[serde(rename = "Category")]
    category: &'static str,
    #[serde(rename = "Name")]
    name: &'a str,
    #[serde(rename = "Vendor")]
    vendor: &'a str,
    #[serde(rename = "Version")]
    version: &'a str,
    #[serde(rename = "SDKVersion")]
    sdk_version: &'static str,
    #[serde(rename = "Sub Categories")]
    sub_categories: Vec<&'a str>,
    #[serde(rename = "Class Flags")]
    class_flags: u32,
    #[serde(rename = "Cardinality")]
    cardinality: i32,
    #[serde(rename = "Snapshots")]
    snapshots: Vec<&'a Snapshot>,
}

impl<'a> ClassInfo<'a> {
    fn new(
        cid: String,
        category: &'static str,
        name: &'a str,
        metadata: &'a PluginMetadata,
    ) -> Self {
        Self {
            cid,
            category,
            name,
            vendor: &metadata.company_name,
            version: &metadata.version,
            sdk_version: SDK_VERSION,
            sub_categories: Vec::new(),
            class_flags: 0,
            cardinality: MANY_INSTANCES,
            snapshots: Vec::new(),
        }
    }
}

/// `Contents/Resources/moduleinfo.json`: the classes the factory registers, so hosts list
/// the plugin without loading it. The same content the SDK's `moduleinfotool` writes from
/// a loaded factory (processor, controller, and the compatibility class when a plugin
/// replaces others), from the same plugin.toml values the build gives the factory.
pub(crate) fn module_info(metadata: &PluginMetadata, snapshots: &[Snapshot]) -> Result<String> {
    let email = metadata
        .support_url
        .strip_prefix("mailto:")
        .map(|address| address.split('?').next().unwrap_or(""))
        .filter(|address| address.contains('@'))
        .unwrap_or("");
    let mut classes = Vec::new();
    for (index, plugin) in metadata.plugins.iter().enumerate() {
        classes.push(ClassInfo {
            sub_categories: plugin
                .vst3_subcategories
                .split('|')
                .filter(|category| !category.is_empty())
                .collect(),
            snapshots: snapshots
                .iter()
                .filter(|snapshot| snapshot.plugin == index)
                .collect(),
            ..ClassInfo::new(
                plugin.vst3_class_id.clone(),
                "Audio Module Class",
                &plugin.plugin_name,
                metadata,
            )
        });
        classes.push(ClassInfo::new(
            vst3::class_id_string(vst3::derived_uuid(
                &plugin.plugin_id,
                vst3::CONTROLLER_SUFFIX,
            )),
            "Component Controller Class",
            &plugin.plugin_name,
            metadata,
        ));
    }
    let compatibility = compatibility(metadata);
    if !compatibility.is_empty()
        && let Some(first) = metadata.plugins.first()
    {
        classes.push(ClassInfo {
            version: "",
            ..ClassInfo::new(
                vst3::class_id_string(vst3::derived_uuid(
                    &first.plugin_id,
                    vst3::COMPATIBILITY_SUFFIX,
                )),
                "Plugin Compatibility Class",
                "Compatibility",
                metadata,
            )
        });
    }
    let info = ModuleInfo {
        name: &metadata.bundle_name,
        version: &metadata.version,
        factory_info: FactoryInfo {
            vendor: &metadata.company_name,
            url: &metadata.homepage_url,
            email,
            flags: FactoryFlags {
                unicode: true,
                classes_discardable: false,
                component_non_discardable: false,
            },
        },
        compatibility,
        classes,
    };
    Ok(serde_json::to_string_pretty(&info)? + "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_module_info_lists_processor_controller_and_compatibility_classes() {
        let mut metadata = crate::metadata::tests::metadata();
        metadata.plugins[0].vst3_replaces = vec!["00000000111122223333444444444444".into()];
        let snapshots = [
            Snapshot {
                plugin: 0,
                scale: 1.0,
                file: "5C65BB456F84527B915AA51A30EA5854_snapshot.png".into(),
            },
            Snapshot {
                plugin: 0,
                scale: 2.0,
                file: "5C65BB456F84527B915AA51A30EA5854_snapshot_2.0x.png".into(),
            },
        ];
        let info = module_info(&metadata, &snapshots).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&info).expect("valid JSON");
        let classes = parsed["Classes"].as_array().unwrap();
        assert_eq!(classes.len(), 3);
        assert_eq!(classes[0]["Snapshots"][1]["Scale Factor"], 2.0);
        assert_eq!(
            classes[0]["Snapshots"][0]["Path"],
            "5C65BB456F84527B915AA51A30EA5854_snapshot.png"
        );
        assert_eq!(classes[1]["Snapshots"].as_array().unwrap().len(), 0);
        assert_eq!(classes[0]["CID"], "5C65BB456F84527B915AA51A30EA5854");
        assert_eq!(classes[0]["Sub Categories"][1], "Tools");
        assert_eq!(classes[1]["Category"], "Component Controller Class");
        assert_eq!(classes[2]["Category"], "Plugin Compatibility Class");
        assert_eq!(
            parsed["Compatibility"][0]["Old"][0],
            "00000000111122223333444444444444"
        );
        assert_eq!(parsed["Factory Info"]["E-Mail"], "help@example.com");
    }
}
