//! Repository-local `cargo xtask`: the build tasks in `nova_cli::tasks`, run on this
//! repository's workspace (`nova` runs the same tasks on any Nova project), and the tasks
//! only this repository has: `ci`, the checks `.github/workflows/ci.yml` runs, `api-docs`,
//! the site's API reference, `quality` and `test-wrapper`.

#![forbid(unsafe_code)]
#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "a command-line tool: the terminal is its output"
)]

use std::path::Path;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use nova_build_ops::BuildConfig;
use nova_cli::tasks::{self, Result};

mod api_docs;
mod ci;
mod quality;
mod wrapper_regression;

#[derive(Debug, Parser)]
#[command(name = "xtask", about = "Nova's build tasks, run on this repository.")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    Ci(ci::CiArgs),
    /// Build the API reference the site publishes, and print the folder it is in.
    ApiDocs,
    TestWrapper(wrapper_regression::TestWrapperArgs),
    /// Check the source rules: plugin package layout, and no Rust, C, C++ or Objective-C
    /// file over 1000 lines unless its crate's quality.toml allows it with a reason.
    Quality,
    #[command(flatten)]
    Task(tasks::Command),
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or("xtask must be a direct child of the repository root")?
        .to_path_buf();
    match Cli::parse().command {
        Command::Ci(args) => return ci::run(&root, &args),
        Command::ApiDocs => return api_docs::run(&root),
        Command::TestWrapper(args) => wrapper_regression::run(&config(&root)?, &args)?,
        Command::Quality => quality::run(&ci::workspace::Workspace::load(&root)?)?,
        Command::Task(command) => tasks::run(&config(&root)?, command)?,
    }
    Ok(ExitCode::SUCCESS)
}

/// The build configuration of this repository, at `root`.
fn config(root: &Path) -> Result<BuildConfig> {
    tasks::config(
        root.to_path_buf(),
        root.join("vendor").join("clap_wrapper_builder"),
    )
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    /// Every command has a summary and every flag a description, at every level.
    fn assert_documented(command: &clap::Command, path: &str) {
        for argument in command.get_arguments() {
            assert!(
                argument.is_hide_set() || argument.get_help().is_some(),
                "`{path}`: --{} has no help text",
                argument.get_id()
            );
        }
        for subcommand in command.get_subcommands() {
            let path = format!("{path} {}", subcommand.get_name());
            let about = subcommand.get_about().map(ToString::to_string);
            assert!(
                about.as_deref().is_some_and(|about| !about.is_empty()),
                "`{path}` has no summary"
            );
            assert_documented(subcommand, &path);
        }
    }

    #[test]
    fn every_command_and_flag_has_help() {
        Cli::command().debug_assert();
        assert_documented(&Cli::command(), "xtask");
    }

    #[test]
    fn a_command_summary_is_its_own_not_a_shared_flag_s() {
        let cli = Cli::command();
        let about = |name: &str| {
            cli.find_subcommand(name)
                .and_then(|command| command.get_about())
                .map(ToString::to_string)
                .unwrap_or_default()
        };
        assert_eq!(
            about("build"),
            "Build plugin bundles (debug unless --release)"
        );
        assert_eq!(
            about("install"),
            "Build, then install the bundles where DAWs find them"
        );
        assert_eq!(
            about("uninstall"),
            "Remove installed bundles from where DAWs find them"
        );
        assert_eq!(about("launch"), "Build the standalone app and run it");
        assert_eq!(
            about("clean"),
            "Remove Nova's build outputs from the Cargo target folder"
        );
    }
}
