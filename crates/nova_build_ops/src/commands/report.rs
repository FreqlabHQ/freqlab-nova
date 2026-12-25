//! One validation report per package: every validator step of a `validate` run, in one
//! JSON format, at `<cargo target>/nova-plugins/<plugin dir>/validation/<package>/report.json`.
//! Each validator's own output stays where it was (pluginval's JSON beside it); this file
//! is the summary CI and `nova validate --json` point at.

use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use serde_json::{Value, json};

use crate::Result;
use crate::console::print_warning;
use crate::context::BuildContext;

/// The `schema` value of every report this crate writes; changes when the format does.
pub const REPORT_SCHEMA: &str = "nova-validation/1";

fn path(ctx: &BuildContext) -> PathBuf {
    ctx.target_dir
        .join("validation")
        .join(&ctx.package_name)
        .join("report.json")
}

/// Starts a fresh report for this package and returns its path.
///
/// # Errors
///
/// The report's folder or file can't be written.
pub fn reset_validation_report(ctx: &BuildContext, release: bool) -> Result<PathBuf> {
    let path = path(ctx);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let report = json!({
        "schema": REPORT_SCHEMA,
        "package": ctx.package_name,
        "profile": if release { "release" } else { "debug" },
        "platform": std::env::consts::OS,
        "steps": [],
    });
    fs::write(&path, serde_json::to_vec_pretty(&report)?)?;
    Ok(path)
}

/// Appends one step. A missing or unreadable report is started afresh, so a lone
/// validator run still leaves a valid file.
pub(crate) fn record(ctx: &BuildContext, step: Value) {
    let path = path(ctx);
    let mut report = fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .filter(|value| value["schema"] == REPORT_SCHEMA)
        .unwrap_or_else(
            || json!({ "schema": REPORT_SCHEMA, "package": ctx.package_name, "steps": [] }),
        );
    if let Some(steps) = report["steps"].as_array_mut() {
        steps.push(step);
    }
    let ok = report["steps"]
        .as_array()
        .is_some_and(|steps| steps.iter().all(|step| step["ok"] == true));
    report["ok"] = Value::Bool(ok);
    // A report that can't be written must not fail the validation it describes.
    let written = path
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .map_err(|error| error.to_string())
        .and_then(|()| serde_json::to_vec_pretty(&report).map_err(|error| error.to_string()))
        .and_then(|bytes| fs::write(&path, bytes).map_err(|error| error.to_string()));
    if let Err(error) = written {
        print_warning(&format!("failed to write {}: {error}", path.display()));
    }
}

/// Runs a validator and records it: `validator`, `format`, extra fields, pass or fail,
/// and how long it took.
pub(crate) fn timed<T>(
    ctx: &BuildContext,
    validator: &str,
    format: &str,
    extra: Value,
    run: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let started = Instant::now();
    let result = run();
    let mut step = json!({
        "validator": validator,
        "format": format,
        "ok": result.is_ok(),
        "duration_ms": started.elapsed().as_millis() as u64,
    });
    if let (Some(step), Some(extra)) = (step.as_object_mut(), extra.as_object()) {
        step.extend(extra.clone());
    }
    if let Err(error) = &result {
        step["error"] = Value::String(error.to_string());
    }
    record(ctx, step);
    result
}
