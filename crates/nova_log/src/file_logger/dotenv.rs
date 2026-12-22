//! `RUST_LOG` from a `.env` file, for debug builds: a developer sets the filter once in
//! the repository instead of in every host's environment.

use std::path::{Path, PathBuf};

/// The `.env` filter for a debug build whose environment sets no `RUST_LOG`. Release
/// builds never read `.env`.
pub(super) fn rust_log_from_debug_dotenv(search_dir: Option<&Path>) -> Option<String> {
    if !cfg!(debug_assertions) || std::env::var("RUST_LOG").is_ok() {
        return None;
    }
    let dotenv_path = debug_dotenv_path(search_dir?)?;
    let content = std::fs::read_to_string(&dotenv_path).ok()?;
    parse_dotenv_rust_log(&content)
}

/// The repository root's `.env` (the first ancestor holding `.git`), else the nearest
/// `.env` below it.
pub(super) fn debug_dotenv_path(search_dir: &Path) -> Option<PathBuf> {
    let mut fallback = None;

    for ancestor in search_dir.ancestors() {
        let candidate = ancestor.join(".env");
        if ancestor.join(".git").exists() {
            if candidate.is_file() {
                return Some(candidate);
            }
            break;
        }
        if fallback.is_none() && candidate.is_file() {
            fallback = Some(candidate);
        }
    }
    fallback
}

/// The last non-empty `RUST_LOG` in the file.
pub(super) fn parse_dotenv_rust_log(content: &str) -> Option<String> {
    crate::dotenv::parse_lenient(content)
        .filter(|(key, value)| key == "RUST_LOG" && !value.is_empty())
        .map(|(_, value)| value)
        .last()
}
