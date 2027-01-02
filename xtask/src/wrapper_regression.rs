//! `cargo xtask test-wrapper`: runs the native wrapper regression hosts
//! (vendor/clap_wrapper_builder/tests) through CTest against one plugin's built bundles.

use std::{ffi::OsString, path::PathBuf, process::Command};

use clap::Args;
use nova_build_ops::BuildConfig;
use nova_build_ops::process::run as run_command;
use nova_cli::tasks::{BackendArgs, Result};
use nova_manifest::{Backend, Backends};

/// Run the wrapper regression tests against a release bundle (default: Nova Gain).
#[derive(Debug, Clone, Args)]
pub(crate) struct TestWrapperArgs {
    /// The plugin's folder among the plugin builds in the target directory.
    #[arg(long, default_value = "gain")]
    artifact_dir: String,
    /// Bundle name without extension.
    #[arg(long, default_value = "Nova Gain")]
    bundle: String,
    #[command(flatten)]
    backend: BackendArgs,
}

/// The checks load the builds of the default backends (native VST3, AU and standalone);
/// `--backend vst3=wrapper,au=wrapper,standalone=wrapper` loads clap-wrapper's instead.
pub(crate) fn run(config: &BuildConfig, args: &TestWrapperArgs) -> Result<()> {
    let TestWrapperArgs {
        artifact_dir,
        bundle,
        backend,
    } = args;
    let extension = if cfg!(target_os = "windows") {
        "vst3"
    } else if cfg!(target_os = "macos") {
        "component"
    } else {
        return Err("wrapper regression tests are supported on Windows and macOS".into());
    };

    // The plugin builder's target directory (CARGO_TARGET_DIR, build.target-dir), so
    // the test uses the same release artifact in local builds and shared CI caches.
    let target = nova_build_ops::cargo_target_dir(&config.root);
    let artifacts = target
        .join(&config.target_namespace)
        .join(artifact_dir)
        .join("nova");
    let defaults = Backends::default();
    // Native builds sit in a `native` folder beside the wrapper's.
    let backend_dir = |dir: PathBuf, backend: Backend| match backend {
        Backend::Native => dir.join("native"),
        Backend::Wrapper => dir,
    };
    let plugins = artifacts.join("plugins/release");
    let vst3_dir = backend_dir(plugins.clone(), backend.vst3().unwrap_or(defaults.vst3));
    let au_dir = backend_dir(plugins, backend.au().unwrap_or(defaults.au));
    let standalone_dir = backend_dir(
        artifacts.join("standalone/release"),
        backend.standalone().unwrap_or(defaults.standalone),
    );
    let plugin = if extension == "vst3" {
        vst3_dir.join(format!("{bundle}.vst3"))
    } else {
        au_dir.join(format!("{bundle}.{extension}"))
    };
    if !plugin.is_dir() {
        return Err(format!(
            "plugin bundle not found: {}. Run `cargo xtask build --release --target {}` first",
            plugin.display(),
            if extension == "component" {
                "au"
            } else {
                "vst3"
            }
        )
        .into());
    }

    let build = target.join("wrapper-regression-tests");
    let mut plugin_arg = OsString::from("-DNOVA_TEST_PLUGIN=");
    plugin_arg.push(&plugin);
    // The plugin's VST3 bundle (macOS; on Windows the plugin is the VST3) and standalone
    // app, when built: the tests for them run only then. Empty values clear what an
    // earlier configure cached.
    let artifact = |path: PathBuf| {
        if path.exists() {
            path.into_os_string()
        } else {
            OsString::new()
        }
    };
    let mut vst3_arg = OsString::from("-DNOVA_TEST_VST3=");
    if cfg!(target_os = "macos") {
        vst3_arg.push(artifact(vst3_dir.join(format!("{bundle}.vst3"))));
    }
    let mut standalone_arg = OsString::from("-DNOVA_TEST_STANDALONE=");
    standalone_arg.push(artifact(standalone_dir.join(
        if cfg!(target_os = "windows") {
            format!("{bundle} Standalone.exe")
        } else {
            format!("{bundle} Standalone.app")
        },
    )));
    run_command(
        Command::new("cmake")
            .arg("-S")
            .arg(config.wrapper_dir.join("tests"))
            .arg("-B")
            .arg(&build)
            .arg("-DCMAKE_BUILD_TYPE=Release")
            .arg(plugin_arg)
            .arg(vst3_arg)
            .arg(standalone_arg),
    )?;
    run_command(
        Command::new("cmake")
            .arg("--build")
            .arg(&build)
            .args(["--config", "Release"]),
    )?;
    run_command(Command::new("ctest").arg("--test-dir").arg(&build).args([
        "-C",
        "Release",
        // The AU tests can skip single checks while the rest pass: keep their SKIP
        // messages visible.
        "--verbose",
        "--output-on-failure",
        "--no-tests=error",
    ]))?;
    Ok(())
}
