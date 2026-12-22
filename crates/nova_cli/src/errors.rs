//! Stable error codes. Scripts and agents match on `code` (and the process exit status),
//! never on the message. Codes are only ever added; an existing code keeps its name and
//! exit status for good (`nova errors --json` lists them).

use serde::Serialize;

/// Why a command failed: a stable name (`code` in `--json` output) and exit status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Bad arguments.
    Usage,
    /// The Nova checkout (templates, crates, clap-wrapper) wasn't found. Set `NOVA_HOME`.
    NovaHomeNotFound,
    /// No Nova project (a Cargo workspace with a `plugin.toml`) here or above.
    ProjectNotFound,
    /// `plugin.toml` failed to parse or validate.
    ManifestInvalid,
    /// `nova new` would overwrite something.
    TargetExists,
    /// A required tool (pnpm, cargo, cmake, a validator) isn't installed.
    ToolMissing,
    /// A build step (cargo, CMake, vite, wasm) failed.
    BuildFailed,
    /// A format validator failed.
    ValidationFailed,
    /// Installing or uninstalling a bundle failed.
    InstallFailed,
    /// Generating params.lock or the editor bindings failed.
    CodegenFailed,
    /// A recording file isn't a Nova recording.
    RecordingInvalid,
    /// `nova render` couldn't load, run or write the plugin's output.
    RenderFailed,
    /// Recording from a running plugin timed out (no debug build of the plugin running).
    RecordTimeout,
    /// The plugin's tests failed (`nova check`); `error.details` has the failures.
    TestFailed,
    /// The editor's TypeScript doesn't typecheck; `error.details` has the errors.
    TypecheckFailed,
    /// `Dsp::process` allocated (the debug allocation checker caught it); `error.details`
    /// has the report and backtrace.
    RtAllocation,
    /// The command exists but this part of it isn't implemented.
    NotImplemented,
    /// `nova export ableton` without a Live-saved template; the message says how to save one.
    TemplateMissing,
    /// An export template isn't a Live-saved file, or lacks what the exporter substitutes.
    TemplateInvalid,
    /// A file operation failed.
    Io,
    /// A bug in `nova`, or an error it has no better code for.
    Internal,
}

impl ErrorCode {
    /// Every code, in the order `nova errors` lists them.
    pub const ALL: &[ErrorCode] = &[
        Self::Usage,
        Self::NovaHomeNotFound,
        Self::ProjectNotFound,
        Self::ManifestInvalid,
        Self::TargetExists,
        Self::ToolMissing,
        Self::BuildFailed,
        Self::ValidationFailed,
        Self::InstallFailed,
        Self::CodegenFailed,
        Self::RecordingInvalid,
        Self::RenderFailed,
        Self::RecordTimeout,
        Self::TestFailed,
        Self::TypecheckFailed,
        Self::RtAllocation,
        Self::NotImplemented,
        Self::TemplateMissing,
        Self::TemplateInvalid,
        Self::Io,
        Self::Internal,
    ];

    /// The stable name: `code` in `--json` output.
    pub fn name(self) -> &'static str {
        match self {
            Self::Usage => "usage",
            Self::NovaHomeNotFound => "nova_home_not_found",
            Self::ProjectNotFound => "project_not_found",
            Self::ManifestInvalid => "manifest_invalid",
            Self::TargetExists => "target_exists",
            Self::ToolMissing => "tool_missing",
            Self::BuildFailed => "build_failed",
            Self::ValidationFailed => "validation_failed",
            Self::InstallFailed => "install_failed",
            Self::CodegenFailed => "codegen_failed",
            Self::RecordingInvalid => "recording_invalid",
            Self::RenderFailed => "render_failed",
            Self::RecordTimeout => "record_timeout",
            Self::TestFailed => "test_failed",
            Self::TypecheckFailed => "typecheck_failed",
            Self::RtAllocation => "rt_allocation",
            Self::NotImplemented => "not_implemented",
            Self::TemplateMissing => "template_missing",
            Self::TemplateInvalid => "template_invalid",
            Self::Io => "io",
            Self::Internal => "internal",
        }
    }

    /// The process exit status. 0 is success; 1 is never used, so a crash is distinct.
    pub fn exit_status(self) -> i32 {
        match self {
            Self::Usage => 2,
            Self::NovaHomeNotFound => 3,
            Self::ProjectNotFound => 4,
            Self::ManifestInvalid => 5,
            Self::TargetExists => 6,
            Self::ToolMissing => 7,
            Self::BuildFailed => 10,
            Self::ValidationFailed => 11,
            Self::InstallFailed => 12,
            Self::CodegenFailed => 13,
            Self::RecordingInvalid => 14,
            Self::RenderFailed => 15,
            Self::RecordTimeout => 16,
            Self::TestFailed => 17,
            Self::TypecheckFailed => 18,
            Self::RtAllocation => 19,
            Self::NotImplemented => 20,
            Self::TemplateMissing => 21,
            Self::TemplateInvalid => 22,
            Self::Io => 30,
            Self::Internal => 70,
        }
    }

    /// The code [`name`](Self::name) returns `name` for; `None` for an unknown name.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|code| code.name() == name)
    }

    /// A one-line description, as `nova errors` prints it.
    pub fn summary(self) -> &'static str {
        match self {
            Self::Usage => "bad arguments",
            Self::NovaHomeNotFound => "the Nova checkout was not found; set NOVA_HOME",
            Self::ProjectNotFound => "no Nova project here or above (or at --project)",
            Self::ManifestInvalid => "plugin.toml is invalid",
            Self::TargetExists => "the target directory exists and is not empty",
            Self::ToolMissing => "a required tool is not installed",
            Self::BuildFailed => "the build failed",
            Self::ValidationFailed => "a validator failed",
            Self::InstallFailed => "installing the plugin failed",
            Self::CodegenFailed => "code generation failed",
            Self::RecordingInvalid => "not a Nova recording",
            Self::RenderFailed => "offline rendering failed",
            Self::RecordTimeout => "no running debug build answered the record request",
            Self::TestFailed => "the plugin's tests failed",
            Self::TypecheckFailed => "the editor doesn't typecheck",
            Self::RtAllocation => "Dsp::process allocated on the audio thread",
            Self::NotImplemented => "not implemented",
            Self::TemplateMissing => "an exporter needs a template the project doesn't have",
            Self::TemplateInvalid => "an export template isn't usable",
            Self::Io => "a file operation failed",
            Self::Internal => "an internal error",
        }
    }
}

