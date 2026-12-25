//! The project a command acts on and the plugin package it selects.

use std::path::{Path, PathBuf};

use nova_build_ops::{BuildConfig, BuildContext, BuildProfile, WorkspacePackage};
use nova_cli::errors::{CliError, CliResult, ErrorCode, classify};
use nova_cli::project::{nova_home, project_root};
use nova_cli::tasks;

/// The build configuration for the project at or above `start`.
pub(crate) fn task_config(start: &Path) -> CliResult<BuildConfig> {
    let home = nova_home()?;
    let root = project_root(start)?;
    tasks::config(root, home).map_err(|error| classify(ErrorCode::Internal, error))
}

/// The package named `name` among the `discovered` plugin packages.
pub(crate) fn find_package<'a>(
    discovered: &'a [WorkspacePackage],
    name: &str,
) -> CliResult<&'a WorkspacePackage> {
    discovered
        .iter()
        .find(|candidate| candidate.package_name == name)
        .ok_or_else(|| {
            CliError::new(
                ErrorCode::ProjectNotFound,
                format!("no plugin package {name}"),
            )
        })
}

/// A plugin package and what its plugin.toml says about it.
pub(crate) struct PluginPackage {
    /// The cargo package name.
    pub(crate) package: String,
    /// The plugin's folder: `src-plugin` and `src-gui` are in it.
    pub(crate) root: PathBuf,
    /// The folder under the target directory the package builds into.
    pub(crate) namespace: String,
    /// The first plugin's ID and name (a `[bundle]` stands here for its first plugin).
    pub(crate) id: String,
    pub(crate) name: String,
}

impl PluginPackage {
    /// The selected package (`-p`, or the workspace's only plugin).
    pub(crate) fn select(config: &BuildConfig, package: Option<&str>) -> CliResult<Self> {
        let name = nova_build_ops::select_single_package(config, package)
            .map_err(|error| classify(ErrorCode::ProjectNotFound, error))?;
        let discovered = nova_build_ops::discover_plugin_packages(config)
            .map_err(|error| classify(ErrorCode::ProjectNotFound, error))?;
        let found = find_package(&discovered, &name)?.clone();
        let manifest_path = found.plugin_root.join("src-plugin").join("plugin.toml");
        // A missing file is an I/O error, not ManifestInvalid.
        std::fs::metadata(&manifest_path)?;
        let manifest = nova_manifest::CrateManifest::read(&manifest_path)
            .map_err(|error| CliError::new(ErrorCode::ManifestInvalid, error.to_string()))?;
        let first = manifest.first();
        Ok(Self {
            package: found.package_name,
            root: found.plugin_root,
            namespace: found.artifact_namespace,
            id: first.plugin.id.clone(),
            name: first.plugin.name.clone(),
        })
    }

    pub(crate) fn manifest_path(&self) -> PathBuf {
        self.root.join("src-plugin").join("plugin.toml")
    }

    /// The editor's folder; an error for a plugin without one.
    pub(crate) fn gui_dir(&self) -> CliResult<PathBuf> {
        let gui = self.root.join("src-gui");
        if !gui.join("package.json").exists() {
            return Err(CliError::new(
                ErrorCode::ProjectNotFound,
                format!(
                    "{} has no editor (src-gui/package.json)",
                    self.root.display()
                ),
            ));
        }
        Ok(gui)
    }

    /// The built `.clap` bundle, where the build puts it.
    pub(crate) fn clap_bundle(&self, config: &BuildConfig, release: bool) -> CliResult<PathBuf> {
        let ctx = BuildContext::new(config, &self.package)
            .map_err(|error| classify(ErrorCode::Internal, error))?;
        Ok(ctx.clap_bundle(BuildProfile::from_release(release)))
    }
}
