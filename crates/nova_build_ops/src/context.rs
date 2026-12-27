use std::{
    fs,
    path::{Path, PathBuf},
};

use cargo_metadata::MetadataCommand;

use crate::BuildProfile;
use crate::metadata::{PluginMetadata, PluginProductMetadata};
use crate::targets::Auv3Platform;
use crate::targets::Platform;
use crate::targets::PluginFormat;
use crate::targets::WindowsArch;
use crate::{BuildConfig, Result, Settings, WorkspacePackage};

/// One plugin package's build: where its sources and output are, what plugin.toml says,
/// and this run's choices (backends, features, symbols, AUv3 platform).
#[derive(Debug)]
pub struct BuildContext {
    pub(crate) root: PathBuf,
    /// The cargo package name.
    pub package_name: String,
    pub(crate) plugin_root: PathBuf,
    pub(crate) manifest_path: PathBuf,
    /// The platform this run builds on and for.
    pub platform: Platform,
    pub(crate) target_dir: PathBuf,
    /// The Nova checkout ([`BuildConfig::nova_home`]).
    pub(crate) nova_home: PathBuf,
    pub(crate) wrapper_dir: PathBuf,
    pub(crate) settings: Settings,
    pub(crate) metadata: PluginMetadata,
    pub(crate) cargo_features: Vec<String>,
    /// `nova build --symbols`: release binaries keep their symbols beside them (dSYM,
    /// `.debug`, PDB) before they are stripped.
    pub(crate) symbols: bool,
    /// The CPU of a Windows build (`NOVA_WINDOWS_ARCH`); x64 elsewhere, where it's unused.
    pub(crate) windows_arch: WindowsArch,
    /// What builds the VST3: plugin.toml `[build] backends`, or `nova build --backend`.
    pub(crate) vst3_backend: nova_manifest::Backend,
    /// What builds the AU: plugin.toml `[build] backends`, or `nova build --backend au=...`.
    pub(crate) au_backend: nova_manifest::Backend,
    /// What builds the standalone app: plugin.toml `[build] backends`, or `nova build
    /// --backend standalone=...`.
    pub(crate) standalone_backend: nova_manifest::Backend,
    /// What builds the AAX: plugin.toml `[build] backends`, or `nova build --backend
    /// aax=...`.
    pub(crate) aax_backend: nova_manifest::Backend,
    /// The plugin hosts plugins: its bundles carry the helper that scans and runs them.
    pub(crate) hosts_plugins: bool,
    /// The Linux editor helper's manifest, when the plugin has a WebView editor.
    pub(crate) editor_helper_manifest: Option<PathBuf>,
    /// The plugin opens sockets (it depends on nova_osc).
    pub(crate) opens_sockets: bool,
    /// `nova_plugin` or the `nova` facade: where the `standalone` and `aax` features are.
    pub(crate) runtime_crate: String,
    /// The Apple platform an AUv3 build is for (`nova build -t auv3 --platform ...`).
    pub(crate) auv3_platform: Auv3Platform,
}

