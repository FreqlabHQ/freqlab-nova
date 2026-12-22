//! `nova render`: builds the CLAP bundle if it is stale, then renders through it.

use std::path::Path;

use nova_build_ops::BuildConfig;
use nova_cli::errors::{CliError, CliResult, ErrorCode, classify};
use nova_cli::render::{RenderReport, RenderRequest};
use nova_cli::tasks;
use nova_manifest::nova_schema::PluginKind;

use super::packages::PluginPackage;

pub(crate) struct RenderOptions<'a> {
    pub(crate) package: Option<&'a str>,
    pub(crate) input: Option<&'a Path>,
    pub(crate) notes: Option<&'a Path>,
    pub(crate) seconds: Option<f64>,
    pub(crate) out: &'a Path,
    pub(crate) release: bool,
    pub(crate) params: &'a [String],
    pub(crate) preset: Option<&'a str>,
    pub(crate) no_build: bool,
}

pub(crate) fn render(config: &BuildConfig, options: &RenderOptions<'_>) -> CliResult<RenderReport> {
    let plugin = PluginPackage::select(config, options.package)?;
    let bundle = plugin.clap_bundle(config, options.release)?;
    let built = !options.no_build && bundle_is_stale(&bundle, &plugin.root.join("src-plugin"));
    if built {
        eprintln!("Building the CLAP bundle first (it was missing or older than src-plugin/)…");
        tasks::run(
            config,
            tasks::Command::Build(tasks::BuildArgs::clap_only(
                &plugin.package,
                options.release,
            )),
        )
        .map_err(|error| classify(ErrorCode::BuildFailed, error))?;
    }
    // A bundle renders its first plugin (`plugin.id`).
    let crate_manifest = nova_manifest::CrateManifest::read(&plugin.manifest_path())
        .map_err(|error| CliError::new(ErrorCode::ManifestInvalid, error.to_string()))?;
    let manifest = crate_manifest.first();
    let resolved = manifest
        .resolved_params()
        .map_err(|error| CliError::new(ErrorCode::ManifestInvalid, error.to_string()))?;
    let longest_smoothing_ms = resolved
        .iter()
        .map(|param| param.smoothing_ms)
        .fold(0.0_f32, f32::max);
    let param_keys: Vec<(String, u32, bool)> = resolved
        .into_iter()
        .map(|param| (param.key, param.id, param.readonly))
        .collect();
    let mut report = nova_cli::render::render(&RenderRequest {
        bundle: &bundle,
        plugin_id: &plugin.id,
        input: options.input,
        notes: options.notes,
        seconds: options.seconds,
        out: options.out,
        params: options.params,
        preset: options.preset,
        param_keys: &param_keys,
        longest_smoothing_ms,
    })?;
    report.built = built;
    // Silence that looks like a pass: say why.
    let instrument = manifest.plugin.kind != PluginKind::Effect;
    if instrument && options.notes.is_none() {
        report
            .warnings
            .push("no --notes: the plugin played no notes (silence)".to_string());
    } else if !instrument && options.input.is_none() {
        report
            .warnings
            .push("no --input: the effect processed silence".to_string());
    }
    Ok(report)
}

/// Whether the bundle's binary is missing or older than any file in `sources` (the
/// plugin crate: code, plugin.toml, params.lock, presets).
fn bundle_is_stale(bundle: &Path, sources: &Path) -> bool {
    let binary = nova_cli::render::binary_of(bundle);
    let Ok(built) = std::fs::metadata(&binary).and_then(|meta| meta.modified()) else {
        return true;
    };
    nova_cli::project::newest_source(sources).is_some_and(|source| source > built)
}
