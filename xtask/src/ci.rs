//! `cargo xtask ci`: CI's formatting, lint, test, docs and UI checks, as named steps.
//!
//! The CI workflow calls these steps (`cargo xtask ci --only <step>`), so a local run and
//! a CI run execute the same commands, and package lists come from the workspace
//! ([`Workspace`]) instead of being written out twice. The workflow's other jobs (the
//! dependency audit, Miri, the concurrency models, plugin validation, the browser tests)
//! are not steps here.
//!
//! Each step prints `ok` or `FAIL`; a failed step also prints the lines of its output
//! that say what failed, and every step's full output is kept in `ci/<step>.log` in the
//! cargo target folder.

use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;

use clap::Args;
use nova_cli::tasks::Result;

#[cfg(test)]
mod documents;
mod runner;
mod steps;
pub(crate) mod workspace;

use runner::{Outcome, StepRun};
use steps::STEPS;
use workspace::Workspace;

/// Run the checks CI runs: formatting, lints, tests, docs and the UI packages.
#[derive(Debug, Args)]
pub(crate) struct CiArgs {
    /// Run only these steps (comma-separated; `--list` names them). One that skips itself
    /// counts as failed.
    #[arg(long, value_delimiter = ',', conflicts_with = "skip")]
    only: Vec<String>,
    /// Leave these steps out (comma-separated).
    #[arg(long, value_delimiter = ',')]
    skip: Vec<String>,
    /// Leave integration-test binaries out of the `tests` step, by target name
    /// (comma-separated). A name leaves out every test target called that.
    #[arg(long, value_delimiter = ',', value_name = "TEST")]
    exclude_test: Vec<String>,
    /// Show each command's output as it runs instead of only on failure.
    #[arg(long)]
    verbose: bool,
    /// Print the steps and exit.
    #[arg(long)]
    list: bool,
}

pub(crate) fn run(root: &Path, args: &CiArgs) -> Result<ExitCode> {
    if args.list {
        for step in STEPS {
            println!("{:<16} {}", step.name, step.about);
        }
        return Ok(ExitCode::SUCCESS);
    }
    for name in args.only.iter().chain(&args.skip) {
        if !STEPS.iter().any(|step| step.name == name) {
            return Err(format!("no step named `{name}` (see `cargo xtask ci --list`)").into());
        }
    }

    let workspace = Workspace::load(root)?;
    workspace.check_excluded_tests(&args.exclude_test)?;
    let log_dir = nova_build_ops::cargo_target_dir(root).join("ci");
    std::fs::create_dir_all(&log_dir)?;

    let mut failed = Vec::new();
    for step in STEPS {
        let selected = if args.only.is_empty() {
            !args.skip.iter().any(|name| name == step.name)
        } else {
            args.only.iter().any(|name| name == step.name)
        };
        if !selected {
            continue;
        }
        let started = Instant::now();
        let mut run = StepRun::new(
            &workspace,
            &args.exclude_test,
            &log_dir.join(format!("{}.log", step.name)),
            args.verbose,
        )?;
        let outcome = (step.run)(&mut run);
        let seconds = started.elapsed().as_secs_f32();
        match outcome {
            Outcome::Passed => println!("ok    {} ({seconds:.1}s)", step.name),
            Outcome::Skipped(reason) => {
                println!("skip  {} ({reason})", step.name);
                // A step asked for by name was expected to run.
                if !args.only.is_empty() {
                    failed.push(step.name);
                }
            }
            Outcome::Failed(lines) => {
                println!("FAIL  {} ({seconds:.1}s)", step.name);
                for line in lines {
                    println!("      {line}");
                }
                println!("      full output: {}", run.log_path().display());
                failed.push(step.name);
            }
        }
    }

    if failed.is_empty() {
        return Ok(ExitCode::SUCCESS);
    }
    println!("failed: {}", failed.join(", "));
    Ok(ExitCode::FAILURE)
}
