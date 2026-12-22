//! The session-log layout: `<stem> Latest.log` is the running session's file, earlier
//! sessions are archived beside it as `<stem> <timestamp>.log`, and the oldest are pruned.

use std::path::{Path, PathBuf};

use super::utc_timestamp;

pub(super) const MAX_LOG_FILES: usize = 30;
pub(super) const DEFAULT_RECENT_LOG_MAX_FILES: usize = 30;
pub(super) const DEFAULT_RECENT_LOG_MAX_TOTAL_BYTES: u64 = 50 * 1024 * 1024;
const MAX_UNIQUE_ARCHIVED_LOG_FILE_ATTEMPTS: u32 = 1000;

/// A log file and how its folder is kept. The layout comes from the configuration, never
/// from the file's name: a file a plugin names itself is appended to whatever it is called.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LogFile {
    /// `<stem> Latest.log`: each session starts the file afresh and archives the last
    /// session's beside it.
    Session { path: PathBuf, stem: String },
    /// One file, appended to by every session.
    Appended(PathBuf),
}

impl LogFile {
    /// `app_name`'s session log in `log_dir`.
    pub(super) fn session(log_dir: &Path, app_name: &str) -> Self {
        let stem = log_file_stem(app_name);
        Self::Session {
            path: log_dir.join(format!("{stem} Latest.log")),
            stem,
        }
    }

    pub(super) fn path(&self) -> &Path {
        match self {
            Self::Session { path, .. } | Self::Appended(path) => path,
        }
    }

    /// The same file, reached by `path`.
    pub(super) fn at(self, path: PathBuf) -> Self {
        match self {
            Self::Session { stem, .. } => Self::Session { path, stem },
            Self::Appended(_) => Self::Appended(path),
        }
    }
}

pub(super) fn collect_recent_log_files_from_current(
    current: &LogFile,
    options: &super::RecentLogFilesOptions,
) -> std::io::Result<Vec<PathBuf>> {
    let (current_log_file, file_stem) = match current {
        LogFile::Session { path, stem } => (path, stem),
        LogFile::Appended(path) => return Ok(vec![path.clone()]),
    };
    let Some(log_dir) = current_log_file.parent() else {
        return Ok(Vec::new());
    };

    let mut archived_logs = Vec::new();
    for entry in std::fs::read_dir(log_dir)? {
        let entry = entry?;
        let path = entry.path();
        if &path == current_log_file {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !is_archived_log_file_name(file_name, file_stem) {
            continue;
        }
        let modified = entry.metadata()?.modified()?;
        archived_logs.push((modified, path));
    }
    archived_logs.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));

    // After a host crash, the crashed session's Latest log is archived at the next launch:
    // recent archives are included so a diagnostic bundle still has that failure.
    let mut selected = vec![current_log_file.clone()];
    selected.extend(archived_logs.into_iter().map(|(_, path)| path));
    selected.truncate(options.max_files.max(1));

    // The current session's log is always included; older ones follow, newest first,
    // within the total size limit.
    let mut total_bytes = 0_u64;
    let mut limited = Vec::new();
    for path in selected {
        let size = std::fs::metadata(&path)?.len();
        if limited.is_empty() || total_bytes.saturating_add(size) <= options.max_total_bytes {
            total_bytes = total_bytes.saturating_add(size);
            limited.push(path);
        }
    }
    Ok(limited)
}

pub(super) fn rotate_logs(log_dir: &Path, file_stem: &str) {
    let Ok(entries) = std::fs::read_dir(log_dir) else {
        return;
    };

    let mut log_files = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| is_archived_log_file_name(&entry.file_name().to_string_lossy(), file_stem))
        .collect::<Vec<_>>();
    if log_files.len() <= MAX_LOG_FILES {
        return;
    }

    // Snapshot each timestamp once: concurrent plugin scans may update or remove
    // these files, which would violate sort's total-order contract if keys were reread.
    // Modification time keeps the newest logs even with low-precision filenames.
    log_files.sort_by_cached_key(|entry| {
        entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
    });
    let files_to_delete = log_files.len() - MAX_LOG_FILES;
    for entry in log_files.into_iter().take(files_to_delete) {
        let _ = std::fs::remove_file(entry.path());
    }
}

pub(super) fn archive_existing_latest_log(
    latest_log_file: &Path,
    file_stem: &str,
) -> std::io::Result<()> {
    if !latest_log_file.exists() {
        return Ok(());
    }

    let Some(log_dir) = latest_log_file.parent() else {
        return Ok(());
    };
    match std::fs::rename(
        latest_log_file,
        unique_archived_log_file_path(log_dir, file_stem)?,
    ) {
        Ok(()) => Ok(()),
        // Validators and plugin scanners can run several short-lived plugin processes at
        // once, and another may archive the same Latest log after the exists check above:
        // the log is archived either way.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn unique_archived_log_file_path(log_dir: &Path, file_stem: &str) -> std::io::Result<PathBuf> {
    let timestamp = utc_timestamp();
    let first = log_dir.join(format!("{file_stem} {timestamp}.log"));
    if !first.exists() {
        return Ok(first);
    }

    // Fast restarts or a coarse clock can give two archives one timestamp. The suffix
    // search is bounded, so a directory in an odd state can't make archiving loop forever.
    for index in 1..MAX_UNIQUE_ARCHIVED_LOG_FILE_ATTEMPTS {
        let candidate = log_dir.join(format!("{file_stem} {timestamp}-{index}.log"));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }

    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        format!(
            "failed to find a unique archived log file name for '{file_stem}' after {MAX_UNIQUE_ARCHIVED_LOG_FILE_ATTEMPTS} attempts",
        ),
    ))
}

/// Whether `file_name` is `<file_stem> <timestamp>[-<n>].log`, as
/// [`unique_archived_log_file_path`] names an archive. The timestamp must be all there is
/// after the stem: in a folder shared by several apps, "Gain" doesn't claim "Gain Pro"'s
/// logs.
pub(super) fn is_archived_log_file_name(file_name: &str, file_stem: &str) -> bool {
    file_name
        .strip_prefix(file_stem)
        .and_then(|rest| rest.strip_prefix(' '))
        .and_then(|rest| rest.strip_suffix(".log"))
        .is_some_and(|stamp| {
            stamp.starts_with(|c: char| c.is_ascii_digit())
                && stamp
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'Z'))
        })
}

pub(super) fn log_file_stem(app_name: &str) -> String {
    // The app name is also user-visible in the log filename. Replace only characters
    // that are unsafe or awkward across the major target filesystems.
    let sanitized = app_name
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            {
                '_'
            } else {
                ch
            }
        })
        .collect::<String>()
        .trim()
        .to_string();

    if sanitized.is_empty() {
        "Application".to_string()
    } else {
        sanitized
    }
}
