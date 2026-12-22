//! `nova new`: a project from the templates, with its bindings generated and, for a web
//! editor, its packages installed.

use std::path::Path;

use nova_cli::errors::{CliResult, ErrorCode, classify};
use nova_cli::new::{Kind, NewOptions, NewProject};
use nova_cli::process::run_tool;
use nova_cli::project::{nova_home, require_pnpm};
use nova_cli::tasks;
use serde::Serialize;

use super::packages::task_config;

#[derive(Debug, Serialize)]
pub(crate) struct Created {
    project: NewProject,
    /// Whether the editor's packages were installed.
    installed: bool,
    summary: String,
}

pub(crate) fn create(options: &NewOptions, no_install: bool) -> CliResult<Created> {
    let home = nova_home()?;
    // Only a web editor has packages to install (a rack's editor is a web page). Checked
    // before anything is written, so a missing pnpm leaves no project behind.
    let web = options.ui.is_web() || options.kind == Kind::Rack;
    let install = web && !no_install;
    if install {
        require_pnpm()?;
    }
    let project = nova_cli::new::create(&home, options)?;
    // A project that can't generate its bindings or install its packages is removed
    // again, so fixing the cause and re-running doesn't hit target_exists.
    let prepared = task_config(&project.path)
        .and_then(|config| {
            tasks::run(
                &config,
                tasks::Command::Codegen(tasks::CodegenArgs::package(&project.package)),
            )
            .map_err(|error| classify(ErrorCode::CodegenFailed, error))
        })
        .and_then(|()| {
            if install {
                install_frontend_dependencies(&home, &project.path)
            } else {
                Ok(())
            }
        });
    if let Err(error) = prepared {
        nova_cli::new::discard(&project.path, project.created_dir);
        return Err(error);
    }
    let dev = if web {
        "\n  nova dev          # the editor in a browser"
    } else {
        ""
    };
    let summary = format!(
        "Created {} ({}, {} editor) in {}\n\nNext:\n  cd {}{dev}\n  nova check --json # bindings, tests, editor types (seconds)\n  nova validate     # every validator (minutes)",
        project.name,
        project.kind.name(),
        project.ui.name(),
        project.path.display(),
        project.path.display()
    );
    Ok(Created {
        project,
        installed: install,
        summary,
    })
}

/// Nova's own packages are linked into projects, so their dependencies come from the
/// checkout: install them once, then the project's.
fn install_frontend_dependencies(home: &Path, project: &Path) -> CliResult<()> {
    if !home.join("node_modules").is_dir() {
        eprintln!(
            "Installing Nova's frontend dependencies in {} (once)…",
            home.display()
        );
        run_tool(
            nova_build_ops::tool_command("pnpm")
                .arg("install")
                .current_dir(home),
            "pnpm install (Nova)",
            ErrorCode::BuildFailed,
            true,
        )?;
    }
    run_tool(
        nova_build_ops::tool_command("pnpm")
            .arg("install")
            .current_dir(project),
        "pnpm install",
        ErrorCode::BuildFailed,
        true,
    )
}
