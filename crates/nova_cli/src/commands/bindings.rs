//! `nova codegen`: params.lock and the editor's bindings, regenerated from plugin.toml.

use std::collections::BTreeMap;
use std::path::Path;

use nova_build_ops::BuildConfig;
use nova_cli::errors::{CliError, CliResult, ErrorCode, classify};
use serde::Serialize;

/// What a sync changed.
#[derive(Debug, Serialize)]
pub(crate) struct Bindings {
    pub(crate) changed: Vec<String>,
    pub(crate) warnings: Vec<RetiredKey>,
    pub(crate) summary: String,
}

/// A parameter key that left plugin.toml ([`nova_build_ops::retired_key_warning`]).
#[derive(Debug, Clone, Serialize)]
pub(crate) struct RetiredKey {
    code: &'static str,
    key: String,
    message: String,
    /// The package, in a `--all` run.
    #[serde(skip_serializing_if = "Option::is_none")]
    package: Option<String>,
}

/// `codegen --all`: every package's result, with their changes and warnings together.
#[derive(Debug, Serialize)]
pub(crate) struct AllBindings {
    changed: Vec<String>,
    warnings: Vec<RetiredKey>,
    packages: BTreeMap<String, Bindings>,
    summary: String,
}

fn summary(updated: Option<String>, retired: usize) -> String {
    match (updated, retired) {
        (None, 0) => "bindings are current".to_string(),
        (None, retired) => format!("{retired} parameter key(s) retired (see warnings)"),
        (Some(updated), 0) => format!("updated {updated}"),
        (Some(updated), retired) => {
            format!("updated {updated}; {retired} parameter key(s) retired (see warnings)")
        }
    }
}

/// Regenerates params.lock and the bindings of the plugin at `plugin_root`.
pub(crate) fn sync(plugin_root: &Path) -> CliResult<Bindings> {
    let report =
        nova_build_ops::sync_codegen(&plugin_root.join("src-plugin"), nova_codegen::Mode::Write)
            .map_err(|error| classify(ErrorCode::CodegenFailed, error))?;
    let warnings: Vec<RetiredKey> = report
        .retired
        .iter()
        .map(|key| RetiredKey {
            code: "param_retired",
            key: key.clone(),
            message: nova_build_ops::retired_key_warning(key),
            package: None,
        })
        .collect();
    for warning in &warnings {
        eprintln!("warning: {}", warning.message);
    }
    let names: Vec<String> = report
        .changed
        .iter()
        .filter_map(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    Ok(Bindings {
        changed: report
            .changed
            .iter()
            .map(|path| path.display().to_string())
            .collect(),
        summary: summary(
            (!names.is_empty()).then(|| names.join(", ")),
            warnings.len(),
        ),
        warnings,
    })
}

/// `codegen --all`.
pub(crate) fn sync_all(config: &BuildConfig, package: Option<&str>) -> CliResult<AllBindings> {
    let names = nova_build_ops::select_packages(config, package, true)
        .map_err(|error| classify(ErrorCode::ProjectNotFound, error))?;
    let discovered = nova_build_ops::discover_plugin_packages(config)
        .map_err(|error| classify(ErrorCode::ProjectNotFound, error))?;
    let mut changed = Vec::new();
    let mut warnings = Vec::new();
    let mut packages = BTreeMap::new();
    for name in names {
        let found = discovered
            .iter()
            .find(|candidate| candidate.package_name == name)
            .ok_or_else(|| {
                CliError::new(
                    ErrorCode::ProjectNotFound,
                    format!("no plugin package {name}"),
                )
            })?;
        let result = sync(&found.plugin_root)?;
        changed.extend(result.changed.iter().cloned());
        warnings.extend(result.warnings.iter().cloned().map(|mut warning| {
            warning.package = Some(name.clone());
            warning
        }));
        packages.insert(name, result);
    }
    Ok(AllBindings {
        summary: summary(
            (!changed.is_empty()).then(|| format!("{} file(s)", changed.len())),
            warnings.len(),
        ),
        changed,
        warnings,
        packages,
    })
}
