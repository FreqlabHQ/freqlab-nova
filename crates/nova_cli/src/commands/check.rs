//! `nova check`: the fast loop. Regenerates the bindings, runs the plugin's tests and
//! typechecks the editor; the validators are `nova validate`'s.

use std::process::Command;

use nova_build_ops::BuildConfig;
use nova_cli::errors::{CliResult, ErrorCode, classify};
use nova_cli::process::run_checked;
use serde::Serialize;

use super::bindings::{self, RetiredKey};
use super::packages::PluginPackage;

#[derive(Debug, Serialize)]
pub(crate) struct Checked {
    codegen: bool,
    changed: Vec<String>,
    warnings: Vec<Warning>,
    tests: bool,
    /// Whether there was an editor to typecheck.
    typecheck: bool,
    summary: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum Warning {
    Retired(RetiredKey),
    /// An image or media file the editor embeds that will cost size or quality.
    Asset(String),
}

pub(crate) fn check(config: &BuildConfig, package: Option<&str>) -> CliResult<Checked> {
    let plugin = PluginPackage::select(config, package)?;
    let codegen = bindings::sync(&plugin.root)?;
    run_checked(
        Command::new("cargo")
            .args(["test", "-p", &plugin.package])
            .current_dir(&config.root),
        "cargo test",
        ErrorCode::TestFailed,
    )?;
    let gui = plugin.root.join("src-gui");
    let mut warnings: Vec<Warning> = codegen.warnings.into_iter().map(Warning::Retired).collect();
    // Images and media the editor will embed (src/ and public/ are what Vite bundles).
    for dir in ["src", "public"] {
        let checked = nova_manifest::ui_assets::check_ui_assets(&gui.join(dir))
            .map_err(|error| classify(ErrorCode::Io, error))?;
        warnings.extend(
            checked
                .into_iter()
                .map(|warning| Warning::Asset(format!("src-gui/{dir}/{warning}"))),
        );
    }
    let typecheck = gui.join("package.json").exists();
    if typecheck {
        run_checked(
            nova_build_ops::tool_command("pnpm")
                .args(["run", "typecheck"])
                .current_dir(&gui),
            "editor typecheck",
            ErrorCode::TypecheckFailed,
        )?;
    }
    Ok(Checked {
        codegen: true,
        changed: codegen.changed,
        warnings,
        tests: true,
        typecheck,
        summary: "bindings current, tests pass, editor typechecks (run `nova validate` for the validators)",
    })
}
