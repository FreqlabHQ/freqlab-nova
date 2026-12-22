//! Finding the Nova checkout and the project a command runs on.

use std::path::{Path, PathBuf};

use crate::errors::{CliError, CliResult, ErrorCode};

/// `path` made absolute with links resolved. On Windows `canonicalize` returns a verbatim
/// path (`\\?\C:\...`), which Cargo can't read once written into a project's
/// Cargo.toml, so the prefix is dropped where the plain form means the same.
fn canonical(path: &Path) -> std::io::Result<PathBuf> {
    path.canonicalize()
        .map(|path| PathBuf::from(without_verbatim(&path.to_string_lossy())))
}

fn without_verbatim(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\")
        && rest.as_bytes().get(1) == Some(&b':')
    {
        rest.to_owned()
    } else {
        path.to_owned()
    }
}

/// The Nova checkout: `NOVA_HOME`, else the checkout this binary was built from.
///
/// # Errors
///
/// [`ErrorCode::NovaHomeNotFound`] when the folder doesn't exist or lacks
/// `crates/nova_plugin`, `templates` or `vendor/clap_wrapper_builder`.
pub fn nova_home() -> CliResult<PathBuf> {
    let candidate = std::env::var_os("NOVA_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."));
    let home = canonical(&candidate).map_err(|_| {
        CliError::new(
            ErrorCode::NovaHomeNotFound,
            format!(
                "{} does not exist. Set NOVA_HOME to your freqlab-nova checkout.",
                candidate.display()
            ),
        )
    })?;
    for required in [
        "crates/nova_plugin",
        "templates",
        "vendor/clap_wrapper_builder",
    ] {
        if !home.join(required).exists() {
            return Err(CliError::new(
                ErrorCode::NovaHomeNotFound,
                format!(
                    "{} is not a Nova checkout (no {required}). Set NOVA_HOME to your freqlab-nova checkout.",
                    home.display()
                ),
            ));
        }
    }
    Ok(home)
}

/// The workspace root at or above `start`: the nearest directory whose Cargo.toml has a
/// `[workspace]` table.
///
/// # Errors
///
/// [`ErrorCode::ProjectNotFound`] when `start` doesn't exist or no such directory is
/// found.
pub fn project_root(start: &Path) -> CliResult<PathBuf> {
    let start = canonical(start).map_err(|_| {
        CliError::new(
            ErrorCode::ProjectNotFound,
            format!("{} does not exist", start.display()),
        )
    })?;
    for directory in start.ancestors() {
        let manifest = directory.join("Cargo.toml");
        if let Ok(text) = std::fs::read_to_string(&manifest)
            && text.lines().any(|line| line.trim() == "[workspace]")
        {
            return Ok(directory.to_path_buf());
        }
    }
    Err(CliError::new(
        ErrorCode::ProjectNotFound,
        format!(
            "no Cargo workspace at or above {}. Run inside a project made by `nova new`, or pass --project.",
            start.display()
        ),
    ))
}

/// Checks that `tool` runs, for a clear `tool_missing` instead of a spawn error later.
///
/// # Errors
///
/// [`ErrorCode::ToolMissing`], with `hint` in the message, when `tool --version` can't
/// be run or fails.
pub fn require_tool(tool: &str, hint: &str) -> CliResult<()> {
    let found = nova_build_ops::tool_command(tool)
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if found {
        Ok(())
    } else {
        Err(CliError::new(
            ErrorCode::ToolMissing,
            format!("`{tool}` is not installed or not on PATH. {hint}"),
        ))
    }
}

/// When the newest file at or under `path` was modified, leaving out build output
/// (`target`) and hidden files. `None` when there is no file to ask.
pub fn newest_source(path: &Path) -> Option<std::time::SystemTime> {
    let modified = |path: &Path| {
        std::fs::metadata(path)
            .and_then(|meta| meta.modified())
            .ok()
    };
    let Ok(entries) = std::fs::read_dir(path) else {
        return modified(path);
    };
    entries
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            name != "target" && !name.to_string_lossy().starts_with('.')
        })
        .filter_map(|entry| newest_source(&entry.path()))
        .max()
}

/// Checks that pnpm, which installs and runs a web editor's packages, is there.
///
/// # Errors
///
/// [`ErrorCode::ToolMissing`] when `pnpm --version` can't be run or fails.
pub fn require_pnpm() -> CliResult<()> {
    require_tool(
        "pnpm",
        "Install it with `npm install -g pnpm` (https://pnpm.io).",
    )
}

#[cfg(test)]
mod tests {
    use super::{newest_source, without_verbatim};

    #[test]
    fn the_newest_source_ignores_build_output_and_hidden_files() {
        let dir = std::env::temp_dir().join(format!("nova-newest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/deep")).unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();
        assert_eq!(newest_source(&dir), None, "folders alone have no source");
        assert_eq!(newest_source(&dir.join("missing")), None);

        let at = |seconds: u64| std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        let write = |name: &str, seconds: u64| {
            let path = dir.join(name);
            std::fs::write(&path, b"x").unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(at(seconds)).unwrap();
            path
        };
        write("plugin.toml", 1_000);
        let deep = write("src/deep/lib.rs", 2_000);
        write("target/built.o", 9_000);
        write(".hidden", 9_000);
        assert_eq!(newest_source(&dir), Some(at(2_000)));
        assert_eq!(newest_source(&deep), Some(at(2_000)), "a file is its own");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn verbatim_windows_paths_lose_their_prefix() {
        assert_eq!(without_verbatim(r"\\?\D:\a\nova"), r"D:\a\nova");
        assert_eq!(
            without_verbatim(r"\\?\UNC\server\share\nova"),
            r"\\server\share\nova"
        );
        // Verbatim paths with no plain form (devices, volume GUIDs) stay as they are.
        assert_eq!(
            without_verbatim(r"\\?\Volume{1234}\nova"),
            r"\\?\Volume{1234}\nova"
        );
        assert_eq!(without_verbatim("/Users/me/nova"), "/Users/me/nova");
    }
}