/// A failed command: a stable code and a human message.
#[derive(Debug)]
pub struct CliError {
    /// What kind of failure, for scripts and the exit status.
    pub code: ErrorCode,
    /// What went wrong, for a person to read.
    pub message: String,
    /// The diagnostics behind the failure (compiler errors, failing tests, the
    /// allocation report), most relevant first. Empty when the message says it all.
    pub details: Vec<String>,
    /// What the command found before failing (`doctor`'s checks), printed as the
    /// document's `result` next to `error`.
    pub result: Option<serde_json::Value>,
}

impl CliError {
    /// An error with no details or result.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: Vec::new(),
            result: None,
        }
    }

    /// Keeps the command's data in the error document.
    pub fn with_result(mut self, result: serde_json::Value) -> Self {
        self.result = Some(result);
        self
    }
}

impl From<std::io::Error> for CliError {
    fn from(error: std::io::Error) -> Self {
        Self::new(ErrorCode::Io, error.to_string())
    }
}

/// The result of a `nova` command.
pub type CliResult<T> = Result<T, CliError>;

/// Maps a build-operation error to a code from the kinds `nova_build_ops` typed it with
/// ([`OpsError::kinds`](nova_build_ops::OpsError::kinds)), never from its message. A
/// manifest problem is reported as such whichever command hit it; then a failed build step
/// (of validate or install); then a missing program. An error carrying none of those kinds
/// gets the command's `fallback`: that is how untyped errors (io and cargo-metadata
/// errors, a validator's failure) are coded.
pub fn classify(fallback: ErrorCode, error: impl Into<nova_build_ops::OpsError>) -> CliError {
    let error = error.into();
    let code = error
        .kinds()
        .into_iter()
        .map(kind_code)
        .min_by_key(|(rank, _)| *rank)
        .map_or(fallback, |(_, code)| code);
    CliError::new(code, error.to_string())
}

/// The code for a kind, with its precedence when an error carries several (lowest wins).
fn kind_code(kind: nova_build_ops::ErrorKind) -> (u8, ErrorCode) {
    use nova_build_ops::ErrorKind;
    match kind {
        ErrorKind::Manifest => (0, ErrorCode::ManifestInvalid),
        ErrorKind::Build => (1, ErrorCode::BuildFailed),
        ErrorKind::ToolMissing => (2, ErrorCode::ToolMissing),
    }
}

#[cfg(test)]
mod tests {
    mod classify {
        use super::super::{ErrorCode, classify};
        use nova_build_ops::{ErrorKind, OpsError};

        fn typed(kind: ErrorKind, message: &str) -> OpsError {
            OpsError::new(kind, message)
        }

        #[test]
        fn each_kind_produces_its_code() {
            for (kind, code) in [
                (ErrorKind::Manifest, ErrorCode::ManifestInvalid),
                (ErrorKind::Build, ErrorCode::BuildFailed),
                (ErrorKind::ToolMissing, ErrorCode::ToolMissing),
            ] {
                for fallback in [ErrorCode::ValidationFailed, ErrorCode::ProjectNotFound] {
                    let error = classify(fallback, typed(kind, "it went wrong"));
                    assert_eq!(error.code, code, "{kind:?}");
                    assert_eq!(error.message, "it went wrong");
                }
            }
        }