impl BuildContext {
    /// The context for `package_name` in `config`'s workspace, with its plugin.toml read
    /// and the backends it names.
    ///
    /// # Errors
    ///
    /// - Discovering the workspace's plugin packages fails
    ///   ([`discover_plugin_packages`](crate::discover_plugin_packages)), or none is named
    ///   `package_name`.
    /// - This platform isn't supported, or on Windows `NOVA_WINDOWS_ARCH` is invalid
    ///   ([`WindowsArch::parse`]).
    /// - plugin.toml can't be read or fails to validate.
    pub fn new(config: &BuildConfig, package_name: &str) -> Result<Self> {
        let package = find_package(config, package_name)?;
        // The target root may be redirected (CARGO_TARGET_DIR, build.target-dir) to a
        // shared cache in workspaces or CI; cargo's own answer keeps detection consistent.
        let target_root = cargo_target_dir(&config.root);
        let platform = Platform::detect()?;
        let windows_arch = if platform == Platform::Windows {
            WindowsArch::parse(std::env::var(WindowsArch::ENV).ok().as_deref())?
        } else {
            WindowsArch::X64
        };
        // Each plugin has its own cargo and CMake output tree: wrapper projects have fixed
        // target names, so plugins sharing one would overwrite each other's artifacts.
        let mut target_dir = target_root
            .join(&config.target_namespace)
            .join(&package.artifact_namespace);
        if let Some(namespace) = windows_arch.output_namespace() {
            target_dir = target_dir.join(namespace);
        }
        // CLAP_WRAPPER_DIR lets wrapper developers point the build at another
        // clap_wrapper_builder checkout.
        let wrapper_dir = std::env::var_os("CLAP_WRAPPER_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| config.wrapper_dir.clone());
        let metadata = PluginMetadata::read_discovered(&package.manifest_path)?;

        let vst3_backend = metadata.backends.vst3;
        let au_backend = metadata.backends.au;
        let standalone_backend = metadata.backends.standalone;
        let aax_backend = metadata.backends.aax;
        Ok(Self {
            root: config.root.clone(),
            package_name: package.package_name,
            plugin_root: package.plugin_root,
            manifest_path: package.manifest_path,
            platform,
            target_dir,
            nova_home: config.nova_home.clone(),
            wrapper_dir,
            settings: config.settings.clone(),
            metadata,
            cargo_features: Vec::new(),
            symbols: false,
            windows_arch,
            vst3_backend,
            au_backend,
            standalone_backend,
            aax_backend,
            hosts_plugins: package.hosts_plugins,
            editor_helper_manifest: package.editor_helper_manifest,
            opens_sockets: package.opens_sockets,
            runtime_crate: package.runtime_crate,
            auv3_platform: Auv3Platform::Macos,
        })
    }

    /// The Apple platform of this run's AUv3 build (`nova build --platform ios`).
    pub fn with_auv3_platform(mut self, platform: Auv3Platform) -> Self {
        self.auv3_platform = platform;
        self
    }

    /// The Apple platform of this run's AUv3 build; macOS unless set.
    pub fn auv3_platform(&self) -> Auv3Platform {
        self.auv3_platform
    }

    /// Overrides plugin.toml's VST3 backend for this run (`nova build --backend vst3=...`).
    pub fn with_vst3_backend(mut self, backend: Option<nova_manifest::Backend>) -> Self {
        if let Some(backend) = backend {
            self.vst3_backend = backend;
        }
        self
    }

    /// What builds the VST3 in this run: plugin.toml's choice unless overridden.
    pub fn vst3_backend(&self) -> nova_manifest::Backend {
        self.vst3_backend
    }

    /// Overrides plugin.toml's AU backend for this run (`nova build --backend au=...`).
    pub fn with_au_backend(mut self, backend: Option<nova_manifest::Backend>) -> Self {
        if let Some(backend) = backend {
            self.au_backend = backend;
        }
        self
    }

    /// What builds the AU in this run: plugin.toml's choice unless overridden.
    pub fn au_backend(&self) -> nova_manifest::Backend {
        self.au_backend
    }

    /// Overrides plugin.toml's standalone backend for this run (`nova build --backend
    /// standalone=...`).
    pub fn with_standalone_backend(mut self, backend: Option<nova_manifest::Backend>) -> Self {
        if let Some(backend) = backend {
            self.standalone_backend = backend;
        }
        self
    }

    /// What builds the standalone app in this run: plugin.toml's choice unless overridden.
    pub fn standalone_backend(&self) -> nova_manifest::Backend {
        self.standalone_backend
    }

    /// Overrides plugin.toml's AAX backend for this run (`nova build --backend aax=...`).
    pub fn with_aax_backend(mut self, backend: Option<nova_manifest::Backend>) -> Self {
        if let Some(backend) = backend {
            self.aax_backend = backend;
        }
        self
    }

    /// What builds the AAX in this run: plugin.toml's choice unless overridden.
    pub fn aax_backend(&self) -> nova_manifest::Backend {
        self.aax_backend
    }

    /// Whether the plugin hosts plugins, so `nova build` puts the helper that scans and runs
    /// them in its bundles.
    pub fn hosts_plugins(&self) -> bool {
        self.hosts_plugins
    }

    /// Whether this build embeds the Linux editor helper: a Linux build of a plugin with a
    /// WebView editor.
    pub fn needs_editor_helper(&self) -> bool {
        self.platform == Platform::Linux && self.editor_helper_manifest.is_some()
    }

    /// Whether a sandbox must allow the plugin outgoing connections: WebKit needs them to
    /// show a web editor at all, and a plugin that opens sockets needs them for itself.
    pub(crate) fn needs_network_client(&self) -> bool {
        self.opens_sockets || self.metadata.has_web_editor()
    }

    pub(crate) fn editor_helper_manifest(&self) -> Option<&std::path::Path> {
        self.editor_helper_manifest.as_deref()
    }

    /// A feature of the plugin's runtime crate, for `cargo --features`
    /// (`nova_plugin/standalone`, or `nova/standalone` through the facade).
    pub(crate) fn runtime_feature(&self, feature: &str) -> String {
        format!("{}/{feature}", self.runtime_crate)
    }

    /// Enables Cargo features when building the plugin crate. They apply to both the dynamic
    /// and static libraries, so wrapper formats built from the static library get the same
    /// ones as the CLAP bundle.
    pub fn with_cargo_features(mut self, features: Vec<String>) -> Self {
        self.cargo_features = features;
        self
    }

    /// Keeps release binaries' symbols beside the bundles (a dSYM on macOS, a `.debug`
    /// file on Linux, the PDB on Windows) for symbolicating crash reports. The binaries
    /// themselves are stripped either way.
    pub fn with_symbols(mut self, symbols: bool) -> Self {
        self.symbols = symbols;
        self
    }

    /// The editor's web project: `<plugin-root>/src-gui`.
    pub fn gui_dir(&self) -> PathBuf {
        self.plugin_root.join("src-gui")
    }

    /// The plugin's root folder, holding `src-plugin` and its distribution output.
    pub fn plugin_root(&self) -> &Path {
        &self.plugin_root
    }

    /// plugin.toml's public formats: the ones a release ships.
    pub fn public_plugin_formats(&self) -> impl Iterator<Item = PluginFormat> + '_ {
        self.metadata.public_formats()
    }

