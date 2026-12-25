//! Command-line tools on PATH, including Windows' `.cmd` shims, and the Rust targets
//! rustup has.

use std::env;
use std::ffi::OsString;
use std::process::Command;

use crate::Result;
use crate::process::command_in_paths;
use crate::targets::Platform;

/// A `Command` for a tool on PATH, resolving Windows' `.cmd`/`.exe` shims (`pnpm` is
/// `pnpm.cmd` there, which `Command::new("pnpm")` doesn't find).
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
        && let Some(path) = command_in_paths(command, env::split_paths(&paths), platform)?
    {
        return Ok(path.into_os_string());
    }
    Ok(OsString::from(command))
}

#[cfg(test)]
mod tests {
    use super::parse_rust_targets;

    #[test]
    fn installed_targets_are_one_per_line() {
        assert_eq!(
            parse_rust_targets("aarch64-apple-darwin\r\nwasm32-unknown-unknown\n\n"),
            ["aarch64-apple-darwin", "wasm32-unknown-unknown"]
        );
    }
}
