//! The error every operation in this crate fails with.
//!
//! [`OpsError`] keeps the underlying failure, and the failures a caller needs to tell apart
//! carry an [`ErrorKind`]. [`OpsError::kinds`] reads the kinds back through wrapped sources
//! and every failed task, so a caller never has to match on message text.

use std::error::Error;
use std::fmt;
use std::io;

use nova_workflow::PlanError;

use crate::process::CommandError;

/// What went wrong, independent of how the message is worded.
///
/// Exhaustive on purpose: the `nova` CLI gives every kind a stable error code, and a new
/// kind should stop its build until it has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    /// `plugin.toml` is missing, misplaced, or fails to parse or validate.
    Manifest,
    /// A build step failed: the GUI, the Rust library, or configuring or building a
    /// clap-wrapper format.
    Build,
    /// A program an operation runs isn't installed (or isn't on `PATH`).
    ToolMissing,
}

/// Why an operation failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum OpsError {
    /// The operation's own account of what failed and what to do.
    Message(String),
    /// `source`, marked with the kind of failure it is. Displays exactly as `source`, so
    /// typing a failure never changes its wording.
    Kind {
        /// What kind of failure it is.
        kind: ErrorKind,
        /// The failure itself.
        source: Box<OpsError>,
    },
    /// Reading or writing a file failed.
    Io(io::Error),
    /// A program didn't start, failed or timed out.
    Command(CommandError),
    /// `cargo metadata` failed.
    CargoMetadata(cargo_metadata::Error),
    /// A JSON document (a report, a tool's output) didn't parse or serialize.
    Json(serde_json::Error),
    /// `Cargo.toml` or `plugin.toml` couldn't be read. A problem with what `plugin.toml`
    /// says is a [`Kind`](Self::Kind) of [`ErrorKind::Manifest`] instead.
    Manifest(nova_manifest::Error),
    /// Generating the parameter bindings failed.
    Codegen(nova_codegen::Error),
    /// A task plan didn't finish: a dependency cycle, or the tasks that failed.
    Plan(PlanError<OpsError>),
}

impl OpsError {
    /// A failure described in words.
    pub fn message(message: impl Into<String>) -> Self {
        Self::Message(message.into())
    }

    /// A failure of `kind`, described in words.
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self::wrap(kind, Self::message(message))
    }

    /// Marks `source` with `kind`; the message stays `source`'s.
    pub fn wrap(kind: ErrorKind, source: impl Into<OpsError>) -> Self {
        Self::Kind {
            kind,
            source: Box::new(source.into()),
        }
    }

    /// Every kind in this error: its own, its sources', and each failed task's of a
    /// plan, outermost first. Empty for an error nothing typed (an io error, a
    /// cargo-metadata failure, a validator that failed).
    pub fn kinds(&self) -> Vec<ErrorKind> {
        let mut kinds = Vec::new();
        self.collect_kinds(&mut kinds);
        kinds
    }

    fn collect_kinds(&self, kinds: &mut Vec<ErrorKind>) {
        match self {
            Self::Kind { kind, source } => {
                kinds.push(*kind);
                source.collect_kinds(kinds);
            }
            Self::Command(error) if error.is_not_found() => kinds.push(ErrorKind::ToolMissing),
            Self::Plan(plan) => {
                for failure in plan.failures() {
                    failure.error.collect_kinds(kinds);
                }
            }
            Self::Message(_)
            | Self::Io(_)
            | Self::Command(_)
            | Self::CargoMetadata(_)
            | Self::Json(_)
            | Self::Manifest(_)
            | Self::Codegen(_) => {}
        }
    }
}

impl fmt::Display for OpsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Message(message) => formatter.write_str(message),
            Self::Kind { source, .. } => fmt::Display::fmt(source, formatter),
            Self::Io(error) => fmt::Display::fmt(error, formatter),
            Self::Command(error) => fmt::Display::fmt(error, formatter),
            Self::CargoMetadata(error) => fmt::Display::fmt(error, formatter),
            Self::Json(error) => fmt::Display::fmt(error, formatter),
            Self::Manifest(error) => fmt::Display::fmt(error, formatter),
            Self::Codegen(error) => fmt::Display::fmt(error, formatter),
            Self::Plan(error) => fmt::Display::fmt(error, formatter),
        }
    }
}

impl Error for OpsError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Message(_) => None,
            Self::Kind { source, .. } => Some(&**source),
            Self::Io(error) => Some(error),
            Self::Command(error) => Some(error),
            Self::CargoMetadata(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::Manifest(error) => Some(error),
            Self::Codegen(error) => Some(error),
            Self::Plan(error) => Some(error),
        }
    }
}

impl From<String> for OpsError {
    fn from(message: String) -> Self {
        Self::Message(message)
    }
}