    /// Whether release bundles carry each plugin's standalone app (plugin.toml
    /// `ship_standalone`).
    pub fn ships_standalone(&self) -> bool {
        self.metadata.ship_standalone
    }

    /// The plugin package's `Cargo.toml`.
    pub fn plugin_manifest(&self) -> PathBuf {
        self.manifest_path.clone()
    }

    /// Where cargo puts this plugin's `profile` build: its own target directory, with the
    /// Windows ARM64 triple when building for that.
    pub fn cargo_profile_dir(&self, profile: BuildProfile) -> PathBuf {
        self.cargo_output_dir(&self.target_dir, profile)
    }

    /// Where cargo puts `profile`'s output under `target_dir`: `<target_dir>/<profile>`, or
    /// `<target_dir>/<triple>/<profile>` when building for another target.
    pub(crate) fn cargo_output_dir(&self, target_dir: &Path, profile: BuildProfile) -> PathBuf {
        match self.windows_arch.rust_target() {
            Some(triple) => target_dir.join(triple).join(profile.cargo_dir()),
            None => target_dir.join(profile.cargo_dir()),
        }
    }

    /// Nova's own output (bundles, standalone apps, CMake trees, validation results), kept
    /// apart from cargo's profile directories in the same target directory.
    pub fn nova_dir(&self) -> PathBuf {
        self.target_dir.join("nova")
    }

    /// Where the built plugin bundles go: `nova/plugins/<profile>`.
    pub fn plugins_dir(&self, profile: BuildProfile) -> PathBuf {
        self.nova_dir().join("plugins").join(profile.artifact_dir())
    }

    /// The CMake build tree for `purpose` (a format or tool) and `profile`:
    /// `nova/cmake/<purpose>-<profile>`.
    pub fn cmake_dir(&self, purpose: &str, profile: BuildProfile) -> PathBuf {
        // Short and stable: a hashed path would dodge Windows path length limits but change
        // between runs, breaking launch.json paths and debugging.
        self.nova_dir()
            .join("cmake")
            .join(format!("{purpose}-{}", profile.cmake_suffix()))
    }

    /// Where the standalone apps of the selected backend go. The native ones have a folder
    /// of their own, so both builds can sit side by side for comparison.
    pub fn standalone_dir(&self, profile: BuildProfile) -> PathBuf {
        let dir = self
            .nova_dir()
            .join("standalone")
            .join(profile.artifact_dir());
        match self.standalone_backend {
            nova_manifest::Backend::Native => dir.join("native"),
            nova_manifest::Backend::Wrapper => dir,
        }
    }

    /// Where the AUv3 container app goes: `nova/auv3/<profile>/<platform>/`.
    pub fn auv3_dir(&self, profile: BuildProfile) -> PathBuf {
        self.nova_dir()
            .join("auv3")
            .join(profile.artifact_dir())
            .join(self.auv3_platform.dir_name())
    }

