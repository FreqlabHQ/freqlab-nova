//! `nova export <kind>...`: files other DAWs read, made from plugin.toml's pages and the
//! factory presets (`nova_export`).

use std::path::Path;

use nova_export::{ExportError, ExportKind, PluginExport};
use std::path::PathBuf;

use serde::Serialize;

use crate::errors::{CliError, CliResult, ErrorCode};

/// The kinds `all` stands for, and what `nova export` accepts.
pub const KINDS_HELP: &str = "vst3, au, reaper, ableton, nks, lv2 or all";

/// The kinds named on the command line. `all` is every kind, with Ableton only when the
/// plugin has a Live-saved template (an explicit `ableton` without one is an error).
fn parse_kinds(names: &[String]) -> CliResult<(Vec<ExportKind>, bool)> {
    let mut kinds = Vec::new();
    let mut all = false;
    for name in names.iter().flat_map(|name| name.split(',')) {
        let name = name.trim();
        if name == "all" {
            all = true;
            continue;
        }
        let kind = ExportKind::from_name(name).ok_or_else(|| {
            CliError::new(
                ErrorCode::Usage,
                format!("unknown export kind {name:?}: use {KINDS_HELP}"),
            )
        })?;
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
    if all {
        for kind in ExportKind::ALL {
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
    }
    if kinds.is_empty() {
        return Err(CliError::new(
            ErrorCode::Usage,
            format!("name what to export: {KINDS_HELP}"),
        ));
    }
    Ok((kinds, all))
}

/// Checks the kinds named on the command line without exporting.
///
/// # Errors
///
/// [`ErrorCode::Usage`] when a name isn't a kind or `all`, or none is given.
pub fn check_kinds(names: &[String]) -> CliResult<()> {
    parse_kinds(names).map(|_| ())
}

fn cli_error(error: ExportError) -> CliError {
    let code = match &error {
        ExportError::Manifest(_) => ErrorCode::ManifestInvalid,
        ExportError::Io { .. } => ErrorCode::Io,
        ExportError::MissingTemplate(_) => ErrorCode::TemplateMissing,
        ExportError::Template { .. } => ErrorCode::TemplateInvalid,
    };
    CliError::new(code, error.to_string())
}

/// What `nova export` wrote.
#[derive(Debug, Serialize)]
pub struct ExportReport {
    /// The output folder.
    pub out: PathBuf,
    /// The kinds something was written for.
    pub kinds: Vec<&'static str>,
    /// Every file written.
    pub files: Vec<PathBuf>,
    /// What was left out, and why.
    pub skipped: Vec<Skipped>,
    /// One line for the terminal.
    pub summary: String,
}

/// Something `nova export` left out, and why.
#[derive(Debug, Serialize)]
pub struct Skipped {
    /// The plugin's name.
    pub plugin: String,
    /// The kind left out; absent when the note is about the plugin as a whole.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<&'static str>,
    /// Why, and what to do about it.
    pub reason: String,
}

/// Exports `kinds` for every plugin of the project at `plugin_dir` into `out`. With
/// `all`, Ableton is skipped (and reported in [`ExportReport::skipped`]) for a plugin
/// without a Live-saved template.
///
/// # Errors
///
/// - [`ErrorCode::Usage`] when a kind name is unknown or none is given.
/// - [`ErrorCode::ManifestInvalid`] when plugin.toml or a preset is invalid.
/// - [`ErrorCode::Io`] when a file can't be read or written.
/// - [`ErrorCode::TemplateMissing`] when `ableton` is named and a plugin has no template.
/// - [`ErrorCode::TemplateInvalid`] when an Ableton template isn't usable.
pub fn export(plugin_dir: &Path, kinds: &[String], out: &Path) -> CliResult<ExportReport> {
    let (kinds, all) = parse_kinds(kinds)?;
    let plugins = PluginExport::load(&plugin_dir.join("src-plugin")).map_err(cli_error)?;
    let mut files = Vec::new();
    let mut skipped = Vec::new();
    let mut exported: Vec<&str> = Vec::new();
    for plugin in &plugins {
        if plugin.presets.is_empty() {
            skipped.push(Skipped {
                plugin: plugin.name.clone(),
                kind: None,
                reason:
                    "no factory presets (src-plugin/presets/*.json): only the NKS pages are written"
                        .into(),
            });
        }
        for &kind in &kinds {
            match nova_export::export(plugin, kind, out) {
                Ok(written) => {
                    files.extend(written);
                    if !exported.contains(&kind.name()) {
                        exported.push(kind.name());
                    }
                }
                // `all` leaves out what needs a template the plugin doesn't have.
                Err(ExportError::MissingTemplate(reason)) if all => skipped.push(Skipped {
                    plugin: plugin.name.clone(),
                    kind: Some(kind.name()),
                    reason,
                }),
                Err(error) => return Err(cli_error(error)),
            }
        }
    }
    for note in &skipped {
        eprintln!("note: {}: {}", note.plugin, note.reason);
    }
    Ok(ExportReport {
        summary: format!(
            "wrote {} file(s) ({}) to {}",
            files.len(),
            exported.join(", "),
            out.display()
        ),
        out: out.to_path_buf(),
        kinds: exported,
        files,
        skipped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(names: &[&str]) -> CliResult<(Vec<ExportKind>, bool)> {
        parse_kinds(
            &names
                .iter()
                .map(|name| name.to_string())
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn kinds_parse_lists_and_all() {
        assert_eq!(
            kinds(&["vst3", "au,nks"]).unwrap().0,
            [ExportKind::Vst3, ExportKind::Au, ExportKind::Nks]
        );
        let (all, is_all) = kinds(&["all"]).unwrap();
        assert!(is_all && all.len() == ExportKind::ALL.len());
        assert_eq!(kinds(&["bitwig"]).unwrap_err().code, ErrorCode::Usage);
        assert_eq!(kinds(&[]).unwrap_err().code, ErrorCode::Usage);
    }

    #[test]
    fn exports_the_gain_example() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/gain");
        let out = std::env::temp_dir().join(format!("nova-cli-export-{}", std::process::id()));
        let result = export(&root, &["all".to_string()], &out).unwrap();
        // Gain has no Live template: `all` skips Ableton with the instructions.
        assert!(
            result
                .skipped
                .iter()
                .any(|note| note.kind == Some("ableton"))
        );
        assert!(out.join("vst3/Freqlab/Nova Gain/Unity.vstpreset").is_file());
        // An explicit `ableton` is an error that says how to save a template.
        let error = export(&root, &["ableton".to_string()], &out).unwrap_err();
        assert_eq!(error.code, ErrorCode::TemplateMissing);
        let _ = std::fs::remove_dir_all(&out);
    }
}
