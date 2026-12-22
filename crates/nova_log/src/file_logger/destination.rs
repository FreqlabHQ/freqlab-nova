//! Where records go: the log file, stderr or the debugger.
//!
//! A write to stderr blocks for as long as whatever reads it doesn't. Only a standalone
//! app's file log copies its records there; a plugin writes to stderr when its
//! configuration asks for that or its log file can't be opened.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use super::recent_logs::{LogFile, archive_existing_latest_log, rotate_logs};
use super::{CURRENT_LOG, LogConfig, LogOutput, debugger};

/// A plugin's default log directory: the developer's `debug_log_dir` in a debug build.
#[cfg(debug_assertions)]
fn default_log_dir(debug_log_dir: Option<&str>, _app_name: &str) -> Option<PathBuf> {
    debug_log_dir.map(PathBuf::from)
}

/// A plugin's default log directory: in a release build, `app_name`'s own folder under
/// the platform's, so installed plugins keep separate logs.
#[cfg(not(debug_assertions))]
fn default_log_dir(_debug_log_dir: Option<&str>, app_name: &str) -> Option<PathBuf> {
    Some(release_log_root()?.join(app_name))
}

#[cfg(all(not(debug_assertions), target_os = "macos"))]
fn release_log_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Logs/Freqlab Nova"))
}

#[cfg(all(not(debug_assertions), target_os = "windows"))]
fn release_log_root() -> Option<PathBuf> {
    let local_app_data = std::env::var_os("LOCALAPPDATA")?;
    Some(
        PathBuf::from(local_app_data)
            .join("Freqlab Nova")
            .join("Logs"),
    )
}

#[cfg(all(not(debug_assertions), target_os = "linux"))]
fn release_log_root() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
        })?;
    Some(base.join("Freqlab Nova").join("logs"))
}

/// Targets without a log directory (the web build).
#[cfg(all(
    not(debug_assertions),
    not(any(target_os = "macos", target_os = "windows", target_os = "linux"))
))]
fn release_log_root() -> Option<PathBuf> {
    None
}

/// Whether records go to the Windows debugger: [`LogOutput::Debugger`],
/// or `NOVA_LOG_TARGET` (`env`) set to `debugger` or `windbg`.
pub(super) fn wants_debugger(output: &LogOutput, env: Option<&str>) -> bool {
    matches!(output, LogOutput::Debugger)
        || env.is_some_and(|target| {
            let target = target.trim();
            target.eq_ignore_ascii_case("debugger") || target.eq_ignore_ascii_case("windbg")
        })
}

/// Whether a file log's records are also copied to standard error.
///
/// A standalone app owns its stderr, so a developer sees the log in the terminal. A plugin
/// shares its host's: a host whose stderr is a pipe nobody drains would block the writer
/// thread there, and with it the host thread that drops the last instance and joins it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StderrCopy {
    Never,
    Always,
}

pub(super) fn initialize_log_destination(
    config: LogConfig,
    stderr_copy: StderrCopy,
) -> LogDestination {
    if wants_debugger(
        &config.output,
        std::env::var("NOVA_LOG_TARGET").ok().as_deref(),
    ) {
        record_current_log(None);
        return LogDestination::Debugger;
    }
    let Some(log_file) = resolve_log_file(&config) else {
        record_current_log(None);
        return LogDestination::Stderr;
    };
    if let LogFile::Session { path, stem } = &log_file {
        if let Err(error) = archive_existing_latest_log(path, stem) {
            let _ = writeln!(
                std::io::stderr(),
                "Failed to archive latest log file '{}': {error}",
                path.display()
            );
        }
        if let Some(log_dir) = path.parent() {
            rotate_logs(log_dir, stem);
        }
    }
    open_log_file_destination(log_file, stderr_copy)
}

/// The log directory set in `NOVA_LOG_DIR`, if any.
pub(super) fn log_dir_override() -> Option<String> {
    std::env::var("NOVA_LOG_DIR")
        .ok()
        .filter(|dir| !dir.is_empty())
}

pub(super) fn resolve_log_file(config: &LogConfig) -> Option<LogFile> {
    match &config.output {
        LogOutput::Stderr | LogOutput::Debugger => None,
        LogOutput::File(path) => Some(LogFile::Appended(PathBuf::from(path))),
        LogOutput::Directory(path) => Some(LogFile::session(Path::new(path), config.app_name)),
        LogOutput::DefaultPluginLogDir { debug_log_dir } => {
            if let Some(log_dir) = log_dir_override() {
                return Some(LogFile::session(Path::new(&log_dir), config.app_name));
            }
            default_log_dir(*debug_log_dir, config.app_name)
                .map(|log_dir| LogFile::session(&log_dir, config.app_name))
        }
    }
}

fn open_log_file_destination(log_file: LogFile, stderr_copy: StderrCopy) -> LogDestination {
    match open_for_append(log_file.path()) {
        Ok(file) => {
            // Canonical, so the paths callers are given survive a change of directory.
            let canonical = log_file.path().canonicalize();
            record_current_log(Some(match canonical {
                Ok(path) => log_file.at(path),
                Err(_) => log_file,
            }));
            LogDestination::File {
                file,
                copy_to_stderr: stderr_copy == StderrCopy::Always,
            }
        }
        Err(error) => {
            let _ = writeln!(
                std::io::stderr(),
                "Failed to open log file '{}': {error}",
                log_file.path().display()
            );
            record_current_log(None);
            LogDestination::Stderr
        }
    }
}

fn open_for_append(log_file: &Path) -> std::io::Result<std::fs::File> {
    if let Some(log_dir) = log_file.parent() {
        std::fs::create_dir_all(log_dir)?;
    }
    OpenOptions::new().create(true).append(true).open(log_file)
}

fn record_current_log(log_file: Option<LogFile>) {
    let _ = CURRENT_LOG.set(log_file);
}

/// Where the writer puts bytes. Always used under the writer's destination lock.
pub(super) enum LogDestination {
    /// Not opened yet: nothing has needed it.
    Uninitialized,
    File {
        file: std::fs::File,
        copy_to_stderr: bool,
    },
    Stderr,
    Debugger,
}

pub(super) fn write_log_bytes_blocking(
    destination: &mut LogDestination,
    buf: &[u8],
) -> std::io::Result<()> {
    match destination {
        LogDestination::Uninitialized => Ok(()),
        LogDestination::Stderr => std::io::stderr().write_all(buf),
        LogDestination::Debugger => debugger::write(buf),
        LogDestination::File {
            file,
            copy_to_stderr,
        } => {
            if *copy_to_stderr {
                // A closed or broken stderr mustn't stop the file log.
                let _ = std::io::stderr().write_all(buf);
            }
            debugger::write_if_attached(buf);
            file.write_all(buf)
        }
    }
}

pub(super) fn flush_log_outputs(destination: &mut LogDestination) -> std::io::Result<()> {
    match destination {
        LogDestination::Uninitialized => Ok(()),
        LogDestination::Stderr => std::io::stderr().flush(),
        LogDestination::Debugger => debugger::flush(),
        LogDestination::File {
            file,
            copy_to_stderr,
        } => {
            if *copy_to_stderr {
                let _ = std::io::stderr().flush();
            }
            file.flush()
        }
    }
}