    /// The AUv3 container app, with the extension in its `PlugIns`.
    pub fn auv3_app(&self, profile: BuildProfile) -> PathBuf {
        self.auv3_dir(profile)
            .join(format!("{}.app", self.metadata.bundle_name))
    }

    /// The CLAP bundle (every plugin of a bundle manifest is in it).
    pub fn clap_bundle(&self, profile: BuildProfile) -> PathBuf {
        self.plugins_dir(profile)
            .join(self.metadata.clap_bundle_name())
    }

    /// The VST3 bundle of the selected backend. The native one has a folder of its own,
    /// so both builds can sit side by side for comparison; they register the same class
    /// IDs, so only one may be installed.
    pub fn vst3_bundle(&self, profile: BuildProfile) -> PathBuf {
        let dir = self.plugins_dir(profile);
        match self.vst3_backend {
            nova_manifest::Backend::Native => dir.join("native"),
            nova_manifest::Backend::Wrapper => dir,
        }
        .join(self.metadata.vst3_bundle_name())
    }

    /// The AAX bundle of the selected backend. The native one has a folder of its own, as
    /// the native VST3 does; both register the same plug-in IDs, so only one may be
    /// installed.
    pub fn aax_bundle(&self, profile: BuildProfile) -> PathBuf {
        let dir = self.plugins_dir(profile);
        match self.aax_backend {
            nova_manifest::Backend::Native => dir.join("native"),
            nova_manifest::Backend::Wrapper => dir,
        }
        .join(self.metadata.aax_bundle_name())
    }

    /// The AU bundle of the selected backend (every plugin's component is in it). The
    /// native one has a folder of its own, as the native VST3 does; both builds register
    /// the same AU codes, so only one may be installed.
    pub fn au_bundle(&self, profile: BuildProfile) -> PathBuf {
        let dir = self.plugins_dir(profile);
        match self.au_backend {
            nova_manifest::Backend::Native => dir.join("native"),
            nova_manifest::Backend::Wrapper => dir,
        }
        .join(self.metadata.au_bundle_name())
    }

    pub(crate) fn standalone_artifact_for(
        &self,
        profile: BuildProfile,
        plugin: &PluginProductMetadata,
    ) -> PathBuf {
        // Each plugin of a bundle names its own app (plugin.toml `standalone_name`), so a
        // bundle of several has several apps to launch.
        let filename = match self.platform {
            Platform::Macos => format!("{}.app", plugin.standalone_name),
            Platform::Windows => format!("{}.exe", plugin.standalone_name),
            Platform::Linux => plugin.standalone_name.clone(),
        };
        self.standalone_dir(profile).join(filename)
    }

    pub(crate) fn dynamic_library(&self, profile: BuildProfile) -> PathBuf {
        self.cargo_profile_dir(profile).join(
            self.platform
                .dynamic_library_name(&self.metadata.package_name),
        )
    }
}

#[cfg(test)]
impl BuildContext {
    /// A context rooted at `root` with the test metadata, reading nothing from disk.
    pub(crate) fn for_tests(root: &Path, platform: Platform) -> Self {
        let metadata = crate::metadata::tests::metadata();
        Self {
            root: root.to_path_buf(),
            package_name: metadata.package_name.clone(),
            plugin_root: root.to_path_buf(),
            manifest_path: root.join("Cargo.toml"),
            platform,
            target_dir: root.join("target"),
            nova_home: root.to_path_buf(),
            wrapper_dir: root.join("wrapper"),
            settings: Settings::default(),
            metadata,
            cargo_features: Vec::new(),
            symbols: false,
            windows_arch: WindowsArch::X64,
            vst3_backend: nova_manifest::Backend::Wrapper,
            au_backend: nova_manifest::Backend::Wrapper,
            standalone_backend: nova_manifest::Backend::Wrapper,
            aax_backend: nova_manifest::Backend::Wrapper,
            hosts_plugins: false,
            editor_helper_manifest: None,
            opens_sockets: false,
            runtime_crate: "nova_plugin".to_string(),
            auv3_platform: Auv3Platform::Macos,
        }
    }
}

