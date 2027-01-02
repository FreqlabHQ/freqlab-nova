//! `THIRD_PARTY_NOTICES.txt`: the licence of every Rust crate the plugin links, every npm
//! package in the editor bundle, and the vendored SDKs.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;
use serde_json::Value;

use crate::Result;
use crate::commands::build::standalone_runtime_feature;
use crate::console::print_detail;
use crate::context::BuildContext;
use crate::dependencies::Dependencies;
use crate::paths::files_in;
use crate::targets::{MACOS_UNIVERSAL_TARGETS, Platform, PluginFormat};

/// What the notices cover.
#[derive(Debug, Clone, Serialize)]
pub struct NoticesReport {
    /// The notices file: `THIRD_PARTY_NOTICES.txt` in the bundle folder.
    pub path: PathBuf,
    /// Rust crates listed, from the plugin's normal dependency graph for the bundle's
    /// targets.
    pub rust_crates: usize,
    /// npm packages listed, from the editor bundle.
    pub npm_packages: usize,
    /// Vendored SDKs and forked or vendored code whose licence text was included.
    pub sdks: usize,
    /// Dependencies and SDKs listed by name only, because no licence text was found for
    /// them (`crate serde 1.0.0`, `SDK CLAP (clap/LICENSE not found)`), and npm packages
    /// that could not be found at all. Each needs its licence added by hand before the
    /// bundle is distributed.
    pub missing: Vec<String>,
}

/// The Rust targets the bundle's binaries were built for: both macOS architectures for a
/// universal build, the Windows architecture asked for, otherwise this machine's. Empty
/// (every platform's crates are listed) when rustc can't name the host.
fn bundle_targets(ctx: &BuildContext, universal: bool) -> Vec<String> {
    if universal && ctx.platform == Platform::Macos {
        return MACOS_UNIVERSAL_TARGETS
            .iter()
            .map(|(target, _)| target.to_string())
            .collect();
    }
    if let Some(target) = ctx.windows_arch.rust_target() {
        return vec![target.to_string()];
    }
    Command::new("rustc")
        .arg("-vV")
        .output()
        .ok()
        .and_then(|output| {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .find_map(|line| line.strip_prefix("host: ").map(str::to_string))
        })
        .into_iter()
        .collect()
}

/// A vendored SDK the wrapper builds into a format, and its licence file under the
/// wrapper directory.
struct Sdk {
    name: &'static str,
    licence: &'static str,
}

const CLAP_WRAPPER: Sdk = Sdk {
    name: "clap-wrapper",
    licence: "clap-wrapper/LICENSE",
};
const CLAP: Sdk = Sdk {
    name: "CLAP",
    licence: "clap/LICENSE",
};
const VST3_SDK: Sdk = Sdk {
    name: "VST 3 SDK (Steinberg)",
    licence: "vst3sdk/LICENSE.txt",
};
const AU_SDK: Sdk = Sdk {
    name: "AudioUnitSDK (Apple)",
    licence: "AudioUnitSDK/LICENSE.txt",
};

/// The SDKs whose code is in the bundle: what the wrapper compiles into each format it
/// built (`wrapped`). The native backends and the CLAP build use none of them; their
/// bindings are Rust crates, listed with the others.
fn bundled_sdks(wrapped: &[PluginFormat]) -> Vec<&'static Sdk> {
    let mut sdks: Vec<&'static Sdk> = Vec::new();
    for format in wrapped {
        let used: &[&'static Sdk] = match format {
            PluginFormat::Vst3 => &[&CLAP_WRAPPER, &CLAP, &VST3_SDK],
            PluginFormat::Au => &[&CLAP_WRAPPER, &CLAP, &AU_SDK],
            PluginFormat::Aax => &[&CLAP_WRAPPER, &CLAP],
            PluginFormat::Clap | PluginFormat::Lv2 => &[],
        };
        for sdk in used {
            if !sdks.iter().any(|seen| seen.name == sdk.name) {
                sdks.push(sdk);
            }
        }
    }
    sdks
}

