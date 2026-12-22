//! `cargo xtask quality`: the source rules of this repository.
//!
//! - Every plugin package has the layout the build expects. CI runs this before any
//!   plugin build, so a misplaced package is reported here and not by whichever format's
//!   build meets it first.
//! - No source file Nova owns is over [`MAX_FILE_LINES`] lines: Rust, and the C, C++ and
//!   Objective-C beside it. Vendored packages keep their upstream shape
//!   (vendor/README.md).
//!
//! A package states its exceptions in a `quality.toml` beside its `Cargo.toml`, each with
//! the reason a split would be worse:
//!
//! ```toml
//! [[file_length.allow]]
//! path = "vst3/shim.cpp"
//! reason = "one translation unit, so …"
//! ```
//!
//! An exception for a file that no longer needs one is itself an error.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;

use nova_cli::tasks::Result;
use serde::Deserialize;

use crate::ci::workspace::Workspace;

const MAX_FILE_LINES: usize = 1000;

/// The extensions of the sources the length rule reads.
const SOURCE_EXTENSIONS: [&str; 10] = ["rs", "c", "h", "cc", "cpp", "cxx", "hh", "hpp", "m", "mm"];

/// Folders that hold no source of the package's own.
const SKIPPED_DIRS: [&str; 4] = [".git", "target", "node_modules", ".build"];

pub(crate) fn run(workspace: &Workspace) -> Result<()> {
    nova_build_ops::discover_plugin_packages(&crate::config(&workspace.root)?)?;
    let mut errors = Vec::new();
    for dir in workspace.nova_package_dirs() {
        check_package(&workspace.root, dir, &mut errors)?;
    }
    if errors.is_empty() {
        return Ok(());
    }
    let mut message = String::from("repository quality checks failed:\n");
    for error in errors {
        message.push_str("  - ");
        message.push_str(&error);
        message.push('\n');
    }
    Err(message.into())
}

/// Checks the package in `dir` (relative to `root`, `/`-separated), adding what it finds
/// to `errors`.
fn check_package(root: &Path, dir: &str, errors: &mut Vec<String>) -> Result<()> {
    let package_root = root.join(dir);
    let allowed = match Exceptions::load(&package_root) {
        Ok(exceptions) => exceptions.file_length.allow,
        Err(error) => {
            errors.push(format!("{dir}/quality.toml: {error}"));
            Vec::new()
        }
    };
    let mut long_files = Vec::new();
    collect_long_files(&package_root, &package_root, &mut long_files)?;
    for (path, lines) in &long_files {
        if !allowed.iter().any(|entry| &entry.path == path) {
            errors.push(format!(
                "{dir}/{path} has {lines} lines; split it at or below {MAX_FILE_LINES}, or add a reasoned [[file_length.allow]] entry to {dir}/quality.toml"
            ));
        }
    }
    for entry in &allowed {
        if entry.reason.trim().is_empty() {
            errors.push(format!(
                "{dir}/quality.toml: the entry for {} gives no reason",
                entry.path
            ));
        }
        if !long_files.iter().any(|(path, _)| path == &entry.path) {
            errors.push(format!(
                "{dir}/quality.toml: {} isn't over {MAX_FILE_LINES} lines; remove its entry",
                entry.path
            ));
        }
    }
    Ok(())
}

/// The sources under `dir` over the limit, as (path relative to `package_root` with `/`
/// separators, line count).
fn collect_long_files(
    package_root: &Path,
    dir: &Path,
    long_files: &mut Vec<(String, usize)>,
) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            let skipped = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| SKIPPED_DIRS.contains(&name));
            if !skipped {
                collect_long_files(package_root, &path, long_files)?;
            }
            continue;
        }
        let is_source = path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| SOURCE_EXTENSIONS.contains(&extension));
        if !file_type.is_file() || !is_source {
            continue;
        }
        let lines = BufReader::new(fs::File::open(&path)?).lines().count();
        if lines > MAX_FILE_LINES {
            let relative = path
                .strip_prefix(package_root)
                .map_err(|_| format!("{} is outside its package", path.display()))?
                .to_str()
                .ok_or_else(|| format!("path is not valid UTF-8: {}", path.display()))?
                .replace('\\', "/");
            long_files.push((relative, lines));
        }
    }
    Ok(())
}