/// The workspace's cargo target directory, as cargo resolves it:
/// `CARGO_TARGET_DIR`, `build.target-dir` in `.cargo/config.toml`, or `<root>/target`.
/// Asked once per root (`cargo metadata --no-deps`) and cached; falls back to
/// `CARGO_TARGET_DIR` or `<root>/target` if cargo can't answer.
pub fn cargo_target_dir(root: &Path) -> PathBuf {
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<Vec<(PathBuf, PathBuf)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(Vec::new()));
    if let Some((_, target)) = cache
        .lock()
        .ok()
        .and_then(|entries| entries.iter().find(|(key, _)| key == root).cloned())
    {
        return target;
    }
    let target = MetadataCommand::new()
        .manifest_path(root.join("Cargo.toml"))
        .no_deps()
        .exec()
        .map(|metadata| metadata.target_directory.into_std_path_buf())
        .unwrap_or_else(|_| {
            let fallback = std::env::var_os("CARGO_TARGET_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| root.join("target"));
            if fallback.is_relative() {
                root.join(fallback)
            } else {
                fallback
            }
        });
    if let Ok(mut entries) = cache.lock() {
        entries.push((root.to_path_buf(), target.clone()));
    }
    target
}

/// The plugin packages of the workspace at `config.root`. `cargo metadata` and the
/// layout walk run once per root in a process: a command asks several times (selecting
/// the package, then building its context), and the workspace doesn't change under it.
pub(crate) fn available_packages(config: &BuildConfig) -> Result<Vec<WorkspacePackage>> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    type PackagesByRoot = HashMap<PathBuf, Vec<WorkspacePackage>>;
    static CACHE: OnceLock<Mutex<PackagesByRoot>> = OnceLock::new();
    let cache = CACHE.get_or_init(Mutex::default);
    if let Some(packages) = cache
        .lock()
        .ok()
        .and_then(|roots| roots.get(&config.root).cloned())
    {
        return Ok(packages);
    }
    let packages = available_packages_at_root(&config.root)?;
    if let Ok(mut roots) = cache.lock() {
        roots.insert(config.root.clone(), packages.clone());
    }
    Ok(packages)
}

pub(crate) fn available_packages_at_root(root: &std::path::Path) -> Result<Vec<WorkspacePackage>> {
    let metadata = MetadataCommand::new()
        .manifest_path(root.join("Cargo.toml"))
        .exec()?;

    let mut packages = Vec::new();
    let hosting_crate = crate::commands::HOSTING_CRATE;
    for package in metadata.workspace_packages() {
        let manifest_path = package.manifest_path.clone().into_std_path_buf();
        let Some((package_dir, plugin_root)) = plugin_layout_from_manifest(&manifest_path)? else {
            continue;
        };
        let artifact_namespace = plugin_root
            .file_name()
            .ok_or_else(|| {
                format!(
                    "failed to derive artifact namespace from plugin root: {}",
                    plugin_root.display()
                )
            })?
            .to_string_lossy()
            .into_owned();
        validate_plugin_layout(&package_dir, &plugin_root)?;
        packages.push(WorkspacePackage {
            package_name: package.name.clone(),
            artifact_namespace,
            manifest_path,
            plugin_root,
            hosts_plugins: depends_on(&metadata, &package.id, hosting_crate),
            opens_sockets: depends_on(&metadata, &package.id, SOCKETS_CRATE),
            runtime_crate: runtime_crate(package).to_string(),
            editor_helper_manifest: editor_helper_manifest(&metadata, &package.id),
        });
    }
    packages.sort_by(|a, b| a.package_name.cmp(&b.package_name));
    Ok(packages)
}

/// The crate `package` reaches Nova's runtime through: `nova_plugin` when it depends on it
/// directly, else the `nova` facade when it depends on that, else `nova_plugin`.
fn runtime_crate(package: &cargo_metadata::Package) -> &'static str {
    let direct = |name: &str| {
        package.dependencies.iter().any(|dependency| {
            dependency.name == name && dependency.kind == cargo_metadata::DependencyKind::Normal
        })
    };
    if !direct(RUNTIME_CRATE) && direct(FACADE_CRATE) {
        FACADE_CRATE
    } else {
        RUNTIME_CRATE
    }
}

/// The Linux editor helper's manifest, when `package` has a WebView editor (it depends on
/// `nova_webview`): the helper's crate is `nova_webview`'s sibling in the Nova checkout.
fn editor_helper_manifest(
    metadata: &cargo_metadata::Metadata,
    package: &cargo_metadata::PackageId,
) -> Option<PathBuf> {
    let webview = normal_dependencies(metadata, package)
        .into_iter()
        .find(|id| metadata[id].name.as_str() == "nova_webview")?;
    let manifest = metadata[&webview]
        .manifest_path
        .parent()?
        .parent()?
        .join(crate::commands::EDITOR_HELPER_PACKAGE)
        .join("Cargo.toml")
        .into_std_path_buf();
    manifest.is_file().then_some(manifest)
}