/// The bundled formats `ctx` builds with the wrapper.
fn wrapped_formats(ctx: &BuildContext, formats: &[PluginFormat]) -> Vec<PluginFormat> {
    let wrapper = nova_manifest::Backend::Wrapper;
    formats
        .iter()
        .copied()
        .filter(|format| match format {
            PluginFormat::Vst3 => ctx.vst3_backend == wrapper,
            PluginFormat::Au => ctx.au_backend == wrapper,
            PluginFormat::Aax => ctx.aax_backend == wrapper,
            PluginFormat::Clap | PluginFormat::Lv2 => false,
        })
        .collect()
}

/// The cargo features the bundle's builds turn on, beyond the plugin's defaults: the
/// native standalone app's, when the bundle ships `apps`, and the native AAX's.
fn build_features(ctx: &BuildContext, apps: bool, formats: &[PluginFormat]) -> Vec<String> {
    let native = nova_manifest::Backend::Native;
    let mut features = ctx.cargo_features.clone();
    if apps && ctx.standalone_backend == native {
        features.push(standalone_runtime_feature(ctx));
    }
    if formats.contains(&PluginFormat::Aax) && ctx.aax_backend == native {
        features.push(ctx.runtime_feature("aax"));
    }
    features
}

/// Writes the notices to `path`, for a bundle of `formats`, and of each plugin's standalone
/// app with `apps`. A dependency or SDK without a licence file is still listed, and named
/// in the report and on the console, so a gap is never silent.
pub(super) fn write_notices(
    ctx: &BuildContext,
    universal: bool,
    formats: &[PluginFormat],
    apps: bool,
    path: &Path,
) -> Result<NoticesReport> {
    let wrapped = wrapped_formats(ctx, formats);
    let mut missing = Vec::new();
    let mut out = format!(
        "THIRD-PARTY NOTICES\n\n{} {} includes the software below. Each part is used under the license that follows its name.\n",
        ctx.metadata.bundle_name, ctx.metadata.version
    );

    // Vendored C and C++ SDKs, built into the VST3, AU and AAX wrappers.
    let mut sdk_count = 0;
    out.push_str("\n\n==================== SDKs ====================\n");
    for sdk in bundled_sdks(&wrapped) {
        let name = sdk.name;
        match fs::read_to_string(ctx.wrapper_dir.join(sdk.licence)) {
            Ok(text) => {
                out.push_str(&format!("\n---- {name} ----\n\n{}\n", text.trim()));
                sdk_count += 1;
            }
            Err(_) => {
                out.push_str(&format!("\n---- {name} ----\n"));
                missing.push(format!("SDK {name} ({} not found)", sdk.licence));
            }
        }
    }
    // Code Nova itself was forked from or vendors (licenses/ in the Nova checkout).
    let licenses = ctx.nova_home.join("licenses");
    if licenses.is_dir() {
        for file in files_in(&licenses)? {
            let text = fs::read_to_string(&file)?;
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            out.push_str(&format!("\n---- {name} ----\n\n{}\n", text.trim()));
            sdk_count += 1;
        }
    } else {
        missing.push(format!(
            "Nova's licences ({} not found)",
            licenses.display()
        ));
    }

    // Rust: the crates the plugin's builds link (not its dev or build dependencies), for
    // the targets the bundle was built for (a macOS build carries no Windows crates).
    let dependencies = Dependencies::resolve(
        &ctx.plugin_manifest(),
        &ctx.package_name,
        &build_features(ctx, apps, formats),
        &bundle_targets(ctx, universal),
    )?;
    let metadata = cargo_metadata::MetadataCommand::new()
        .manifest_path(ctx.plugin_manifest())
        .exec()?;
    out.push_str("\n\n==================== Rust crates ====================\n");
    let mut crate_count = 0;
    for (name, version) in dependencies.iter() {
        // Known by name and version: one from two sources (crates.io and a git checkout)
        // is listed for each.
        let packages: Vec<_> = metadata
            .packages
            .iter()
            .filter(|package| {
                package.name.as_str() == name && package.version.to_string() == version
            })
            .collect();
        if packages.is_empty() {
            missing.push(format!("crate {name} {version} (not in cargo metadata)"));
        }
        for package in packages {
            crate_count += 1;
            let license = package
                .license
                .clone()
                .unwrap_or_else(|| "see license file".into());
            out.push_str(&format!(
                "\n---- {} {} ({license}) ----\n",
                package.name, package.version
            ));
            if let Some(repository) = &package.repository {
                out.push_str(&format!("{repository}\n"));
            }
            let dir = package
                .manifest_path
                .parent()
                .map(|dir| dir.as_std_path().to_path_buf());
            let texts = dir.map(|dir| license_texts(&dir)).unwrap_or_default();
            if texts.is_empty() {
                missing.push(format!("crate {} {}", package.name, package.version));
            }
            for text in texts {
                out.push_str(&format!("\n{}\n", text.trim()));
            }
        }
    }

    // npm: the editor's production dependencies, resolved as Node does.
    let mut npm = BTreeMap::new();
    let gui = ctx.gui_dir();
    if let Ok(text) = fs::read_to_string(gui.join("package.json"))
        && let Ok(json) = serde_json::from_str::<Value>(&text)
    {
        let mut queue: Vec<(String, PathBuf)> = json["dependencies"]
            .as_object()
            .map(|deps| {
                deps.keys()
                    .map(|name| (name.clone(), gui.clone()))
                    .collect()
            })
            .unwrap_or_default();
        while let Some((name, from)) = queue.pop() {
            let package = resolve_node_package(&name, &from).and_then(|dir| {
                let text = fs::read_to_string(dir.join("package.json")).ok()?;
                Some((dir, serde_json::from_str::<Value>(&text).ok()?))
            });
            let Some((dir, json)) = package else {
                // Not installed (an optional or platform-specific package), or unreadable.
                let entry = format!("npm package {name} (not found from {})", from.display());
                if !missing.contains(&entry) {
                    missing.push(entry);
                }
                continue;
            };
            let version = json["version"].as_str().unwrap_or_default().to_string();
            if npm.contains_key(&(name.clone(), version.clone())) {
                continue;
            }
            let license = json["license"]
                .as_str()
                .unwrap_or("see license file")
                .to_string();
            for dependency in json["dependencies"]
                .as_object()
                .into_iter()
                .flat_map(|deps| deps.keys())
            {
                queue.push((dependency.clone(), dir.clone()));
            }
            let texts = license_texts(&dir);
            if texts.is_empty() {
                missing.push(format!("npm package {name} {version}"));
            }
            npm.insert((name, version), (license, texts));
        }
    }
    out.push_str("\n\n==================== npm packages (editor) ====================\n");
    for ((name, version), (license, texts)) in &npm {
        out.push_str(&format!("\n---- {name} {version} ({license}) ----\n"));
        for text in texts {
            out.push_str(&format!("\n{}\n", text.trim()));
        }
    }
    fs::write(path, out)?;
    missing.sort();
    if !missing.is_empty() {
        print_detail(&format!(
            "warning: no licence text was found for {} dependencies; add them to {} before distributing:",
            missing.len(),
            path.display()
        ));
        for entry in &missing {
            print_detail(&format!("  {entry}"));
        }
    }
    Ok(NoticesReport {
        path: path.to_path_buf(),
        rust_crates: crate_count,
        npm_packages: npm.len(),
        sdks: sdk_count,
        missing,
    })
}

