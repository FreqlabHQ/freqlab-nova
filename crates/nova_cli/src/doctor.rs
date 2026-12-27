//! `nova doctor`: whether this machine has what Nova needs, with a fix for each gap.

use std::path::Path;

use serde::Serialize;

/// What `nova doctor` found.
#[derive(Debug, Serialize)]
pub struct DoctorReport {
    /// Whether every required tool is there.
    pub ok: bool,
    /// The required tools that aren't.
    pub missing: Vec<String>,
    /// Every tool checked, in the order printed.
    pub checks: Vec<Check>,
    /// One line per check, for the terminal.
    pub summary: String,
}

/// One tool `nova doctor` looked for.
#[derive(Debug, Serialize)]
pub struct Check {
    /// The tool's name as printed (`cargo`, `rust target aarch64-apple-darwin`).
    pub tool: String,
    /// Whether it was found.
    pub ok: bool,
    /// Whether Nova needs it; an optional tool missing doesn't fail the report.
    pub required: bool,
    /// The first line of its version output (or `installed`); `None` when not found.
    pub version: Option<String>,
    /// How to get the tool.
    pub hint: Option<String>,
}

fn version(tool: &str, args: &[&str]) -> Option<String> {
    let output = nova_build_ops::tool_command(tool)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let text = if text.trim().is_empty() {
        String::from_utf8_lossy(&output.stderr).into_owned()
    } else {
        text.into_owned()
    };
    text.lines().next().map(|line| line.trim().to_string())
}

fn check(name: &str, found: Option<String>, required: bool, hint: &str) -> Check {
    Check {
        tool: name.to_string(),
        ok: found.is_some(),
        required,
        version: found,
        hint: (!hint.is_empty()).then(|| hint.to_string()),
    }
}

/// The Nova checkout's: that it is the release this `nova` was built from (projects build
/// against the checkout's crates and packages), that its SDK submodules are there, and
/// that its frontend packages are installed.
fn checkout_checks(home: &Path) -> Vec<Check> {
    let this = env!("CARGO_PKG_VERSION");
    let cli = home.join("crates").join("nova_cli");
    let checkout = nova_manifest::read_cargo_package_info(&cli.join("Cargo.toml"))
        .ok()
        .and_then(|info| info.version);
    let reinstall = format!(
        "the checkout is Nova {}, this nova is {this}: cargo install --path {} --locked",
        checkout.as_deref().unwrap_or("unknown"),
        cli.display()
    );
    let wrapper = home.join("vendor").join("clap_wrapper_builder");
    let mut sdks = vec![
        wrapper.join("clap/include/clap/clap.h"),
        wrapper.join("vst3sdk/CMakeLists.txt"),
    ];
    if cfg!(target_os = "macos") {
        sdks.push(wrapper.join("AudioUnitSDK/include/AudioUnitSDK/AudioUnitSDK.h"));
    }
    let installed = |found: bool| found.then(|| "installed".to_string());
    vec![
        check(
            "nova checkout",
            checkout.filter(|version| version == this),
            true,
            &reinstall,
        ),
        check(
            "plugin SDKs (git submodules)",
            installed(sdks.iter().all(|file| file.is_file())),
            true,
            &format!(
                "git submodule update --init --recursive in {}",
                home.display()
            ),
        ),
        check(
            "nova frontend packages",
            installed(home.join("node_modules").is_dir()),
            true,
            &format!("pnpm install in {}", home.display()),
        ),
    ]
}

/// Checks the toolchain (cargo, rustc, CMake, Node, pnpm; Xcode and the macOS Rust
/// targets on macOS) and, given the Nova checkout, its version, SDK submodules and
/// frontend packages. Runs each tool's version command, so it takes as long as they do.
pub fn doctor(nova_home: Option<&Path>) -> DoctorReport {
    let mut checks = vec![
        check(
            "cargo",
            version("cargo", &["--version"]),
            true,
            "Install Rust from https://rustup.rs",
        ),
        check(
            "rustc",
            version("rustc", &["--version"]),
            true,
            "Install Rust from https://rustup.rs",
        ),
        check(
            "cmake",
            version("cmake", &["--version"]),
            true,
            "brew install cmake (macOS) or https://cmake.org",
        ),
        check(
            "node",
            version("node", &["--version"]),
            true,
            "Node 20.11 or newer: https://nodejs.org",
        ),
        check(
            "pnpm",
            version("pnpm", &["--version"]),
            true,
            "npm install -g pnpm",
        ),
    ];
    let targets = nova_build_ops::installed_rust_targets();
    if cfg!(target_os = "macos") {
        checks.push(check(
            "xcode",
            version("xcode-select", &["-p"]),
            true,
            "xcode-select --install (or install Xcode)",
        ));
        for target in ["aarch64-apple-darwin", "x86_64-apple-darwin"] {
            let installed = targets
                .as_ref()
                .is_some_and(|targets| targets.iter().any(|installed| installed == target));
            checks.push(check(
                &format!("rust target {target}"),
                installed.then(|| "installed".to_string()),
                false,
                &format!("rustup target add {target} (universal builds in nova bundle)"),
            ));
        }
    }
    if let Some(home) = nova_home {
        checks.extend(checkout_checks(home));
    }
    let missing: Vec<String> = checks
        .iter()
        .filter(|check| check.required && !check.ok)
        .map(|check| check.tool.clone())
        .collect();
    let lines: Vec<String> = checks
        .iter()
        .map(|check| {
            let mark = if check.ok {
                "ok "
            } else if check.required {
                "MISSING"
            } else {
                "optional"
            };
            let detail = check
                .version
                .as_deref()
                .or(check.hint.as_deref())
                .unwrap_or_default();
            format!("{mark:>8}  {:<34} {detail}", check.tool)
        })
        .collect();
    DoctorReport {
        ok: missing.is_empty(),
        missing,
        checks,
        summary: lines.join("\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_checkout_is_the_release_nova_was_built_from() {
        let home = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let checks = checkout_checks(&home);
        assert_eq!(checks[0].tool, "nova checkout");
        assert!(checks[0].ok, "{:?}", checks[0]);
        assert_eq!(
            checks[0].version.as_deref(),
            Some(env!("CARGO_PKG_VERSION"))
        );

        let elsewhere = std::env::temp_dir().join(format!("nova-doctor-{}", std::process::id()));
        let checks = checkout_checks(&elsewhere);
        assert!(checks.iter().all(|check| !check.ok && check.required));
        assert!(
            checks[0]
                .hint
                .as_deref()
                .unwrap()
                .contains("the checkout is Nova unknown")
        );
    }
}