/// A package's `quality.toml`.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Exceptions {
    file_length: FileLength,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct FileLength {
    allow: Vec<Allowed>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Allowed {
    /// Relative to the package, with `/` separators.
    path: String,
    reason: String,
}

impl Exceptions {
    /// The package's exceptions: none without a `quality.toml`.
    fn load(package_root: &Path) -> std::result::Result<Self, String> {
        let path = package_root.join("quality.toml");
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = fs::read_to_string(&path).map_err(|error| error.to_string())?;
        toml::from_str(&text).map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A workspace in the temp folder with one package, `crates/thing`, holding `files`
    /// (path in the package, line count) and, with `exceptions`, that quality.toml.
    fn check(test: &str, files: &[(&str, usize)], exceptions: Option<&str>) -> Vec<String> {
        let root = std::env::temp_dir().join(format!("nova-quality-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let package = root.join("crates/thing");
        for (path, lines) in files {
            let path = package.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "\n".repeat(*lines)).unwrap();
        }
        if let Some(exceptions) = exceptions {
            fs::write(package.join("quality.toml"), exceptions).unwrap();
        }
        let mut errors = Vec::new();
        check_package(&root, "crates/thing", &mut errors).unwrap();
        fs::remove_dir_all(&root).unwrap();
        errors
    }

    #[test]
    fn rust_and_c_family_sources_over_the_limit_are_reported() {
        let errors = check(
            "long",
            &[
                ("src/lib.rs", 1001),
                ("src/short.rs", 1000),
                ("native/shim.cpp", 1200),
                ("native/view.mm", 1001),
                ("include/api.h", 1001),
                ("notes.md", 5000),
                ("target/debug/generated.rs", 5000),
            ],
            None,
        );
        let mut reported: Vec<&str> = errors
            .iter()
            .map(|error| error.split(" has ").next().unwrap())
            .collect();
        reported.sort_unstable();
        assert_eq!(
            reported,
            [
                "crates/thing/include/api.h",
                "crates/thing/native/shim.cpp",
                "crates/thing/native/view.mm",
                "crates/thing/src/lib.rs",
            ]
        );
        assert!(errors.iter().any(|error| error.starts_with(
            "crates/thing/native/shim.cpp has 1200 lines; split it at or below 1000"
        )));
    }

    #[test]
    fn a_reasoned_exception_allows_one_file() {
        let exceptions = "[[file_length.allow]]\npath = \"native/shim.cpp\"\nreason = \"one translation unit\"\n";
        assert_eq!(
            check("allowed", &[("native/shim.cpp", 1200)], Some(exceptions)),
            Vec::<String>::new()
        );
        let errors = check(
            "allowed-other",
            &[("native/shim.cpp", 1200), ("src/lib.rs", 1001)],
            Some(exceptions),
        );
        assert_eq!(errors.len(), 1);
        assert!(errors[0].starts_with("crates/thing/src/lib.rs has 1001 lines"));
    }

    #[test]
    fn an_exception_needs_a_reason_and_a_file_that_is_still_long() {
        let no_reason = "[[file_length.allow]]\npath = \"src/lib.rs\"\nreason = \" \"\n";
        assert_eq!(
            check("no-reason", &[("src/lib.rs", 1001)], Some(no_reason)),
            ["crates/thing/quality.toml: the entry for src/lib.rs gives no reason"]
        );
        let stale = "[[file_length.allow]]\npath = \"src/lib.rs\"\nreason = \"generated\"\n";
        assert_eq!(
            check("stale", &[("src/lib.rs", 900)], Some(stale)),
            ["crates/thing/quality.toml: src/lib.rs isn't over 1000 lines; remove its entry"]
        );
        let errors = check(
            "malformed",
            &[("src/lib.rs", 10)],
            Some("[file_length]\nallowed = []\n"),
        );
        assert_eq!(errors.len(), 1);
        assert!(
            errors[0].starts_with("crates/thing/quality.toml: ") && errors[0].contains("allowed"),
            "{}",
            errors[0]
        );
    }
}
