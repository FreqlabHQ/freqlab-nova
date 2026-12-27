//! Typed build, bundle, install and validation operations.
//!
//! The task planner in `nova_cli::tasks` owns command parsing, workflow construction and
//! execution policy; this crate only provides the operations its tasks call.

#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "a command-line tool: the terminal is its output"
)]

use std::path::PathBuf;

use nova_workflow::TaskId;

mod commands;
mod console;
mod context;
mod error;
mod metadata;
mod paths;
pub mod process;
pub mod profile;
mod settings;
pub mod target_resolution;
pub mod targets;

pub use commands::{
    AaxValidatorConfig, BundleReport, BundledFormat, ClapValidatorConfig,
    ClapValidatorTestExclusion, ExternalValidatorConfig, InstallerReport, NoticesReport,
    PluginvalConfig, PluginvalRtcheck, REPORT_SCHEMA, RustPluginBuild, SkippedValidatorTest,
    Uninstalled, WrapperBuild, WrapperTarget, build_editor_helper, build_gui, build_host_helper,
    build_macos_universal_wrappers, build_native_aax, build_native_au, build_native_auv3,
    build_native_standalone, build_native_vst3, build_rust_plugin, build_wrapper_target,
    bundle_package, check_bundle_credentials, check_install_dir, clean, configure_wrapper,
    hot_reload_library, install_plugin_target, installed_rust_targets, launch, make_universal_clap,
    make_universal_native, package_clap, print_build_outputs, rebuild_hot_reload_library,
    reset_validation_report, retired_key_warning, run_codegen, sync_codegen, tool_command,
    uninstall_plugin_target, validate_plugin_target,
};
pub use context::{BuildContext, cargo_target_dir};
pub use error::{ErrorKind, OpsError};
pub use paths::file_name_problem;
pub use profile::BuildProfile;
pub use settings::{DOTENV_KEYS, Settings};
pub use target_resolution::{
    resolve_build_targets_from_metadata, resolve_plugin_targets_from_metadata,
};

/// The result of every operation in this crate.
pub type Result<T> = std::result::Result<T, OpsError>;

/// What a run acts on: the plugin workspace, the clap-wrapper build directory, and this
/// machine's settings.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct BuildConfig {
    /// The workspace root: where `Cargo.toml` and `.env` are.
    pub root: PathBuf,
    /// The Nova checkout: the clap-wrapper project and the licences bundles carry.
    pub nova_home: PathBuf,
    /// The clap-wrapper CMake project the VST3, AU and AAX wrappers are built from,
    /// `vendor/clap_wrapper_builder` in the Nova checkout (`CLAP_WRAPPER_DIR` overrides it
    /// per build).
    pub wrapper_dir: PathBuf,
    /// The folder under cargo's target directory that plugin builds go in (each plugin in
    /// its own [`WorkspacePackage::artifact_namespace`] below it).
    pub target_namespace: String,
    /// This machine's settings: the environment, and `.env`'s machine-local paths.
    pub settings: Settings,
}

impl BuildConfig {
    /// The configuration for the workspace at `root`, built with the Nova checkout at
    /// `nova_home`, with its `.env` read.
    ///
    /// # Errors
    ///
    /// `<root>/.env` exists but can't be read or doesn't parse.
    pub fn load(
        root: PathBuf,
        nova_home: PathBuf,
        target_namespace: impl Into<String>,
    ) -> Result<Self> {
        let settings = Settings::load(&root)?;
        Ok(Self {
            root,
            wrapper_dir: nova_home.join("vendor").join("clap_wrapper_builder"),
            nova_home,
            target_namespace: target_namespace.into(),
            settings,
        })
    }
}

