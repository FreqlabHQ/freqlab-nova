//! `nova bundle`: release builds, made universal on macOS, then staged with notices,
//! signed when configured, and packed into an installer.

use nova_build_ops::targets::PluginFormat;
use nova_build_ops::{BuildConfig, BuildContext, BundleReport, WrapperTarget};
use nova_cli::errors::{CliError, CliResult, ErrorCode, classify};
use nova_cli::export::ExportReport;
use nova_cli::tasks;
use serde::Serialize;

use super::packages::PluginPackage;

/// The bundle report, with the DAW files exported into it when `--export` asked.
#[derive(Debug, Serialize)]
pub(crate) struct Bundled {
    #[serde(flatten)]
    report: BundleReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    export: Option<ExportReport>,
    summary: String,
}

pub(crate) fn bundle(
    config: &BuildConfig,
    package: Option<&str>,
    native: bool,
    installer: bool,
    export: &[String],
) -> CliResult<Bundled> {
    if !export.is_empty() {
        // Checked before the build, so a typo doesn't cost a release build.
        nova_cli::export::check_kinds(export)?;
    }
    // Also before the build: signing settings that can only end in a rejected notarization.
    nova_build_ops::check_bundle_credentials(installer)
        .map_err(|error| classify(ErrorCode::BuildFailed, error))?;
    let plugin = PluginPackage::select(config, package)?;
    tasks::run(
        config,
        tasks::Command::Build(tasks::BuildArgs::release_all(&plugin.package)),
    )
    .map_err(|error| classify(ErrorCode::BuildFailed, error))?;
    let ctx = BuildContext::new(config, &plugin.package)
        .map_err(|error| classify(ErrorCode::Internal, error))?;
    let universal = cfg!(target_os = "macos") && !native;
    if universal {
        build_universal(&ctx)?;
    }
    // Exported before the installer is made, so it can install the VST3 and AU presets.
    let staging = ctx.nova_dir().join("bundle-presets");
    let mut export = if export.is_empty() {
        None
    } else {
        if staging.exists() {
            std::fs::remove_dir_all(&staging)?;
        }
        Some(nova_cli::export::export(&plugin.root, export, &staging)?)
    };
    let report = nova_build_ops::bundle_package(
        &ctx,
        universal,
        installer,
        export.as_ref().map(|_| staging.as_path()),
    )
    .map_err(|error| classify(ErrorCode::BuildFailed, error))?;
    let mut summary = format!("bundle in {}", report.dir.display());
    if let Some(exported) = &mut export {
        // Reported where the files now are: the bundle's `presets/`.
        let presets = report.dir.join("presets");
        for file in &mut exported.files {
            if let Ok(relative) = file.strip_prefix(&staging) {
                *file = presets.join(relative);
            }
        }
        exported.summary = format!(
            "wrote {} file(s) ({}) to {}",
            exported.files.len(),
            exported.kinds.join(", "),
            presets.display()
        );
        exported.out = presets;
        summary = format!("{summary}; {}", exported.summary);
        if !report.installer_presets.is_empty() {
            summary = format!(
                "{summary}; the installer places the {} presets",
                report.installer_presets.join(" and ")
            );
        }
    }
    Ok(Bundled {
        report,
        export,
        summary,
    })
}

/// Rebuilds the distributed formats as x86_64 and arm64 universal binaries.
fn build_universal(ctx: &BuildContext) -> CliResult<()> {
    // A toolchain installed without rustup can't be asked: its build says what it lacks.
    if let Some(installed) = nova_build_ops::installed_rust_targets() {
        for (target, _) in nova_build_ops::targets::MACOS_UNIVERSAL_TARGETS {
            if !installed.iter().any(|installed| installed == target) {
                return Err(CliError::new(
                    ErrorCode::ToolMissing,
                    format!(
                        "universal builds need `rustup target add {target}` (or pass --native)"
                    ),
                ));
            }
        }
    }
    // The wrappers plugin.toml distributes (the CLAP is made universal below). An empty
    // list still builds both Rust slices, which the universal CLAP needs.
    let wrappers: Vec<_> = ctx
        .public_plugin_formats()
        .filter_map(|format| match format {
            PluginFormat::Vst3 => Some(WrapperTarget::Vst3),
            PluginFormat::Au => Some(WrapperTarget::Au),
            PluginFormat::Aax => Some(WrapperTarget::Aax),
            PluginFormat::Clap => None,
        })
        .collect();
    nova_build_ops::build_macos_universal_wrappers(ctx, &wrappers)
        .map_err(|error| classify(ErrorCode::BuildFailed, error))?;
    nova_build_ops::make_universal_clap(ctx)
        .map_err(|error| classify(ErrorCode::BuildFailed, error))
}
