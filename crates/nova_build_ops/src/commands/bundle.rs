//! Release bundles: what `nova bundle` hands to users.
//!
//! Each publicly distributed format's release build is staged, signed, and listed with
//! the third-party notices, and with plugin.toml `ship_standalone` each plugin's
//! standalone app too; then an installer is made, signed and notarized. Everything
//! that needs credentials reads them from the environment and is skipped, and reported as
//! skipped, when they're unset:
//!
//! | Variable | Used for |
//! | --- | --- |
//! | `NOVA_MACOS_SIGN_IDENTITY` | `codesign` identity for the bundles ("Developer ID Application: …") |
//! | `NOVA_MACOS_INSTALLER_IDENTITY` | `productbuild --sign` identity ("Developer ID Installer: …") |
//! | `NOVA_NOTARY_PROFILE` | `xcrun notarytool` keychain profile; notarizes and staples the .pkg |
//! | `NOVA_WINDOWS_SIGN_COMMAND` | A command run on each Windows file (the file path is appended). Split like a shell would (quote paths with spaces); never echoed, since it may hold a password |
//! | `NOVA_PACE_WRAPTOOL`, `NOVA_PACE_ACCOUNT`, `NOVA_PACE_WCGUID` | AAX signing with PACE's wraptool |
//! | `NOVA_PACE_SIGNID` (and `NOVA_PACE_SIGNTOOL`), or `NOVA_PACE_KEYFILE` and `NOVA_PACE_KEYPASSWORD` | On Windows, the certificate wraptool signs with: a thumbprint in the certificate store (tokens, HSMs, cloud signing), or a `.pfx` |
//! | `NOVA_PACE_EXTRA_SIGNING_OPTIONS` | Passed through to wraptool's `--extrasigningoptions` |
//! | `NOVA_WEBVIEW2_BOOTSTRAPPER` | A local copy of Microsoft's WebView2 bootstrapper for the Windows installer, or `skip` |
//!
//! Without them bundles are ad-hoc signed (macOS) and installers unsigned: fine for
//! testing on your own machines, not for distribution.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

use crate::context::BuildContext;
use crate::paths::{copy_path, remove_inside};
use crate::process::run;
use crate::targets::{MACOS_UNIVERSAL_TARGETS, Platform, PluginFormat};
use crate::{BuildProfile, Result};

mod linux_installer;
mod macos_installer;
mod notices;
mod signing;
mod windows_installer;

pub use notices::NoticesReport;

/// What a bundle run produced: `bundle.json` in the bundle folder, and `nova bundle`'s
/// result.
#[derive(Debug, Clone, Serialize)]
pub struct BundleReport {
    /// The cargo package name.
    pub package: String,
    /// plugin.toml's version.
    pub version: String,
    /// The bundle folder: `bundle/<package>-<version>` under the plugin's target directory.
    pub dir: PathBuf,
    /// Whether the macOS binaries are x86_64 and arm64 universal.
    pub universal: bool,
    /// Each publicly distributed format staged under `plugins/`.
    pub formats: Vec<BundledFormat>,
    /// Each plugin's standalone app staged under `apps/` (format `standalone`), with
    /// plugin.toml `ship_standalone`; empty without.
    pub apps: Vec<BundledFormat>,
    /// The third-party notices written beside them.
    pub notices: NoticesReport,
    /// The installer made, or why none was.
    pub installer: InstallerReport,
    /// The DAW preset kinds (`vst3`, `au`) the installer puts in the system's preset
    /// folders, from `presets/`. Other exported kinds stay in `presets/` for the user.
    pub installer_presets: Vec<&'static str>,
    /// plugin.toml `[resources] shared`, staged as `content/`, which the installer places
    /// in the system's shared data folder under `<vendor>/<name>`; `None` without one.
    pub content: Option<PathBuf>,
    /// `nova bundle --symbols`: the folder beside the bundle folder holding the release
    /// binaries' symbols (`.dSYM`, `.debug`, `.pdb`), which no installer or archive ships;
    /// `None` without.
    pub symbols: Option<PathBuf>,
}

