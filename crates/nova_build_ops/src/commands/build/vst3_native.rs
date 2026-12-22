//! The native VST3 bundle (`[build] backends = { vst3 = "native" }`): the plugin crate
//! built for VST3 alone (`--cfg nova_format_vst3`: it exports `GetPluginFactory` and the
//! module entry points, not `clap_entry`), packaged as `<Name>.vst3` with a
//! `moduleinfo.json` written here from plugin.toml. No CMake, no C++, no SDK.

use std::fs;

use crate::Result;
use crate::commands::build::binaries::ensure_exported;
use crate::commands::build::host_helper::embed_host_helper;
use crate::commands::build::macos_bundle::{MacBundle, set_loader_relative_id};
use crate::commands::build::rust_library::{RustPluginBuild, plugin_cargo_command};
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
    let mut command = plugin_cargo_command(
        ctx,
        profile,
        RustPluginBuild::Default,
        &["--crate-type", "cdylib"],
    );
    command.args(["--", "--cfg", FORMAT_CFG]);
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
            .write(&library)?;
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
        module_info(&ctx.metadata, &snapshots),
    )?;
    finish_release_binaries(ctx, profile, &bundle)?;
    embed_host_helper(ctx, profile, &bundle)?;
    if ctx.platform == Platform::Windows {
        copy_windows_pdb_to(ctx, profile, &bundle.with_extension("pdb"))?;
    }
    if ctx.platform == Platform::Macos {
        sign_bundle(&bundle, Signer::AdHoc)?;
    }
    ensure_exists(&bundle, "VST3 bundle")
}

/// A snapshot copied into the bundle: the plugin's index, the scale and the file name.
pub(crate) struct Snapshot {
    plugin: usize,
    scale: f64,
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
        let cid = class_id(&plugin.vst3_component_id);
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
        .string("NSHumanReadableCopyright", &metadata.copyright)
        .bool("CSResourcesFileMapped", true)
}

/// A JSON string literal.
fn json(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The class ID string of a UUID from plugin.toml (`vst3_component`).
fn class_id(uuid: &str) -> String {
    uuid.replace('-', "").to_ascii_uppercase()
}

/// `Contents/Resources/moduleinfo.json`: the classes the factory registers, so hosts list
/// the plugin without loading it. The same content the SDK's `moduleinfotool` writes from
/// a loaded factory (processor, controller, and the compatibility class when a plugin
/// replaces others), from the same plugin.toml values the build gives the factory.
pub(crate) fn module_info(metadata: &PluginMetadata, snapshots: &[Snapshot]) -> String {
    let vendor = &metadata.company_name;
    let email = metadata
        .support_url
        .strip_prefix("mailto:")
        .map(|address| address.split('?').next().unwrap_or(""))
        .filter(|address| address.contains('@'))
        .unwrap_or("");
    let mut classes = Vec::new();
    for (index, plugin) in metadata.plugins.iter().enumerate() {
        let snapshots: Vec<String> = snapshots
            .iter()
            .filter(|snapshot| snapshot.plugin == index)
            .map(|snapshot| {
                format!(
                    "{{ \"Scale Factor\": {:.1}, \"Path\": {} }}",
                    snapshot.scale,
                    json(&snapshot.file)
                )
            })
            .collect();
        let sub_categories: Vec<String> = plugin
            .vst3_subcategories
            .split('|')
            .filter(|category| !category.is_empty())
            .map(json)
            .collect();
        classes.push(class_entry(
            &class_id(&plugin.vst3_component_id),
            "Audio Module Class",
            &plugin.plugin_name,
            vendor,
            &metadata.version,
            &sub_categories,
            &snapshots,
        ));
        let controller =
            nova_manifest::vst3::class_id_string(nova_manifest::vst3::name_uuid(&format!(
                "{}{}",
                plugin.plugin_id,
                nova_manifest::vst3::CONTROLLER_SUFFIX
            )));
        classes.push(class_entry(
            &controller,
            "Component Controller Class",
            &plugin.plugin_name,
            vendor,
            &metadata.version,
            &[],
            &[],
        ));
    }
    let compatibility: Vec<String> = metadata
        .plugins
        .iter()
        .filter(|plugin| !plugin.vst3_replaces.is_empty())
        .map(|plugin| {
            let old: Vec<String> = plugin
                .vst3_replaces
                .iter()
                .map(|id| json(&class_id(id)))
                .collect();
            format!(
                "    {{\n      \"New\": {},\n      \"Old\": [{}]\n    }}",
                json(&class_id(&plugin.vst3_component_id)),
                old.join(", ")
            )
        })
        .collect();
    if !compatibility.is_empty()
        && let Some(first) = metadata.plugins.first()
    {
        let id = nova_manifest::vst3::class_id_string(nova_manifest::vst3::name_uuid(&format!(
            "{}{}",
            first.plugin_id,
            nova_manifest::vst3::COMPATIBILITY_SUFFIX
        )));
        classes.push(class_entry(
            &id,
            "Plugin Compatibility Class",
            "Compatibility",
            vendor,
            "",
            &[],
            &[],
        ));
    }
    let mut out = format!(
        "{{\n  \"Name\": {},\n  \"Version\": {},\n  \"Factory Info\": {{\n    \"Vendor\": {},\n    \"URL\": {},\n    \"E-Mail\": {},\n    \"Flags\": {{\n      \"Unicode\": true,\n      \"Classes Discardable\": false,\n      \"Component Non Discardable\": false\n    }}\n  }},\n",
        json(&metadata.bundle_name),
        json(&metadata.version),
        json(vendor),
        json(&metadata.homepage_url),
        json(email),
    );
    if !compatibility.is_empty() {
        out.push_str(&format!(
            "  \"Compatibility\": [\n{}\n  ],\n",
            compatibility.join(",\n")
        ));
    }
    out.push_str(&format!(
        "  \"Classes\": [\n{}\n  ]\n}}\n",
        classes.join(",\n")
    ));
    out
}

fn class_entry(
    cid: &str,
    category: &str,
    name: &str,
    vendor: &str,
    version: &str,
    sub_categories: &[String],
    snapshots: &[String],
) -> String {
    format!(
        "    {{\n      \"CID\": {},\n      \"Category\": {},\n      \"Name\": {},\n      \"Vendor\": {},\n      \"Version\": {},\n      \"SDKVersion\": \"VST 3.8.0\",\n      \"Sub Categories\": [{}],\n      \"Class Flags\": 0,\n      \"Cardinality\": 2147483647,\n      \"Snapshots\": [{}]\n    }}",
        json(cid),
        json(category),
        json(name),
        json(vendor),
        json(version),
        sub_categories.join(", "),
        snapshots.join(", "),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_module_info_lists_processor_controller_and_compatibility_classes() {
        let mut metadata = crate::metadata::tests::metadata();
        metadata.plugins[0].vst3_replaces = vec!["00000000-1111-2222-3333-444444444444".into()];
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
        let info = module_info(&metadata, &snapshots);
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