        #[test]
        fn the_message_cannot_change_the_code() {
            // Untyped errors get the command's fallback code, whatever the text says.
            for message in [
                "plugin.toml: expected a table",
                "nova_gain:build-gui: command failed with status 1",
                "nova_gain:configure-wrapper-plugins: cmake failed",
                "command not found: `pnpm`. Install it or add it to PATH",
                "cmake not found in PATH",
            ] {
                let error = classify(ErrorCode::RenderFailed, message.to_string());
                assert_eq!(error.code, ErrorCode::RenderFailed, "{message}");
                assert_eq!(error.message, message);
            }
            // And typed errors keep their code under any wording.
            for message in [
                "",
                "plugin.toml",
                "command not found: `pnpm`",
                "x:build-gui",
            ] {
                let error = classify(ErrorCode::Io, typed(ErrorKind::Build, message));
                assert_eq!(error.code, ErrorCode::BuildFailed, "{message:?}");
            }
        }

        #[test]
        fn manifest_beats_build_beats_tool_missing() {
            let tool = typed(ErrorKind::ToolMissing, "pnpm missing");
            let build_over_tool = OpsError::wrap(ErrorKind::Build, tool);
            assert_eq!(
                classify(ErrorCode::InstallFailed, build_over_tool).code,
                ErrorCode::BuildFailed
            );
            let manifest = typed(ErrorKind::Manifest, "bad");
            let build_over_manifest = OpsError::wrap(ErrorKind::Build, manifest);
            assert_eq!(
                classify(ErrorCode::InstallFailed, build_over_manifest).code,
                ErrorCode::ManifestInvalid
            );
        }

        #[test]
        fn kinds_inside_a_failed_plan_produce_the_code() {
            use nova_workflow::{FailurePolicy, TaskGraph, TaskId, TaskOutcome, execute_plan};
            let mut graph = TaskGraph::new();
            graph.task(TaskId::new("nova_gain:validate-clap"), false);
            graph.task(TaskId::new("nova_gain:anything"), true);
            let error = execute_plan(
                graph,
                false,
                FailurePolicy::Continue,
                |_| String::new(),
                |build| -> nova_build_ops::Result<TaskOutcome> {
                    Err(if *build {
                        typed(ErrorKind::Build, "failed")
                    } else {
                        "validator failed".into()
                    })
                },
            )
            .unwrap_err();
            let error = classify(ErrorCode::ValidationFailed, error);
            assert_eq!(error.code, ErrorCode::BuildFailed);
            assert_eq!(
                error.message,
                "nova_gain:validate-clap: validator failed\nnova_gain:anything: failed"
            );
        }

        #[test]
        fn an_untyped_io_error_gets_the_fallback() {
            let io = std::io::Error::new(std::io::ErrorKind::NotFound, "loop.wav");
            let error = classify(ErrorCode::RenderFailed, io);
            assert_eq!(error.code, ErrorCode::RenderFailed);
        }
    }

    use super::*;
    use std::collections::HashSet;

    /// The table scripts depend on. Changing a line here is a breaking change: add codes,
    /// never rename or renumber them.
    const STABLE: &[(&str, i32)] = &[
        ("usage", 2),
        ("nova_home_not_found", 3),
        ("project_not_found", 4),
        ("manifest_invalid", 5),
        ("target_exists", 6),
        ("tool_missing", 7),
        ("build_failed", 10),
        ("validation_failed", 11),
        ("install_failed", 12),
        ("codegen_failed", 13),
        ("recording_invalid", 14),
        ("render_failed", 15),
        ("record_timeout", 16),
        ("test_failed", 17),
        ("typecheck_failed", 18),
        ("rt_allocation", 19),
        ("not_implemented", 20),
        ("template_missing", 21),
        ("template_invalid", 22),
        ("io", 30),
        ("internal", 70),
    ];

    #[test]
    fn codes_are_stable_unique_and_round_trip() {
        let actual: Vec<(&str, i32)> = ErrorCode::ALL
            .iter()
            .map(|code| (code.name(), code.exit_status()))
            .collect();
        assert_eq!(actual, STABLE);
        let names: HashSet<_> = ErrorCode::ALL.iter().map(|code| code.name()).collect();
        let statuses: HashSet<_> = ErrorCode::ALL
            .iter()
            .map(|code| code.exit_status())
            .collect();
        assert_eq!(names.len(), ErrorCode::ALL.len());
        assert_eq!(statuses.len(), ErrorCode::ALL.len());
        assert!(!statuses.contains(&0) && !statuses.contains(&1));
        for code in ErrorCode::ALL {
            assert_eq!(ErrorCode::from_name(code.name()), Some(*code));
            // serde and name() agree.
            assert_eq!(
                serde_json::to_value(code).unwrap(),
                serde_json::Value::String(code.name().to_string())
            );
        }
    }
}