/// One format's staged bundle.
#[derive(Debug, Clone, Serialize)]
pub struct BundledFormat {
    /// `clap`, `vst3`, `au`, `aax`, or `standalone` for an app.
    pub format: &'static str,
    /// Its copy under the bundle folder's `plugins/`.
    pub path: PathBuf,
    /// `lipo -archs` of the binary (macOS).
    pub architectures: Option<String>,
    /// How it was signed, or why it wasn't.
    pub signing: String,
}

/// The installer made for the platform.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum InstallerReport {
    /// A `.pkg` installing each format into `/Library`.
    Macos {
        /// The `.pkg`, in the bundle folder.
        path: PathBuf,
        /// Whether `NOVA_MACOS_INSTALLER_IDENTITY` signed it.
        signed: bool,
        /// `notarized and stapled`, or why it was skipped.
        notarization: String,
    },
    /// An Inno Setup installer compiled with `iscc`.
    Windows {
        /// The compiled installer.
        path: PathBuf,
        /// The Inno Setup script it was compiled from (`installer.iss`).
        script: PathBuf,
        /// Whether `NOVA_WINDOWS_SIGN_COMMAND` signed the installer.
        signed: bool,
        /// Whether the installer carries the WebView2 bootstrapper (a web editor needs the
        /// runtime).
        webview2_bootstrapper: bool,
    },
    /// The bundle folder as a `.tar.gz`, with `install.sh` in it.
    Linux {
        /// The `.tar.gz`, beside the bundle folder.
        path: PathBuf,
        /// The install script in the bundle folder.
        script: PathBuf,
    },
    /// No installer was made.
    Skipped {
        /// Why (`--no-installer`).
        skipped: &'static str,
    },
}

/// A staged bundle: the format and its copy in the bundle folder's `plugins/`.
pub(crate) struct Staged {
    pub(crate) format: PluginFormat,
    pub(crate) path: PathBuf,
    /// The plugin-hosting helper staged beside a single-file artifact (the CLAP on
    /// Windows and Linux); a bundle carries its own inside.
    pub(crate) helper: Option<PathBuf>,
    /// The bundled resources staged beside a single-file artifact, `<Name> Resources`; a
    /// bundle carries its own inside.
    pub(crate) resources: Option<PathBuf>,
}

/// A standalone app staged in the bundle folder's `apps/`.
#[derive(Debug)]
pub(crate) struct StagedApp {
    /// plugin.toml's standalone name, which menus and shortcuts show.
    pub(crate) name: String,
    /// The plugin's ID, which names its Linux desktop entry.
    pub(crate) plugin_id: String,
    /// The `.app` (macOS) or the program (Windows, Linux).
    pub(crate) path: PathBuf,
    /// The plugin-hosting helper beside a program; an `.app` carries its own.
    pub(crate) helper: Option<PathBuf>,
    /// The bundled resources beside a program, `<Name> Resources`; an `.app` carries its
    /// own.
    pub(crate) resources: Option<PathBuf>,
    /// Whether the app opens the audio input (plugin.toml `standalone_audio_input`).
    pub(crate) audio_input: bool,
    /// Linux: the icon beside the program, `<Name>.png`, which its desktop entry names.
    pub(crate) icon: Option<PathBuf>,
    /// macOS: plugin.toml `[build] macos_entitlements`, which its signature adds.
    pub(crate) entitlements: Vec<String>,
}

/// What an installer places besides the plugins.
#[derive(Debug, Default)]
pub(crate) struct Extras {
    /// The exported DAW presets.
    pub(crate) presets: Presets,
    /// `content/`, plugin.toml `[resources] shared`, and the folder it goes in under the
    /// system's shared data folder: `<vendor>/<name>`, as nova_plugin's
    /// `paths::Resources` looks for it.
    pub(crate) content: Option<(PathBuf, String)>,
    /// The standalone apps, with plugin.toml `ship_standalone`.
    pub(crate) apps: Vec<StagedApp>,
}