/// A plugin package in the workspace: a crate in a `src-plugin` folder, with a `plugin.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspacePackage {
    /// The cargo package name.
    pub package_name: String,
    /// The plugin root's folder name, which keeps this plugin's build output apart from
    /// other plugins' under the target directory.
    pub artifact_namespace: String,
    /// The package's `Cargo.toml`.
    pub manifest_path: PathBuf,
    /// The folder holding `src-plugin` and `src-gui`.
    pub plugin_root: PathBuf,
    /// Whether the plugin hosts plugins (it depends on nova_plugin_host, directly or through
    /// nova_host_kit), so its bundles carry the helper that scans and runs them.
    pub hosts_plugins: bool,
    /// The crate the plugin reaches Nova's runtime through, whose features the build turns
    /// on for the standalone and AAX builds: `nova_plugin`, or the `nova` facade.
    pub runtime_crate: String,
    /// Whether the plugin opens sockets (it depends on nova_osc), which a sandboxed host
    /// must be told about.
    pub opens_sockets: bool,
    /// The Linux editor helper's manifest (`nova_webview_helper`, beside the `nova_webview`
    /// the plugin depends on), when the plugin has a WebView editor.
    pub editor_helper_manifest: Option<PathBuf>,
}

/// Where `nova install` puts bundles.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum InstallScope {
    /// Each format's usual place: the user's plugin folders, except where a format is
    /// installed system-wide only (AAX).
    #[default]
    Default,
    /// The current user's plugin folders.
    User,
    /// The machine's plugin folders, for every user.
    System,
}

/// Which installs `nova uninstall` removes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum UninstallScope {
    /// Both the user's and the system's.
    #[default]
    All,
    /// The current user's plugin folders.
    User,
    /// The machine's plugin folders.
    System,
}

/// Discovers plugin packages (crates with a `plugin.toml`) from workspace metadata, sorted
/// by name. The answer is cached per workspace root for the life of the process.
///
/// # Errors
///
/// - `cargo metadata` fails.
/// - A plugin's `plugin.toml` is missing or misplaced (an [`ErrorKind::Manifest`]), or a
///   `[bundle]` manifest's list of plugins can't be read.
/// - A `package.json` sits outside `<plugin-root>/src-gui`.
/// - The plugin tree can't be read.
pub fn discover_plugin_packages(config: &BuildConfig) -> Result<Vec<WorkspacePackage>> {
    context::available_packages(config)
}

/// Selects packages using the `-p/--package` and `--all` rules: every plugin package with
/// `all`, `package` as given (not checked), or else the workspace's only plugin package.
///
/// # Errors
///
/// - `package` and `all` are both given.
/// - `all` finds no plugin packages, or neither is given and the workspace has none or
///   more than one.
/// - Discovering the packages fails ([`discover_plugin_packages`]).
pub fn select_packages(
    config: &BuildConfig,
    package: Option<&str>,
    all: bool,
) -> Result<Vec<String>> {
    if all {
        if package.is_some() {
            return Err("--package and --all cannot be used together".into());
        }
        let packages = discover_plugin_packages(config)?
            .into_iter()
            .map(|package| package.package_name)
            .collect::<Vec<_>>();
        if packages.is_empty() {
            return Err("no plugin packages found in workspace members".into());
        }
        return Ok(packages);
    }
    if let Some(package) = package {
        return Ok(vec![package.to_string()]);
    }
    Ok(vec![select_single_package(config, None)?])
}

/// Selects exactly one package for commands that cannot act on many roots: `package` as
/// given (not checked), or else the workspace's only plugin package.
///
/// # Errors
///
/// Without `package`, the workspace has no plugin package or more than one, or discovering
/// them fails ([`discover_plugin_packages`]).
pub fn select_single_package(config: &BuildConfig, package: Option<&str>) -> Result<String> {
    if let Some(package) = package {
        return Ok(package.to_string());
    }
    let packages = discover_plugin_packages(config)?;
    match packages.as_slice() {
        [] => Err("no plugin packages found in workspace members".into()),
        [package] => Ok(package.package_name.clone()),
        _ => {
            let packages = packages
                .iter()
                .map(|package| package.package_name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            Err(
                format!("multiple plugin packages found: {packages}. Use -p <PACKAGE> or --all.")
                    .into(),
            )
        }
    }
}

/// A stable per-package task ID (`<package>:<suffix>`).
pub fn package_task_id(ctx: &BuildContext, suffix: &str) -> TaskId {
    TaskId::new(format!("{}:{suffix}", ctx.package_name))
}
