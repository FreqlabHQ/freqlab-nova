//! `cargo xtask api-docs`: the Rust API reference the site publishes.
//!
//! The public crates are the ones with `[package.metadata.docs.rs]`, and each is
//! documented with the features it names there, so the pages show what docs.rs would. This
//! runs on stable, which leaves out only the labels saying which feature an item needs
//! (`cargo xtask ci --only docs-rs` builds those on nightly).
//!
//! The pages go to a folder of their own, `<target>/api-docs/doc`, which holds nothing
//! else: rustdoc's crate list, search index and implementor lists name every crate in the
//! folder they are written to, and the shared `<target>/doc` also holds the CLI, the
//! examples and the internal crates. The compiled dependencies stay in `<target>` (it is
//! the build directory), so only the pages are new.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use nova_cli::tasks::Result;

use crate::ci::workspace::Workspace;

/// Documents the public crates into a folder of their own and prints its path. Cargo's
/// own output goes to stderr, so stdout is the path alone.
pub(crate) fn run(root: &Path) -> Result<ExitCode> {
    let workspace = Workspace::load(root)?;
    let out = api_docs_dir(&workspace.target_dir);
    let docs = out.join("doc");
    // Crates documented by an earlier run, and since made private, would stay listed.
    if docs.exists() {
        std::fs::remove_dir_all(&docs)?;
    }
    let status = Command::new("cargo")
        .args(cargo_args(&workspace))
        .arg("--target-dir")
        .arg(&out)
        .env("CARGO_BUILD_BUILD_DIR", &workspace.target_dir)
        // These feature sets are built for the pages alone: no incremental data for them.
        .env("CARGO_INCREMENTAL", "0")
        .current_dir(root)
        .stdout(io::stderr())
        .status()?;
    if !status.success() {
        return Err(format!("cargo doc failed ({status})").into());
    }
    println!("{}", docs.display());
    Ok(ExitCode::SUCCESS)
}

/// The target directory `cargo doc` writes the public crates' pages to.
fn api_docs_dir(target_dir: &Path) -> PathBuf {
    target_dir.join("api-docs")
}

/// One `cargo doc` for every public crate, each feature named with its package
/// (`nova/full`), so the crates are documented together and link to each other.
fn cargo_args(workspace: &Workspace) -> Vec<String> {
    let mut args: Vec<String> = ["doc", "--locked", "--no-deps"].map(String::from).into();
    let mut features = Vec::new();
    for (package, docs_rs) in workspace.docs_rs() {
        args.extend(["-p".to_string(), package.to_string()]);
        features.extend(
            docs_rs
                .features
                .iter()
                .map(|feature| format!("{package}/{feature}")),
        );
    }
    args.extend(["--features".to_string(), features.join(",")]);
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With default features alone, the facade's page shows one of its modules and the
    /// editor and test-host APIs are missing.
    #[test]
    fn each_public_crate_is_documented_with_the_features_its_manifest_names() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let args = cargo_args(&Workspace::load(&root).unwrap());
        let packages: Vec<&str> = args
            .iter()
            .zip(args.iter().skip(1))
            .filter(|(flag, _)| *flag == "-p")
            .map(|(_, package)| package.as_str())
            .collect();
        for package in ["nova", "nova_plugin", "nova_plugin_api", "nova_sync"] {
            assert!(packages.contains(&package), "{package} is not documented");
        }
        assert!(!packages.contains(&"wry"), "a vendored crate is documented");

        let features: Vec<&str> = args.last().unwrap().split(',').collect();
        for feature in [
            // `features = [...]`: the ones listed.
            "nova/full",
            "nova/testing",
            "nova_plugin/native-editor",
            // `all-features = true`: every one the package has.
            "nova_host_kit/rack",
            "nova_plugin_host/vst3",
            "nova_plugin_api/raw-forwarding",
        ] {
            assert!(features.contains(&feature), "{feature} is not turned on");
        }
        assert!(
            !features.contains(&"nova/aax"),
            "`nova` lists its features, and leaves `aax` out"
        );
    }
}