/// The exported DAW presets an installer places, each a `<vendor>/<plugin>/` tree under
/// the bundle folder's `presets/`: only for a format the bundle ships.
#[derive(Debug, Default)]
pub(crate) struct Presets {
    /// `presets/vst3`: `.vstpreset` files, into the VST3 preset folder.
    pub(crate) vst3: Option<PathBuf>,
    /// `presets/au`: `.aupreset` files, into `/Library/Audio/Presets` (macOS).
    pub(crate) au: Option<PathBuf>,
}

impl Presets {
    /// Copies the exported `source` (a folder per kind) into `dir/presets`, keeping the
    /// kinds an installer places for the formats in `staged`.
    fn stage(dir: &Path, source: Option<&Path>, staged: &[Staged]) -> Result<Self> {
        let Some(source) = source else {
            return Ok(Self::default());
        };
        let presets = dir.join("presets");
        copy_path(source, &presets)?;
        let kind = |name: &str, format: PluginFormat| {
            let folder = presets.join(name);
            (folder.is_dir() && staged.iter().any(|bundle| bundle.format == format))
                .then_some(folder)
        };
        Ok(Self {
            vst3: kind("vst3", PluginFormat::Vst3),
            au: kind("au", PluginFormat::Au),
        })
    }

    fn kinds(&self) -> Vec<&'static str> {
        [("vst3", &self.vst3), ("au", &self.au)]
            .into_iter()
            .filter_map(|(name, folder)| folder.as_ref().map(|_| name))
            .collect()
    }
}

/// An environment variable that is set to something.
pub(crate) fn env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