impl From<&str> for OpsError {
    fn from(message: &str) -> Self {
        Self::Message(message.to_string())
    }
}

impl From<io::Error> for OpsError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<CommandError> for OpsError {
    fn from(error: CommandError) -> Self {
        Self::Command(error)
    }
}

impl From<cargo_metadata::Error> for OpsError {
    fn from(error: cargo_metadata::Error) -> Self {
        Self::CargoMetadata(error)
    }
}

impl From<serde_json::Error> for OpsError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

impl From<nova_manifest::Error> for OpsError {
    fn from(error: nova_manifest::Error) -> Self {
        Self::Manifest(error)
    }
}

impl From<nova_codegen::Error> for OpsError {
    fn from(error: nova_codegen::Error) -> Self {
        Self::Codegen(error)
    }
}

impl From<PlanError<OpsError>> for OpsError {
    fn from(error: PlanError<OpsError>) -> Self {
        Self::Plan(error)
    }
}

/// A manifest-reading failure, as [`ErrorKind::Manifest`] with its message kept.
pub(crate) fn manifest(error: impl fmt::Display) -> OpsError {
    OpsError::new(ErrorKind::Manifest, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_workflow::{FailurePolicy, TaskGraph, TaskId, TaskOutcome, execute_plan};

    #[test]
    fn wrapping_keeps_the_message_and_adds_the_kind() {
        let error = OpsError::wrap(
            ErrorKind::Build,
            "command failed with status 1: cargo build",
        );
        assert_eq!(
            error.to_string(),
            "command failed with status 1: cargo build"
        );
        assert_eq!(error.kinds(), [ErrorKind::Build]);
    }

    #[test]
    fn kinds_are_read_through_sources_outermost_first() {
        let inner = OpsError::new(ErrorKind::ToolMissing, "anything at all");
        let outer = OpsError::wrap(ErrorKind::Build, inner);
        assert_eq!(outer.kinds(), [ErrorKind::Build, ErrorKind::ToolMissing]);
    }

    #[test]
    fn a_program_that_is_not_installed_is_tool_missing_and_one_that_fails_is_not() {
        use std::process::Command;
        let missing: OpsError =
            crate::process::run(&mut Command::new("nova-test-no-such-program-4b1d"))
                .unwrap_err()
                .into();
        assert_eq!(missing.kinds(), [ErrorKind::ToolMissing]);

        let mut failing = Command::new(if cfg!(windows) { "cmd" } else { "false" });
        if cfg!(windows) {
            failing.args(["/C", "exit 1"]);
        }
        let failed: OpsError = crate::process::run(&mut failing).unwrap_err().into();
        assert!(failed.kinds().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_program_that_is_there_but_cannot_start_is_not_tool_missing() {
        use std::process::Command;
        // A directory exists and can't be executed.
        let denied: OpsError = crate::process::run(&mut Command::new(std::env::temp_dir()))
            .unwrap_err()
            .into();
        assert!(denied.kinds().is_empty(), "{denied}");
    }

    #[test]
    fn untyped_errors_have_no_kind_whatever_they_say() {
        for message in [
            "plugin.toml: expected a table",
            "pkg:build-gui: failed",
            "command not found: `pnpm`",
        ] {
            assert!(OpsError::from(message).kinds().is_empty(), "{message}");
        }
    }

    #[test]
    fn the_source_chain_reaches_the_underlying_error() {
        let error = OpsError::wrap(
            ErrorKind::Build,
            io::Error::new(io::ErrorKind::NotFound, "dist"),
        );
        let wrapped = error.source().expect("the wrapped error");
        let io = wrapped.source().expect("the io error");
        assert!(io.downcast_ref::<io::Error>().is_some());
    }

    #[test]
    fn kinds_are_read_from_every_failed_task_of_a_plan() {
        #[derive(Debug, Clone, Copy)]
        enum Task {
            Gui,
            Validate,
            Install,
        }
        let mut graph = TaskGraph::new();
        graph.task(TaskId::new("p:a"), Task::Gui);
        graph.task(TaskId::new("p:b"), Task::Validate);
        graph.task(TaskId::new("p:c"), Task::Install);
        let error: OpsError = execute_plan(
            graph,
            false,
            FailurePolicy::Continue,
            |task| format!("{task:?}"),
            |task| -> crate::Result<TaskOutcome> {
                Err(match task {
                    Task::Gui => OpsError::new(ErrorKind::Build, "gui"),
                    Task::Validate => "untyped".into(),
                    Task::Install => manifest("bad manifest"),
                })
            },
        )
        .unwrap_err()
        .into();
        assert_eq!(error.kinds(), [ErrorKind::Build, ErrorKind::Manifest]);
    }
}
