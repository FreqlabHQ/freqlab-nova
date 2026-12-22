//! Running a tool for a `nova` command, with its failure as a [`CliError`].

use std::process::Command;

use nova_build_ops::process::{CommandError, Run};

use crate::errors::{CliError, CliResult, ErrorCode};

/// Runs a tool to the end. `stdout_to_stderr` keeps stdout for `--json`'s one document.
/// A tool that isn't installed is `tool_missing`; one that fails is `code`.
///
/// # Errors
///
/// [`ErrorCode::ToolMissing`] when the program isn't found; `code` when it can't be
/// started, exits unsuccessfully or times out; [`ErrorCode::Internal`] when its output
/// can't be read.
pub fn run_tool(
    command: &mut Command,
    label: &str,
    code: ErrorCode,
    stdout_to_stderr: bool,
) -> CliResult<()> {
    Run::new(command)
        .quiet()
        .stdout_to_stderr(stdout_to_stderr)
        .status()
        .map_err(|error| cli_error(error, label, code))
}

/// Runs a check, echoing its output to stderr, and on failure returns `code` with the
/// diagnostics an agent needs (compiler errors, failing tests, an allocation report) in
/// `error.details` instead of only "failed".
///
/// # Errors
///
/// As [`run_tool`], except that a failure whose output has an allocation report is
/// [`ErrorCode::RtAllocation`], and a [`ErrorCode::TestFailed`] check that didn't
/// compile is [`ErrorCode::BuildFailed`].
pub fn run_checked(command: &mut Command, label: &str, code: ErrorCode) -> CliResult<()> {
    let error = match Run::new(command).quiet().lines() {
        Ok(_) => return Ok(()),
        Err(error) => error,
    };
    let lines = match &error {
        CommandError::Failed { lines, .. } => lines.as_slice(),
        _ => &[],
    };
    let details = crate::diagnostics::extract(lines);
    let code = if details
        .iter()
        .any(|line| line.starts_with("nova_alloc_check:"))
    {
        ErrorCode::RtAllocation
    } else if code == ErrorCode::TestFailed && did_not_compile(lines) {
        // It didn't compile, so no test ran.
        ErrorCode::BuildFailed
    } else {
        code
    };
    let mut error = cli_error(error, label, code);
    if let Some(first) = details.first() {
        error.message.push_str(&format!(": {first}"));
    }
    error.details = details;
    Err(error)
}

fn cli_error(error: CommandError, label: &str, code: ErrorCode) -> CliError {
    let not_found = error.is_not_found();
    match error {
        CommandError::NotStarted { source, .. } if not_found => {
            CliError::new(ErrorCode::ToolMissing, format!("{label}: {source}"))
        }
        // Installed, but it couldn't be started (no execute permission, a bad binary).
        CommandError::NotStarted { source, .. } => {
            CliError::new(code, format!("{label} could not be started: {source}"))
        }
        CommandError::Io { source, .. } => {
            CliError::new(ErrorCode::Internal, format!("{label}: {source}"))
        }
        CommandError::Failed { status, .. } => {
            CliError::new(code, format!("{label} failed ({status})"))
        }
        CommandError::TimedOut { after, .. } => CliError::new(
            code,
            format!("{label} timed out after {} seconds", after.as_secs()),
        ),
    }
}

/// Cargo's own words for a build that failed, as opposed to a test whose output happens to
/// start a line with "error:".
fn did_not_compile(lines: &[String]) -> bool {
    lines.iter().any(|line| {
        let line = line.trim_start();
        line.starts_with("error[E") || line.starts_with("error: could not compile")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_test_printing_error_is_still_a_test_failure() {
        let lines = |text: &str| text.lines().map(String::from).collect::<Vec<_>>();
        assert!(!did_not_compile(&lines(
            "thread 'x' panicked at src/lib.rs:3:5:\nerror: the gain was NaN\ntest x ... FAILED"
        )));
        assert!(did_not_compile(&lines(
            "error[E0308]: mismatched types\nerror: could not compile `x` (lib test)"
        )));
    }

    #[cfg(unix)]
    #[test]
    fn a_tool_that_is_there_but_cannot_start_is_not_reported_missing() {
        // A directory exists and can't be executed: the spawn fails with permission denied.
        let error = run_tool(
            &mut Command::new(std::env::temp_dir()),
            "probe",
            ErrorCode::BuildFailed,
            false,
        )
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::BuildFailed);
        assert!(
            error.message.starts_with("probe could not be started: "),
            "{}",
            error.message
        );
    }

    #[test]
    fn a_missing_tool_and_a_failing_one_have_their_own_codes() {
        let missing = run_tool(
            &mut Command::new("nova-test-no-such-program-4b1d"),
            "probe",
            ErrorCode::BuildFailed,
            false,
        )
        .unwrap_err();
        assert_eq!(missing.code, ErrorCode::ToolMissing);
        assert!(
            missing.message.starts_with("probe: "),
            "{}",
            missing.message
        );

        let mut failing = Command::new(if cfg!(windows) { "cmd" } else { "false" });
        if cfg!(windows) {
            failing.args(["/C", "exit 1"]);
        }
        let failed = run_checked(&mut failing, "probe", ErrorCode::TestFailed).unwrap_err();
        assert_eq!(failed.code, ErrorCode::TestFailed);
        assert!(
            failed.message.starts_with("probe failed ("),
            "{}",
            failed.message
        );
    }
}
