//! Runs a step's commands, keeps their output in the step's log, and picks the lines
//! that say what failed.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

use nova_cli::tasks::Result;

use super::workspace::Workspace;

/// How many lines of a failed command's output a step prints.
const MAX_FAILURE_LINES: usize = 40;

pub(crate) enum Outcome {
    Passed,
    Skipped(&'static str),
    /// The lines to print under `FAIL`.
    Failed(Vec<String>),
}

/// Why a step stopped early. A step returns `Ok(())` when every command passed.
pub(crate) enum Stop {
    Skipped(&'static str),
    Failed(Vec<String>),
}

pub(crate) type StepResult = std::result::Result<(), Stop>;

impl From<StepResult> for Outcome {
    fn from(result: StepResult) -> Self {
        match result {
            Ok(()) => Self::Passed,
            Err(Stop::Skipped(reason)) => Self::Skipped(reason),
            Err(Stop::Failed(lines)) => Self::Failed(lines),
        }
    }
}

impl From<std::io::Error> for Stop {
    fn from(error: std::io::Error) -> Self {
        Self::Failed(vec![error.to_string()])
    }
}

pub(crate) struct StepRun<'a> {
    pub(crate) workspace: &'a Workspace,
    pub(crate) excluded_tests: &'a [String],
    log: File,
    log_path: PathBuf,
    verbose: bool,
}

impl<'a> StepRun<'a> {
    pub(crate) fn new(
        workspace: &'a Workspace,
        excluded_tests: &'a [String],
        log_path: &Path,
        verbose: bool,
    ) -> Result<Self> {
        Ok(Self {
            workspace,
            excluded_tests,
            log: File::create(log_path)?,
            log_path: log_path.to_path_buf(),
            verbose,
        })
    }

    pub(crate) fn log_path(&self) -> &Path {
        &self.log_path
    }

    pub(crate) fn cargo<S: AsRef<str>>(&mut self, args: &[S]) -> StepResult {
        self.command("cargo", args, &[])
    }

    /// Runs `program` in the workspace root and fails the step unless it succeeds.
    pub(crate) fn command<S: AsRef<str>>(
        &mut self,
        program: &str,
        args: &[S],
        env: &[(&str, &str)],
    ) -> StepResult {
        self.output(program, args, env).map(drop)
    }

    /// Like [`StepRun::command`], and returns what the command printed.
    pub(crate) fn output<S: AsRef<str>>(
        &mut self,
        program: &str,
        args: &[S],
        env: &[(&str, &str)],
    ) -> std::result::Result<String, Stop> {
        let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
        let line = format!("$ {program} {}", args.join(" "));
        writeln!(self.log, "{line}")?;
        if self.verbose {
            println!("{line}");
        }

        let mut command = Command::new(program);
        command
            .args(&args)
            .envs(env.iter().copied())
            .current_dir(&self.workspace.root);
        let (status, output) = run_logged(command, &mut self.log, self.verbose)
            .map_err(|error| Stop::Failed(vec![format!("{line}: {error}")]))?;
        if status.success() {
            return Ok(output);
        }
        let mut lines = vec![format!("{line} ({status})")];
        lines.extend(failure_lines(&output));
        Err(Stop::Failed(lines))
    }
}

/// Runs `command` to the end, copying what it prints to `log` (and to the terminal when
/// `verbose`) a line at a time, so a command that hangs has still shown how far it got.
/// Returns the output as text; bytes that aren't UTF-8 are replaced.
fn run_logged(
    mut command: Command,
    log: &mut impl Write,
    verbose: bool,
) -> io::Result<(ExitStatus, String)> {
    // One pipe for both streams keeps their lines in the order they were written.
    let (reader, writer) = io::pipe()?;
    command
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer);
    let mut child = command.spawn()?;
    // The command holds this process's copies of the pipe's write end; the read below
    // ends only once every copy is closed.
    drop(command);

    let mut reader = BufReader::new(reader);
    let mut output = Vec::new();
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? > 0 {
        log.write_all(&line)?;
        if verbose {
            let mut terminal = io::stdout().lock();
            terminal.write_all(&line)?;
            terminal.flush()?;
        }
        output.append(&mut line);
    }
    let status = child.wait()?;
    Ok((status, String::from_utf8_lossy(&output).into_owned()))
}

/// The lines of a failed command's output that name a failure, or the end of the output
/// when none does.
fn failure_lines(output: &str) -> Vec<String> {
    const MARKERS: [&str; 8] = [
        "error",
        "Error",
        "warning:",
        "FAILED",
        "panicked at",
        "Diff in",
        "[warn]",
        "✖",
    ];
    let lines: Vec<&str> = output.lines().collect();
    let mut picked: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| MARKERS.iter().any(|marker| line.contains(marker)))
        .collect();
    if picked.is_empty() {
        picked = lines[lines.len().saturating_sub(MAX_FAILURE_LINES)..].to_vec();
    }
    let dropped = picked.len().saturating_sub(MAX_FAILURE_LINES);
    let mut picked: Vec<String> = picked
        .into_iter()
        .take(MAX_FAILURE_LINES)
        .map(|line| line.trim_end().to_string())
        .collect();
    if dropped > 0 {
        picked.push(format!("... and {dropped} more"));
    }
    picked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn output_that_is_not_utf8_is_logged_as_written_and_returned_as_text() {
        let mut command = Command::new("printf");
        command.arg("one\\n\\377two\\n");
        let mut log = Vec::new();
        let (status, output) = run_logged(command, &mut log, false).unwrap();
        assert!(status.success());
        assert_eq!(log, b"one\n\xfftwo\n");
        assert_eq!(output, "one\n\u{fffd}two\n");
    }

    #[cfg(unix)]
    #[test]
    fn both_streams_are_kept_in_the_order_they_were_written() {
        let mut command = Command::new("sh");
        command.args(["-c", "echo out; echo err >&2; echo again; exit 3"]);
        let mut log = Vec::new();
        let (status, output) = run_logged(command, &mut log, false).unwrap();
        assert_eq!(status.code(), Some(3));
        assert_eq!(output, "out\nerr\nagain\n");
    }

    #[test]
    fn failure_lines_keep_the_lines_that_name_a_failure() {
        let output = "   Compiling a\nerror[E0432]: unresolved import\n  --> src/lib.rs\ntest x ... FAILED\n";
        assert_eq!(
            failure_lines(output),
            ["error[E0432]: unresolved import", "test x ... FAILED"]
        );
    }

    #[test]
    fn failure_lines_fall_back_to_the_end_of_the_output() {
        let output: String = (0..100).map(|n| format!("line {n}\n")).collect();
        let lines = failure_lines(&output);
        assert_eq!(lines.len(), MAX_FAILURE_LINES);
        assert_eq!(lines.last().map(String::as_str), Some("line 99"));
    }

    #[test]
    fn failure_lines_are_capped() {
        let output: String = (0..100).map(|n| format!("error {n}\n")).collect();
        let lines = failure_lines(&output);
        assert_eq!(lines.len(), MAX_FAILURE_LINES + 1);
        assert_eq!(lines.last().map(String::as_str), Some("... and 60 more"));
    }
}