/// Node's lookup: `node_modules/<name>` in `from` or any parent, following links.
fn resolve_node_package(name: &str, from: &Path) -> Option<PathBuf> {
    let from = fs::canonicalize(from).ok()?;
    from.ancestors()
        .map(|dir| dir.join("node_modules").join(name))
        .find(|candidate| candidate.join("package.json").exists())
        .and_then(|found| fs::canonicalize(found).ok())
}

/// The license files at the top of a crate. A `-sys` crate that vendors C code (libvorbis
/// and libogg in `vorbis_vendor/`, `ogg_vendor/`) often has none there, so then the
/// license files one folder down are used.
fn license_texts(dir: &Path) -> Vec<String> {
    let top = license_files(dir);
    let files = if top.is_empty() {
        let mut nested: Vec<PathBuf> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .flat_map(|path| license_files(&path))
            .collect();
        nested.sort();
        nested
    } else {
        top
    };
    files
        .into_iter()
        .filter_map(|path| fs::read_to_string(path).ok())
        .collect()
}

fn license_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        let upper = name.to_ascii_uppercase();
                        upper.starts_with("LICENSE")
                            || upper.starts_with("LICENCE")
                            || upper.starts_with("COPYING")
                            || upper.starts_with("NOTICE")
                    })
        })
        .collect();
    files.sort();
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sdks_listed_are_those_the_wrapper_built_in() {
        let names = |wrapped: &[PluginFormat]| {
            bundled_sdks(wrapped)
                .iter()
                .map(|sdk| sdk.name)
                .collect::<Vec<_>>()
        };
        assert!(names(&[]).is_empty(), "native backends and CLAP carry none");
        assert_eq!(
            names(&[PluginFormat::Vst3, PluginFormat::Au]),
            [
                "clap-wrapper",
                "CLAP",
                "VST 3 SDK (Steinberg)",
                "AudioUnitSDK (Apple)"
            ]
        );
        assert_eq!(names(&[PluginFormat::Aax]), ["clap-wrapper", "CLAP"]);
    }

    #[test]
    fn by_default_only_the_aax_is_wrapped() {
        let ctx = BuildContext::for_tests(Path::new("project"), Platform::Macos);
        let formats = [
            PluginFormat::Clap,
            PluginFormat::Vst3,
            PluginFormat::Au,
            PluginFormat::Aax,
        ];
        assert_eq!(wrapped_formats(&ctx, &formats), [PluginFormat::Aax]);
    }

    #[test]
    fn the_crates_listed_include_the_native_app_and_aax_builds_features() {
        let mut ctx = BuildContext::for_tests(Path::new("project"), Platform::Macos);
        ctx.standalone_backend = nova_manifest::Backend::Wrapper;
        ctx.aax_backend = nova_manifest::Backend::Wrapper;
        let formats = [PluginFormat::Clap, PluginFormat::Aax];
        assert!(
            build_features(&ctx, true, &formats).is_empty(),
            "wrapper builds"
        );

        ctx.standalone_backend = nova_manifest::Backend::Native;
        ctx.aax_backend = nova_manifest::Backend::Native;
        let standalone = standalone_runtime_feature(&ctx);
        let aax = ctx.runtime_feature("aax");
        assert_eq!(build_features(&ctx, true, &formats), [standalone, aax]);
        assert!(build_features(&ctx, false, &[PluginFormat::Clap]).is_empty());
    }

    #[test]
    fn a_crate_without_top_level_licenses_uses_its_vendored_ones() {
        let root = std::env::temp_dir().join(format!("nova-notices-{}", std::process::id()));
        let crate_dir = root.join("vorbis-sys");
        fs::create_dir_all(crate_dir.join("vorbis_vendor")).unwrap();
        fs::create_dir_all(crate_dir.join("src")).unwrap();
        fs::write(crate_dir.join("vorbis_vendor/COPYING"), "Xiph BSD").unwrap();
        fs::write(crate_dir.join("src/lib.rs"), "").unwrap();
        assert_eq!(license_texts(&crate_dir), ["Xiph BSD"]);

        // Top-level licenses win; nested ones are then left out.
        fs::write(crate_dir.join("LICENSE"), "BSD-3-Clause").unwrap();
        assert_eq!(license_texts(&crate_dir), ["BSD-3-Clause"]);
        fs::remove_dir_all(&root).unwrap();
    }
}