/// The crate a plugin opens sockets through (OSC over UDP).
const SOCKETS_CRATE: &str = "nova_osc";
const RUNTIME_CRATE: &str = "nova_plugin";
const FACADE_CRATE: &str = "nova";

/// Whether `package` depends on the crate named `name`, directly or not, as a normal
/// dependency (not only to build or test).
fn depends_on(
    metadata: &cargo_metadata::Metadata,
    package: &cargo_metadata::PackageId,
    name: &str,
) -> bool {
    normal_dependencies(metadata, package)
        .iter()
        .any(|id| metadata[id].name.as_str() == name)
}

/// Every package `package` depends on, directly or not, as a normal dependency (not only to
/// build or test); `package` itself left out. Empty without a resolve graph.
pub(crate) fn normal_dependencies(
    metadata: &cargo_metadata::Metadata,
    package: &cargo_metadata::PackageId,
) -> std::collections::BTreeSet<cargo_metadata::PackageId> {
    let mut seen = std::collections::BTreeSet::new();
    let Some(resolve) = &metadata.resolve else {
        return seen;
    };
    let nodes: std::collections::HashMap<_, _> =
        resolve.nodes.iter().map(|node| (&node.id, node)).collect();
    let mut pending = vec![package.clone()];
    while let Some(id) = pending.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some(node) = nodes.get(&id) else {
            continue;
        };
        for dependency in &node.deps {
            let normal = dependency
                .dep_kinds
                .iter()
                .any(|kind| kind.kind == cargo_metadata::DependencyKind::Normal);
            if normal {
                pending.push(dependency.pkg.clone());
            }
        }
    }
    seen.remove(package);
    seen
}

fn plugin_layout_from_manifest(
    manifest_path: &std::path::Path,
) -> Result<Option<(PathBuf, PathBuf)>> {
    let package_dir = manifest_path
        .parent()
        .ok_or_else(|| {
            format!(
                "failed to derive package dir from manifest path: {}",
                manifest_path.display()
            )
        })?
        .to_path_buf();
    // A `src-plugin` folder marks a plugin package, not plugin.toml: a missing or
    // misplaced plugin.toml must be an error, not a package skipped.
    if package_dir.file_name().and_then(|name| name.to_str()) != Some("src-plugin") {
        return Ok(None);
    }
    let plugin_root = package_dir
        .parent()
        .ok_or_else(|| {
            format!(
                "failed to derive plugin root from manifest path: {}",
                manifest_path.display()
            )
        })?
        .to_path_buf();
    Ok(Some((package_dir, plugin_root)))
}

