//! Finding command-line tools on PATH, including Windows' `.cmd` shims.

use std::env;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Command;

use crate::Result;
use crate::targets::Platform;

/// A `Command` for a tool on PATH, resolving Windows' `.cmd`/`.exe`
/// shims (`pnpm` is `pnpm.cmd` there, which `Command::new("pnpm")` doesn't find).
pub fn tool_command(command: &str) -> Command {
    let platform = Platform::detect().unwrap_or(Platform::Linux);
    Command::new(command_for_platform(platform, command).unwrap_or_else(|_| command.into()))
}

/// The Rust targets rustup has installed, or `None` when rustup can't say (a toolchain
/// installed without it).
pub fn installed_rust_targets() -> Option<Vec<String>> {
    let output = Command::new("rustup")
        .args(["target", "list", "--installed"])
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    Some(parse_rust_targets(&String::from_utf8_lossy(&output.stdout)))
}

fn parse_rust_targets(list: &str) -> Vec<String> {
    list.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

pub(super) fn command_for_platform(platform: Platform, command: &str) -> Result<OsString> {
    if platform == Platform::Windows
        && let Some(paths) = env::var_os("PATH")
        && let Some(path) = windows_command_in_paths(command, env::split_paths(&paths))?
    {
        return Ok(path.into_os_string());
    }
    Ok(OsString::from(command))
}

pub(crate) fn windows_command_in_paths(
    command: &str,
    paths: impl IntoIterator<Item = PathBuf>,
) -> Result<Option<PathBuf>> {
    // Respect PATH precedence across extensions so an earlier managed executable
    // cannot be shadowed by a later Corepack shim. Keep the resolved path because
    // the child process may run in a different working directory.
    let candidates = [
        format!("{command}.cmd"),
        format!("{command}.exe"),
        command.to_owned(),
    ];
    for directory in paths {
        for candidate in &candidates {
            let path = directory.join(candidate);
            if path.is_file() {
                return Ok(Some(std::path::absolute(path)?));
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{parse_rust_targets, windows_command_in_paths};

    #[test]
    fn installed_targets_are_one_per_line() {
        assert_eq!(
            parse_rust_targets("aarch64-apple-darwin\r\nwasm32-unknown-unknown\n\n"),
            ["aarch64-apple-darwin", "wasm32-unknown-unknown"]
        );
    }

    #[test]
    fn windows_command_resolution_respects_path_order_across_extensions() {
        let temp_dir = std::env::temp_dir().join(format!(
            "nova_build_ops_command_path_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&temp_dir);
        let managed = temp_dir.join("managed");
        let corepack = temp_dir.join("corepack");
        fs::create_dir_all(&managed).unwrap();
        fs::create_dir_all(&corepack).unwrap();
        fs::write(managed.join("pnpm.exe"), "").unwrap();
        fs::write(corepack.join("pnpm.cmd"), "").unwrap();

        // Model competing installations without changing the process-wide PATH.
        assert_eq!(
            windows_command_in_paths("pnpm", [managed.clone(), corepack.clone()]).unwrap(),
            Some(managed.join("pnpm.exe"))
        );
        assert_eq!(
            windows_command_in_paths("pnpm", [corepack.clone(), managed.clone()]).unwrap(),
            Some(corepack.join("pnpm.cmd"))
        );
        fs::write(managed.join("pnpm.cmd"), "").unwrap();
        assert_eq!(
            windows_command_in_paths("pnpm", [managed.clone()]).unwrap(),
            Some(managed.join("pnpm.cmd"))
        );
        assert_eq!(
            windows_command_in_paths("missing", [managed]).unwrap(),
            None
        );

        fs::remove_dir_all(temp_dir).unwrap();
    }
}