/// `lipo -archs`, for the report.
fn architectures(binary: &Path) -> Option<String> {
    let output = Command::new("lipo")
        .arg("-archs")
        .arg(binary)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Makes the release `.clap` universal from the per-architecture cdylibs that the
/// universal wrapper build left behind, with the universal plugin-hosting helper when
/// the plugin hosts plugins.
///
/// # Errors
///
/// - An architecture's library is missing (the universal build hasn't run).
/// - `lipo` or `codesign` fails, or the old binary can't be removed.
/// - Replacing the hosting helper with the universal one fails.
pub fn make_universal_clap(ctx: &BuildContext) -> Result<()> {
    let cargo_root = super::build::universal_cargo_root(ctx);
    let library = ctx
        .platform
        .dynamic_library_name(&ctx.metadata.package_name);
    let slices: Vec<PathBuf> = MACOS_UNIVERSAL_TARGETS
        .iter()
        .map(|(target, _)| cargo_root.join(target).join("release").join(&library))
        .collect();
    for slice in &slices {
        if !slice.exists() {
            return Err(format!("{} is missing (universal build)", slice.display()).into());
        }
    }
    let bundle = ctx.clap_bundle(BuildProfile::Release);
    let binary = bundle
        .join("Contents/MacOS")
        .join(&ctx.metadata.bundle_name);
    remove_inside(&ctx.nova_dir(), &binary)?;
    run(Command::new("lipo")
        .arg("-create")
        .args(&slices)
        .arg("-output")
        .arg(&binary))?;
    // As the single-architecture CLAP is finished: its install name, then its symbols and
    // the strip, before the helper goes in.
    super::build::macos_bundle::set_loader_relative_id(ctx, &binary)?;
    super::build::finish_release_binaries(ctx, BuildProfile::Release, &bundle)?;
    if ctx.hosts_plugins() {
        super::build::embed_universal_host_helper(ctx, &bundle)?;
    }
    // The new binaries invalidated the build's ad-hoc signature.
    super::codesign::sign_bundle(&bundle, super::codesign::Signer::AdHoc)
}

/// Fails when the signing settings in the environment can't produce the bundle asked
/// for. `nova bundle` calls this before its release build: a notarization that can only
/// be rejected would otherwise cost that build first.
///
/// # Errors
///
/// Only with `installer`: on macOS, `NOVA_NOTARY_PROFILE` is set but
/// `NOVA_MACOS_SIGN_IDENTITY` isn't, or the operating system isn't one Nova supports.
pub fn check_bundle_credentials(installer: bool) -> Result<()> {
    if installer && Platform::detect()? == Platform::Macos {
        signing::MacosCredentials::from_env().check_notarization()?;
    }
    Ok(())
}

/// Builds the release bundle directory, notices and installer for one package. The
/// release (and, on macOS, universal) build must already have run, after
/// [`check_bundle_credentials`].
///
/// `presets` is a folder of exported DAW presets, one folder per kind (`vst3`, `au`,
/// `reaper`...), as `nova export` writes it. It is copied to the bundle's `presets/`, and
/// the installer places the VST3 and AU presets in the system's preset folders, for the
/// formats it installs.
///
/// # Errors
///
/// - [`check_bundle_credentials`] fails.
/// - No publicly distributed format has a release build.
/// - Copying, signing (`codesign`, PACE's wraptool, `NOVA_WINDOWS_SIGN_COMMAND`) or
///   writing a file fails.
/// - `cargo metadata` fails while listing the notices.
/// - Making the installer fails: `pkgbuild`, `productbuild`, notarization, `iscc` (not
///   installed, or the script fails), the WebView2 bootstrapper, or `tar`.
pub fn bundle_package(
    ctx: &BuildContext,
    universal: bool,
    installer: bool,
    presets: Option<&Path>,
) -> Result<BundleReport> {
    check_bundle_credentials(installer)?;
    let credentials = signing::MacosCredentials::from_env();
    let version = ctx.metadata.version.clone();
    let bundles_dir = ctx.target_dir.join("bundle");
    let dir = bundles_dir.join(format!("{}-{version}", ctx.package_name));
    remove_inside(&bundles_dir, &dir)?;
    let plugins = dir.join("plugins");
    fs::create_dir_all(&plugins)?;

    // Only formats plugin.toml distributes publicly: a `development_only` format (or a
    // stale bundle from a format the manifest no longer declares) never reaches users.
    let mut candidates = vec![
        (PluginFormat::Clap, ctx.clap_bundle(BuildProfile::Release)),
        (PluginFormat::Vst3, ctx.vst3_bundle(BuildProfile::Release)),
        (PluginFormat::Aax, ctx.aax_bundle(BuildProfile::Release)),
    ];
    if ctx.platform == Platform::Macos {
        candidates.push((PluginFormat::Au, ctx.au_bundle(BuildProfile::Release)));
    }
    if ctx.metadata.publicly_distributes_format(PluginFormat::Lv2) {
        crate::console::print_warning(
            "LV2 isn't packaged in installers yet; the bundle leaves it out",
        );
    }
    let mut staged = Vec::new();
    // The release builds staged, whose symbols are beside them.
    let mut sources = Vec::new();
    for (format, source) in candidates {
        if !ctx.metadata.publicly_distributes_format(format) || !source.exists() {
            continue;
        }
        let (path, helper, resources) = stage_copy(ctx, &source, &plugins)?;
        sources.push(source);
        staged.push(Staged {
            format,
            path,
            helper,
            resources,
        });
    }
    if staged.is_empty() {
        return Err(
            "no release bundles found: the release build produced none of the publicly distributed formats ([plugin] formats minus development_only)"
                .into(),
        );
    }

    let mut formats = Vec::new();
    for bundle in &staged {
        let signing = signing::sign_staged(ctx.platform, bundle, &credentials)?;
        let binary = if ctx.platform == Platform::Macos {
            bundle
                .path
                .join("Contents/MacOS")
                .join(&ctx.metadata.bundle_name)
        } else {
            bundle.path.clone()
        };
        formats.push(BundledFormat {
            format: bundle.format.key(),
            path: bundle.path.clone(),
            architectures: (ctx.platform == Platform::Macos)
                .then(|| architectures(&binary))
                .flatten(),
            signing,
        });
    }

    let apps = stage_apps(ctx, &dir)?;
    if ctx.ships_standalone() {
        sources.extend(
            ctx.metadata
                .plugins
                .iter()
                .map(|plugin| ctx.standalone_artifact_for(BuildProfile::Release, plugin)),
        );
    }
    let symbols = stage_symbols(&bundles_dir, &dir, ctx.symbols.then_some(&sources[..]))?;
    let mut bundled_apps = Vec::new();
    for app in &apps {
        bundled_apps.push(BundledFormat {
            format: "standalone",
            path: app.path.clone(),
            architectures: (ctx.platform == Platform::Macos)
                .then(|| super::build::macos_bundle::bundle_executable(&app.path).ok())
                .flatten()
                .and_then(|binary| architectures(&binary)),
            signing: signing::sign_app(ctx.platform, app, &credentials)?,
        });
    }

    let bundled: Vec<PluginFormat> = staged.iter().map(|bundle| bundle.format).collect();
    let notices = notices::write_notices(
        ctx,
        universal,
        &bundled,
        !apps.is_empty(),
        &dir.join("THIRD_PARTY_NOTICES.txt"),
    )?;
    for license in ["LICENSE", "NOTICE"] {
        let source = ctx.root.join(license);
        if source.exists() {
            fs::copy(&source, dir.join(license))?;
        }
    }

    let extras = Extras {
        presets: Presets::stage(&dir, presets, &staged)?,
        content: stage_content(ctx, &dir)?,
        apps,
    };
    let (installer, installer_presets) = if installer {
        let made = match ctx.platform {
            Platform::Macos => macos_installer::build(ctx, &dir, &staged, &extras, &credentials)?,
            Platform::Windows => windows_installer::build(ctx, &dir, &staged, &extras)?,
            Platform::Linux => linux_installer::build(ctx, &dir, &staged, &extras)?,
        };
        (made, extras.presets.kinds())
    } else {
        let skipped = InstallerReport::Skipped {
            skipped: "--no-installer",
        };
        (skipped, Vec::new())
    };

    let report = BundleReport {
        package: ctx.package_name.clone(),
        version,
        dir: dir.clone(),
        universal,
        formats,
        apps: bundled_apps,
        notices,
        installer,
        installer_presets,
        content: extras.content.map(|(staged, _)| staged),
        symbols,
    };
    fs::write(dir.join("bundle.json"), serde_json::to_vec_pretty(&report)?)?;
    Ok(report)
}

/// `nova bundle --symbols`: copies the symbols the release build wrote beside each of
/// `sources` (`<name>.dSYM` on macOS, `<name>.debug` on Linux, `<name>.pdb` on Windows)
/// into `<bundle folder>-symbols`, beside the bundle folder so that no installer or archive
/// ships them. Without `sources`, only removes an earlier run's folder.
///
/// # Errors
///
/// A source has no symbols beside it (its build kept none), or copying fails.
fn stage_symbols(
    bundles_dir: &Path,
    dir: &Path,
    sources: Option<&[PathBuf]>,
) -> Result<Option<PathBuf>> {
    let mut name = dir
        .file_name()
        .ok_or("the bundle folder has no name")?
        .to_os_string();
    name.push("-symbols");
    let into = bundles_dir.join(name);
    remove_inside(bundles_dir, &into)?;
    let Some(sources) = sources else {
        return Ok(None);
    };
    fs::create_dir_all(&into)?;
    let mut without = Vec::new();
    for source in sources {
        let (Some(folder), Some(name)) = (source.parent(), source.file_name()) else {
            continue;
        };
        let mut found = false;
        for extension in [".dSYM", ".debug", ".pdb"] {
            let mut file = name.to_os_string();
            file.push(extension);
            let symbols = folder.join(&file);
            if symbols.exists() {
                copy_path(&symbols, &into.join(file))?;
                found = true;
            }
        }
        if !found {
            without.push(name.to_string_lossy().into_owned());
        }
    }
    if !without.is_empty() {
        return Err(format!(
            "--symbols: the release build kept no symbols for {}",
            without.join(", ")
        )
        .into());
    }
    Ok(Some(into))
}

/// Copies `source`, a release build's bundle or single file, into the folder `into`,
/// with the plugin-hosting helper and the bundled resources a single file has beside it.
/// Returns the copy, and the helper's and the resources' copies.
fn stage_copy(
    ctx: &BuildContext,
    source: &Path,
    into: &Path,
) -> Result<(PathBuf, Option<PathBuf>, Option<PathBuf>)> {
    let name = source
        .file_name()
        .ok_or_else(|| format!("{} has no file name", source.display()))?;
    let path = into.join(name);
    copy_path(source, &path)?;
    let helper = if ctx.hosts_plugins() && source.is_file() {
        let built = super::build::artifact_helper(ctx, source)?;
        let helper = into.join(built.file_name().ok_or("the helper has no name")?);
        fs::copy(&built, &helper)?;
        Some(helper)
    } else {
        None
    };
    let built_resources = super::build::artifact_resources(source)?;
    let resources = if source.is_file() && built_resources.is_dir() {
        let resources = super::build::artifact_resources(&path)?;
        copy_path(&built_resources, &resources)?;
        Some(resources)
    } else {
        None
    };
    Ok((path, helper, resources))
}

/// Copies each plugin's release standalone app into `dir/apps`, with plugin.toml
/// `ship_standalone`.
fn stage_apps(ctx: &BuildContext, dir: &Path) -> Result<Vec<StagedApp>> {
    if !ctx.ships_standalone() {
        return Ok(Vec::new());
    }
    let into = dir.join("apps");
    fs::create_dir_all(&into)?;
    let mut apps = Vec::new();
    for plugin in &ctx.metadata.plugins {
        let source = ctx.standalone_artifact_for(BuildProfile::Release, plugin);
        if !source.exists() {
            return Err(format!(
                "ship_standalone is set, but the release build made no standalone app at {}",
                source.display()
            )
            .into());
        }
        let (path, helper, resources) = stage_copy(ctx, &source, &into)?;
        // macOS and Windows apps carry their icon inside.
        let icon = match super::build::icon_path(ctx, plugin)? {
            Some(icon) if ctx.platform == Platform::Linux => {
                let staged = into.join(format!("{}.png", plugin.standalone_name));
                fs::copy(icon, &staged)?;
                Some(staged)
            }
            _ => None,
        };
        apps.push(StagedApp {
            name: plugin.standalone_name.clone(),
            plugin_id: plugin.plugin_id.clone(),
            path,
            helper,
            resources,
            audio_input: plugin.standalone_audio_input,
            icon,
            entitlements: ctx.metadata.macos.entitlements.clone(),
        });
    }
    Ok(apps)
}

/// Copies plugin.toml `[resources] shared` into `dir/content`, links followed, with the
/// folder it is installed in: `<vendor>/<name>`.
fn stage_content(ctx: &BuildContext, dir: &Path) -> Result<Option<(PathBuf, String)>> {
    let Some(folder) = &ctx.metadata.resources.shared else {
        return Ok(None);
    };
    let source = ctx
        .manifest_path
        .parent()
        .ok_or("plugin.toml has no folder")?
        .join(folder);
    if !source.is_dir() {
        return Err(format!("[resources] shared: {} is not a folder", source.display()).into());
    }
    let content = dir.join("content");
    super::build::copy_followed(&source, &content)?;
    let installed = format!("{}/{}", ctx.metadata.company_name, ctx.metadata.bundle_name);
    Ok(Some((content, installed)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbols_are_gathered_beside_the_bundle_folder_and_an_earlier_runs_removed() {
        let root = std::env::temp_dir().join(format!("nova-symbols-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let built = root.join("built");
        let bundles = root.join("bundle");
        let dir = bundles.join("gain-1.0.0");
        fs::create_dir_all(built.join("Gain.vst3.dSYM/Contents")).unwrap();
        fs::create_dir_all(&dir).unwrap();
        fs::write(built.join("Gain.vst3.dSYM/Contents/Info.plist"), "").unwrap();
        fs::write(built.join("Gain.clap.debug"), "").unwrap();
        fs::write(built.join("Gain Standalone.exe.pdb"), "").unwrap();
        let sources = [
            built.join("Gain.vst3"),
            built.join("Gain.clap"),
            built.join("Gain Standalone.exe"),
        ];

        let folder = stage_symbols(&bundles, &dir, Some(&sources))
            .unwrap()
            .unwrap();
        assert_eq!(folder, bundles.join("gain-1.0.0-symbols"));
        let mut names: Vec<_> = fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "Gain Standalone.exe.pdb",
                "Gain.clap.debug",
                "Gain.vst3.dSYM"
            ]
        );
        assert!(folder.join("Gain.vst3.dSYM/Contents/Info.plist").is_file());

        assert_eq!(stage_symbols(&bundles, &dir, None).unwrap(), None);
        assert!(!folder.exists());
        // One binary without symbols fails the run, named, though the others have theirs.
        let error = stage_symbols(
            &bundles,
            &dir,
            Some(&[built.join("Gain.clap"), root.join("None.vst3")]),
        )
        .unwrap_err();
        assert!(
            error.to_string().ends_with("no symbols for None.vst3"),
            "{error}"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_report_keeps_the_shape_agents_read() {
        let report = BundleReport {
            package: "nova_gain".into(),
            version: "1.2.0".into(),
            dir: PathBuf::from("/b"),
            universal: true,
            formats: vec![BundledFormat {
                format: "clap",
                path: PathBuf::from("/b/plugins/Nova Gain.clap"),
                architectures: None,
                signing: "signed".into(),
            }],
            apps: Vec::new(),
            notices: NoticesReport {
                path: PathBuf::from("/b/THIRD_PARTY_NOTICES.txt"),
                rust_crates: 3,
                npm_packages: 2,
                sdks: 1,
                missing: Vec::new(),
            },
            installer: InstallerReport::Skipped {
                skipped: "--no-installer",
            },
            installer_presets: Vec::new(),
            content: None,
            symbols: None,
        };
        assert_eq!(
            serde_json::to_value(&report).unwrap(),
            serde_json::json!({
                "package": "nova_gain",
                "version": "1.2.0",
                "dir": "/b",
                "universal": true,
                "formats": [{
                    "format": "clap",
                    "path": "/b/plugins/Nova Gain.clap",
                    "architectures": null,
                    "signing": "signed",
                }],
                "apps": [],
                "notices": {
                    "path": "/b/THIRD_PARTY_NOTICES.txt",
                    "rust_crates": 3,
                    "npm_packages": 2,
                    "sdks": 1,
                    "missing": [],
                },
                "installer": { "skipped": "--no-installer" },
                "installer_presets": [],
                "content": null,
                "symbols": null,
            })
        );
        let windows = InstallerReport::Windows {
            path: PathBuf::from("Nova Gain-1.2.0-setup.exe"),
            script: PathBuf::from("installer.iss"),
            signed: false,
            webview2_bootstrapper: false,
        };
        assert_eq!(
            serde_json::to_value(&windows).unwrap(),
            serde_json::json!({
                "path": "Nova Gain-1.2.0-setup.exe",
                "script": "installer.iss",
                "signed": false,
                "webview2_bootstrapper": false,
            })
        );
    }
}

/// The universal CLAP and the signatures builds put on their bundles, checked with
/// Apple's own tools on tiny one-function libraries instead of a two-architecture plugin
/// build.
#[cfg(test)]
#[cfg(target_os = "macos")]
mod macos_tests {
    use super::*;
    use crate::commands::codesign::{Signer, sign_bundle};

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A one-function dylib for `arch`, or `None` when this machine can't build one.
    fn tiny_dylib(dir: &Path, arch: &str, output: &Path) -> Option<()> {
        fs::create_dir_all(output.parent()?).ok()?;
        let source = dir.join("probe.c");
        fs::write(&source, "int nova_probe(void) { return 42; }\n").ok()?;
        Command::new("cc")
            .args(["-arch", arch, "-dynamiclib", "-o"])
            .arg(output)
            .arg(&source)
            .status()
            .ok()?
            .success()
            .then_some(())
    }

    fn codesign_verifies(path: &Path) -> (bool, String) {
        let verify = Command::new("codesign")
            .args(["--verify", "--deep", "--strict", "--verbose=2"])
            .arg(path)
            .output()
            .expect("codesign runs");
        let details = Command::new("codesign")
            .args(["--display", "--verbose=2"])
            .arg(path)
            .output()
            .expect("codesign runs");
        (
            verify.status.success(),
            String::from_utf8_lossy(&verify.stderr).into_owned()
                + &String::from_utf8_lossy(&details.stderr),
        )
    }

    #[test]
    fn the_universal_clap_has_both_architectures_and_a_valid_ad_hoc_signature() {
        let root = std::env::temp_dir().join(format!("nova-universal-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let _cleanup = TempDir(root.clone());
        let ctx = BuildContext::for_tests(&root, Platform::Macos);
        let library = ctx
            .platform
            .dynamic_library_name(&ctx.metadata.package_name);
        let cargo_root = ctx.nova_dir().join("cargo/macos-universal");
        for (triple, arch) in MACOS_UNIVERSAL_TARGETS {
            let slice = cargo_root.join(triple).join("release").join(&library);
            if tiny_dylib(&root, arch, &slice).is_none() {
                eprintln!("skipped: this machine can't build an {arch} dylib with cc");
                return;
            }
        }
        // The release CLAP bundle as `package_clap` lays it out.
        let bundle = ctx.clap_bundle(BuildProfile::Release);
        fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        let info_plist = crate::commands::build::clap_info_plist(&ctx.metadata).to_document();
        fs::write(bundle.join("Contents/Info.plist"), &info_plist).unwrap();

        make_universal_clap(&ctx).unwrap();

        let binary = bundle
            .join("Contents/MacOS")
            .join(&ctx.metadata.bundle_name);
        let archs = architectures(&binary).expect("lipo reads the binary");
        let mut archs: Vec<&str> = archs.split_whitespace().collect();
        archs.sort_unstable();
        assert_eq!(archs, ["arm64", "x86_64"], "both slices");
        let (verified, details) = codesign_verifies(&bundle);
        assert!(verified, "the ad-hoc signature verifies: {details}");
        assert!(details.contains("Signature=adhoc"), "{details}");

        // A wrapper bundle with the CLAP nested in PlugIns, signed the way the wrapper
        // build signs it: inner code first, so a strict deep verification passes.
        let vst3 = root.join("Probe.vst3");
        fs::create_dir_all(vst3.join("Contents/MacOS")).unwrap();
        fs::create_dir_all(vst3.join("Contents/PlugIns")).unwrap();
        copy_path(&bundle, &vst3.join("Contents/PlugIns/Probe.clap")).unwrap();
        fs::copy(
            &binary,
            vst3.join("Contents/MacOS").join(&ctx.metadata.bundle_name),
        )
        .unwrap();
        // Any bundle Info.plist naming the executable will do for codesign.
        fs::write(vst3.join("Contents/Info.plist"), &info_plist).unwrap();
        // The code a plugin that hosts plugins carries, and a library beside it.
        let helper = vst3.join("Contents/Helpers/nova-plugin-scanner");
        let library = vst3.join("Contents/Frameworks/libprobe.dylib");
        for nested in [&helper, &library] {
            fs::create_dir_all(nested.parent().unwrap()).unwrap();
            fs::copy(&binary, nested).unwrap();
        }
        sign_bundle(&vst3, Signer::AdHoc).unwrap();
        let (verified, details) = codesign_verifies(&vst3);
        assert!(
            verified,
            "the nested bundle's signature verifies: {details}"
        );
        // Every executable in it has a signature of its own, not only the outer seal.
        for code in crate::commands::codesign::nested_code(&vst3).unwrap() {
            let (verified, details) = codesign_verifies(&code);
            assert!(verified, "{}: {details}", code.display());
        }
    }
}