fn find_package(config: &BuildConfig, package_name: &str) -> Result<WorkspacePackage> {
    let packages = available_packages(config)?;
    for package in &packages {
        if package.package_name == package_name {
            return Ok(package.clone());
        }
    }
    let available = packages
        .iter()
        .map(|package| package.package_name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    if available.is_empty() {
        Err(format!("unknown plugin package: {package_name}").into())
    } else {
        Err(format!("unknown plugin package: {package_name}. Available: {available}").into())
    }
}

fn validate_plugin_layout(
    package_dir: &std::path::Path,
    plugin_root: &std::path::Path,
) -> Result<()> {
    let expected_manifest = package_dir.join(nova_manifest::NOVA_MANIFEST_FILE);
    // A `[bundle]` plugin.toml lists its plugins, each with a plugin.toml in
    // its own directory next to it.
    let expected_manifests = if expected_manifest.is_file() {
        nova_manifest::bundle::manifest_files(&expected_manifest).map_err(crate::error::manifest)?
    } else {
        vec![expected_manifest.clone()]
    };
    let mut detected_manifests = Vec::new();
    collect_plugin_manifests(plugin_root, &mut detected_manifests)?;
    detected_manifests.sort();
    let misplaced_manifests = detected_manifests
        .iter()
        .filter(|path| !expected_manifests.contains(path))
        .collect::<Vec<_>>();
    if !misplaced_manifests.is_empty() {
        let detected = misplaced_manifests
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(crate::error::manifest(format!(
            "plugin manifest must exist only at {}; found manifest at {detected}",
            expected_manifest.display()
        )));
    }
    if !expected_manifest.is_file() {
        return Err(crate::error::manifest(format!(
            "plugin manifest must exist at {}, but no manifest was found there",
            expected_manifest.display()
        )));
    }

    let root_package_json = plugin_root.join("package.json");
    // A project made by `nova new` is its own workspace: the plugin root is
    // also the pnpm workspace root, and its package.json is the workspace's, not a
    // misplaced editor package.
    let is_workspace_root = plugin_root.join("pnpm-workspace.yaml").is_file();
    if root_package_json.exists() && !is_workspace_root {
        return Err(format!(
            "plugin frontend package must live at <plugin-root>/src-gui/package.json, but found {}",
            root_package_json.display()
        )
        .into());
    }

    let nested_package_json = package_dir.join("src-gui").join("package.json");
    if nested_package_json.exists() {
        return Err(format!(
            "plugin frontend package must live at <plugin-root>/src-gui/package.json, but found {}",
            nested_package_json.display()
        )
        .into());
    }

    Ok(())
}

fn collect_plugin_manifests(
    directory: &std::path::Path,
    manifests: &mut Vec<PathBuf>,
) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            // Generated dependency and build trees are not plugin source layout and can
            // contain unrelated fixtures; avoiding them also keeps discovery bounded.
            let generated = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| matches!(name, ".git" | "target" | "node_modules" | ".build"));
            if !generated {
                collect_plugin_manifests(&path, manifests)?;
            }
        } else if file_type.is_file()
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name == nova_manifest::NOVA_MANIFEST_FILE)
        {
            manifests.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{available_packages_at_root, plugin_layout_from_manifest, validate_plugin_layout};

    #[test]
    fn the_runtime_crate_is_the_one_the_plugin_names() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let packages = available_packages_at_root(&root).unwrap();
        let runtime = |name: &str| {
            packages
                .iter()
                .find(|package| package.package_name == name)
                .map(|package| package.runtime_crate.clone())
        };
        assert_eq!(runtime("nova_gain").as_deref(), Some("nova"));
        // The widener names Nova's crates themselves.
        assert_eq!(runtime("nova_widener").as_deref(), Some("nova_plugin"));
    }

    #[test]
    fn every_plugin_in_this_workspace_has_names_that_are_file_names() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for package in available_packages_at_root(&root).unwrap() {
            crate::metadata::PluginMetadata::read_discovered(&package.manifest_path)
                .unwrap_or_else(|error| panic!("{}: {error}", package.package_name));
        }
    }

    #[test]
    fn accepts_conventional_plugin_layout() {
        let root = temp_dir("conventional");
        let plugin_root = root.join("plugins").join("gain");
        let package_dir = plugin_root.join("src-plugin");
        fs::create_dir_all(&package_dir).unwrap();
        fs::write(package_dir.join("plugin.toml"), "").unwrap();

        validate_plugin_layout(&package_dir, &plugin_root).unwrap();
    }

    #[test]
    fn accepts_the_plugin_manifests_a_bundle_lists_and_nothing_else() {
        let root = temp_dir("bundle-layout");
        let plugin_root = root.join("plugins").join("pair");
        let package_dir = plugin_root.join("src-plugin");
        fs::create_dir_all(package_dir.join("trim")).unwrap();
        fs::create_dir_all(package_dir.join("balance")).unwrap();
        fs::write(
            package_dir.join("plugin.toml"),
            "schema = 1\n[bundle]\nname = \"Pair\"\nid = \"com.test.pair\"\nplugins = [\"trim\", \"balance\"]\n",
        )
        .unwrap();
        fs::write(package_dir.join("trim").join("plugin.toml"), "").unwrap();
        fs::write(package_dir.join("balance").join("plugin.toml"), "").unwrap();
        validate_plugin_layout(&package_dir, &plugin_root).unwrap();

        // A plugin.toml in a directory the bundle doesn't list is still misplaced.
        fs::create_dir_all(package_dir.join("stray")).unwrap();
        let stray = package_dir.join("stray").join("plugin.toml");
        fs::write(&stray, "").unwrap();
        let error = validate_plugin_layout(&package_dir, &plugin_root)
            .unwrap_err()
            .to_string();
        assert!(error.contains(&stray.display().to_string()), "{error}");
    }

    #[test]
    fn rejects_missing_plugin_manifest() {
        let root = temp_dir("missing-plugin-manifest");
        let plugin_root = root.join("plugins").join("gain");
        let package_dir = plugin_root.join("src-plugin");
        fs::create_dir_all(&package_dir).unwrap();

        let error = validate_plugin_layout(&package_dir, &plugin_root)
            .unwrap_err()
            .to_string();

        assert!(error.contains(&package_dir.join("plugin.toml").display().to_string()));
        assert!(error.contains("no manifest was found"));
    }

    #[test]
    fn rejects_plugin_manifest_at_plugin_root() {
        let root = temp_dir("manifest-at-plugin-root");
        let plugin_root = root.join("plugins").join("gain");
        let package_dir = plugin_root.join("src-plugin");
        fs::create_dir_all(&package_dir).unwrap();
        fs::write(package_dir.join("plugin.toml"), "").unwrap();
        let detected_manifest = plugin_root.join("plugin.toml");
        fs::write(&detected_manifest, "").unwrap();

        let error = validate_plugin_layout(&package_dir, &plugin_root)
            .unwrap_err()
            .to_string();

        assert!(error.contains(&package_dir.join("plugin.toml").display().to_string()));
        assert!(error.contains(&detected_manifest.display().to_string()));
    }

    #[test]
    fn rejects_plugin_manifest_in_other_directory() {
        let root = temp_dir("manifest-in-other-directory");
        let plugin_root = root.join("plugins").join("gain");
        let package_dir = plugin_root.join("src-plugin");
        let other_dir = plugin_root.join("other-directory");
        fs::create_dir_all(&package_dir).unwrap();
        fs::create_dir_all(&other_dir).unwrap();
        let detected_manifest = other_dir.join("plugin.toml");
        fs::write(&detected_manifest, "").unwrap();

        let error = validate_plugin_layout(&package_dir, &plugin_root)
            .unwrap_err()
            .to_string();

        assert!(error.contains(&package_dir.join("plugin.toml").display().to_string()));
        assert!(error.contains(&detected_manifest.display().to_string()));
    }

    #[test]
    fn manifest_layout_errors_are_typed_but_frontend_layout_errors_are_not() {
        use crate::ErrorKind;
        let root = temp_dir("typed-layout-errors");
        let plugin_root = root.join("plugins").join("gain");
        let package_dir = plugin_root.join("src-plugin");
        fs::create_dir_all(&package_dir).unwrap();
        let missing = validate_plugin_layout(&package_dir, &plugin_root).unwrap_err();
        assert_eq!(missing.kinds(), [ErrorKind::Manifest]);

        fs::write(package_dir.join("plugin.toml"), "").unwrap();
        fs::write(plugin_root.join("plugin.toml"), "").unwrap();
        let misplaced = validate_plugin_layout(&package_dir, &plugin_root).unwrap_err();
        assert_eq!(misplaced.kinds(), [ErrorKind::Manifest]);

        fs::remove_file(plugin_root.join("plugin.toml")).unwrap();
        fs::write(plugin_root.join("package.json"), "{}").unwrap();
        let frontend = validate_plugin_layout(&package_dir, &plugin_root).unwrap_err();
        assert!(frontend.kinds().is_empty());
    }

    #[test]
    fn ignores_ordinary_cargo_package() {
        let root = temp_dir("ordinary-cargo-package");
        let manifest_path = root.join("crates").join("ordinary").join("Cargo.toml");
        fs::create_dir_all(manifest_path.parent().unwrap()).unwrap();

        assert!(
            plugin_layout_from_manifest(&manifest_path)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn rejects_frontend_package_at_plugin_root() {
        let root = temp_dir("frontend-at-plugin-root");
        let plugin_root = root.join("plugins").join("gain");
        let package_dir = plugin_root.join("src-plugin");
        fs::create_dir_all(&package_dir).unwrap();
        fs::write(package_dir.join("plugin.toml"), "").unwrap();
        fs::write(plugin_root.join("package.json"), "{}").unwrap();

        let error = validate_plugin_layout(&package_dir, &plugin_root)
            .unwrap_err()
            .to_string();

        assert!(error.contains("<plugin-root>/src-gui/package.json"));
    }

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "nova_build_ops_layout_test_{}_{}_{}",
            std::process::id(),
            nanos,
            name
        ));
        reset_dir(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn reset_dir(path: &Path) {
        if path.exists() {
            fs::remove_dir_all(path).unwrap();
        }
    }
}
