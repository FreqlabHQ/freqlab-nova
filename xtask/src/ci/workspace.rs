//! The workspace's packages, read from `cargo metadata`: the one source of every package
//! list a step needs.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use cargo_metadata::{DependencyKind, MetadataCommand, TargetKind};
use nova_cli::tasks::Result;

pub(crate) struct Workspace {
    pub(crate) root: PathBuf,
    /// Cargo's target directory for the workspace.
    pub(crate) target_dir: PathBuf,
    packages: Vec<Package>,
}

struct Package {
    name: String,
    /// Directory relative to the workspace root, with `/` separators.
    dir: String,
    has_lib: bool,
    rust_version: Option<String>,
    test_targets: Vec<String>,
    /// `[features]`: each feature with what it turns on, as written.
    features: BTreeMap<String, Vec<String>>,
    dependencies: Vec<Dependency>,
    docs_rs: Option<DocsRs>,
    /// For a plugin (a package with a `plugin.toml`): whether any of its plugins has a web
    /// editor.
    web_editor: Option<bool>,
}

/// How docs.rs would document a package: its `[package.metadata.docs.rs]`. Having one is
/// what makes a crate public: it gets a page in the site's API reference.
pub(crate) struct DocsRs {
    /// The features to document with: the ones listed, or every feature of the package
    /// with `all-features`.
    pub(crate) features: Vec<String>,
    pub(crate) rustdoc_args: Vec<String>,
}

impl DocsRs {
    fn read(package: &cargo_metadata::Package) -> Option<Self> {
        let table = package.metadata.get("docs")?.get("rs")?;
        let strings = |key: &str| {
            table[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|value| value.as_str().map(str::to_string))
                .collect()
        };
        let features = match table["all-features"].as_bool() {
            Some(true) => package.features.keys().cloned().collect(),
            _ => strings("features"),
        };
        Some(Self {
            features,
            rustdoc_args: strings("rustdoc-args"),
        })
    }
}

struct Dependency {
    name: String,
    /// A `[dev-dependencies]` entry: needed by tests, examples and benches only.
    dev_only: bool,
    /// The features the entry asks for, `default` among them unless it opts out.
    features: Vec<String>,
}

impl Workspace {
    pub(crate) fn load(root: &Path) -> Result<Self> {
        let metadata = MetadataCommand::new()
            .manifest_path(root.join("Cargo.toml"))
            .no_deps()
            .exec()?;
        let mut packages = Vec::new();
        for package in metadata.workspace_packages() {
            let dir = package
                .manifest_path
                .parent()
                .and_then(|dir| dir.strip_prefix(&metadata.workspace_root).ok())
                .ok_or_else(|| format!("{} is outside the workspace", package.manifest_path))?;
            let manifest = package
                .manifest_path
                .with_file_name(nova_manifest::NOVA_MANIFEST_FILE);
            let web_editor = if manifest.exists() {
                let manifest = nova_manifest::CrateManifest::read(manifest.as_std_path())
                    .map_err(|error| error.to_string())?;
                Some(
                    manifest
                        .plugins()
                        .iter()
                        .any(|(_, plugin)| plugin.ui.option.is_web()),
                )
            } else {
                None
            };
            packages.push(Package {
                name: package.name.to_string(),
                dir: dir.as_str().replace('\\', "/"),
                has_lib: package.targets.iter().any(|target| target.is_lib()),
                rust_version: package.rust_version.as_ref().map(ToString::to_string),
                test_targets: package
                    .targets
                    .iter()
                    .filter(|target| target.kind.contains(&TargetKind::Test))
                    .map(|target| target.name.clone())
                    .collect(),
                features: package.features.clone(),
                dependencies: package
                    .dependencies
                    .iter()
                    .map(|dependency| Dependency {
                        name: dependency.name.clone(),
                        dev_only: dependency.kind == DependencyKind::Development,
                        features: dependency
                            .features
                            .iter()
                            .cloned()
                            .chain(dependency.uses_default_features.then(|| "default".into()))
                            .collect(),
                    })
                    .collect(),
                docs_rs: DocsRs::read(package),
                web_editor,
            });
        }
        packages.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(Self {
            root: root.to_path_buf(),
            target_dir: metadata.target_directory.into_std_path_buf(),
            packages,
        })
    }

    /// Every package written for Nova. Vendored crates keep their upstream formatting and
    /// layout (vendor/README.md).
    pub(crate) fn nova_packages(&self) -> Vec<&str> {
        self.packages
            .iter()
            .filter(|package| !package.dir.starts_with("vendor/"))
            .map(|package| package.name.as_str())
            .collect()
    }

    /// The directory of every Nova package, relative to the root with `/` separators.
    pub(crate) fn nova_package_dirs(&self) -> impl Iterator<Item = &str> {
        self.packages
            .iter()
            .filter(|package| !package.dir.starts_with("vendor/"))
            .map(|package| package.dir.as_str())
    }

    /// Each Nova package with the `rust-version` it declares.
    pub(crate) fn rust_versions(&self) -> impl Iterator<Item = (&str, Option<&str>)> {
        self.packages
            .iter()
            .filter(|package| !package.dir.starts_with("vendor/"))
            .map(|package| (package.name.as_str(), package.rust_version.as_deref()))
    }

    /// The label ARCHITECTURE.md lists each crate under: its name or, for vendored code,
    /// its folder (`vendor/wry`). Examples and tools aren't crates of the framework.
    #[cfg(test)]
    pub(crate) fn crate_labels(&self) -> Vec<&str> {
        self.packages
            .iter()
            .filter(|package| {
                !package.dir.starts_with("examples/") && !package.dir.starts_with("tools/")
            })
            .map(|package| match package.dir.starts_with("vendor/") {
                true => package.dir.as_str(),
                false => package.name.as_str(),
            })
            .collect()
    }

    /// The library crates under `crates/`, public or internal: what the `docs` step builds
    /// rustdoc for. The site publishes the public ones only ([`Self::docs_rs`]).
    pub(crate) fn library_crates(&self) -> Vec<&str> {
        self.packages
            .iter()
            .filter(|package| package.dir.starts_with("crates/") && package.has_lib)
            .map(|package| package.name.as_str())
            .collect()
    }

    /// The public crates: the Nova packages that say how docs.rs documents them. The
    /// vendored wry says so too, for its upstream.
    pub(crate) fn docs_rs(&self) -> impl Iterator<Item = (&str, &DocsRs)> {
        self.packages
            .iter()
            .filter(|package| !package.dir.starts_with("vendor/"))
            .filter_map(|package| Some((package.name.as_str(), package.docs_rs.as_ref()?)))
    }

    /// The plugins with no editor or a native one.
    pub(crate) fn plugins_without_web_editor(&self) -> Vec<&str> {
        self.packages
            .iter()
            .filter(|package| package.web_editor == Some(false))
            .map(|package| package.name.as_str())
            .collect()
    }

    /// Whether `package` names `dependency` in its manifest.
    pub(crate) fn depends_on(&self, package: &str, dependency: &str) -> bool {
        self.packages
            .iter()
            .filter(|candidate| candidate.name == package)
            .flat_map(|candidate| &candidate.dependencies)
            .any(|candidate| candidate.name == dependency)
    }

    /// `name` and every workspace package that depends on it, directly or not. With
    /// `all_targets`, a package that needs it only for its tests counts too.
    pub(crate) fn with_dependents<'a>(
        &'a self,
        name: &'a str,
        all_targets: bool,
    ) -> BTreeSet<&'a str> {
        let mut found = BTreeSet::from([name]);
        loop {
            let before = found.len();
            for package in &self.packages {
                if package
                    .dependencies
                    .iter()
                    .filter(|dependency| all_targets || !dependency.dev_only)
                    .any(|dependency| found.contains(dependency.name.as_str()))
                {
                    found.insert(package.name.as_str());
                }
            }
            if found.len() == before {
                return found;
            }
        }
    }

    /// The packages a build can't include without building `package` with its opt-in
    /// `feature`: the ones whose dependencies ask for it, directly or through a feature
    /// that forwards it (`nova`'s `hosting-vst3`), and everything that depends on those.
    /// With `all_targets`, a package that asks for it in `[dev-dependencies]` counts too,
    /// alone: what depends on that package doesn't build its tests.
    pub(crate) fn turning_on<'a>(
        &'a self,
        package: &'a str,
        feature: &'a str,
        all_targets: bool,
    ) -> BTreeSet<&'a str> {
        // Every (package, feature) that turns the feature on, itself first.
        let mut forwarding = BTreeSet::from([(package, feature)]);
        loop {
            let before = forwarding.len();
            for candidate in &self.packages {
                for (name, enables) in &candidate.features {
                    let forwards = enables.iter().any(|enabled| {
                        match enabled.split_once('/') {
                            // `dep/feature` and `dep?/feature`.
                            Some((dependency, feature)) => {
                                forwarding.contains(&(dependency.trim_end_matches('?'), feature))
                            }
                            None => forwarding.contains(&(candidate.name.as_str(), enabled)),
                        }
                    });
                    if forwards {
                        forwarding.insert((candidate.name.as_str(), name.as_str()));
                    }
                }
            }
            if forwarding.len() == before {
                break;
            }
        }
        let asks = |dependency: &Dependency| {
            dependency
                .features
                .iter()
                .any(|feature| forwarding.contains(&(dependency.name.as_str(), feature.as_str())))
        };
        let mut found = BTreeSet::new();
        for candidate in &self.packages {
            let mut asking = candidate.dependencies.iter().filter(|entry| asks(entry));
            if asking.clone().any(|dependency| !dependency.dev_only) {
                found.extend(self.with_dependents(&candidate.name, all_targets));
            } else if all_targets && asking.next().is_some() {
                found.insert(candidate.name.as_str());
            }
        }
        found
    }

    /// The names of the integration-test targets outside `without_packages`, without
    /// `excluded`.
    pub(crate) fn test_targets(&self, without_packages: &[&str], excluded: &[String]) -> Vec<&str> {
        let names: BTreeSet<&str> = self
            .packages
            .iter()
            .filter(|package| !without_packages.contains(&package.name.as_str()))
            .flat_map(|package| &package.test_targets)
            .map(String::as_str)
            .filter(|name| !excluded.iter().any(|excluded| excluded == name))
            .collect();
        names.into_iter().collect()
    }

    /// Fails on a name that is no integration-test target, so a typo can't pass as an
    /// exclusion.
    pub(crate) fn check_excluded_tests(&self, excluded: &[String]) -> Result<()> {
        let known = self.test_targets(&[], &[]);
        match excluded.iter().find(|name| !known.contains(&name.as_str())) {
            Some(name) => Err(format!("--exclude-test: no test target named `{name}`").into()),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> Workspace {
        Workspace::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("..")).unwrap()
    }

    /// VST3 hosting is opt-in: the hosting crates build without it, and the packages that
    /// ask for it are found through the facade's forwarding feature too.
    #[test]
    fn the_packages_that_turn_on_vst3_hosting_are_found() {
        let workspace = workspace();
        // The Dev Rack asks through the facade's `hosting-vst3`.
        let with_vst3 = workspace.turning_on("nova_plugin_host", "vst3", false);
        assert_eq!(with_vst3, BTreeSet::from(["nova_dev_rack"]));
        // The AAX backend's tests ask too; the runtime that depends on it doesn't.
        let in_tests = workspace.turning_on("nova_plugin_host", "vst3", true);
        assert_eq!(in_tests, BTreeSet::from(["nova_aax", "nova_dev_rack"]));
        assert!(
            workspace
                .turning_on("nova_plugin_host", "no-such-feature", true)
                .is_empty()
        );
    }

    /// A registry crate that more than one Nova manifest names has its version in
    /// `[workspace.dependencies]`, and the manifests inherit it.
    #[test]
    fn shared_third_party_crates_get_their_version_from_the_workspace() {
        const TABLES: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];
        let workspace = workspace();
        let mut users: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
        let mut literal: BTreeSet<String> = BTreeSet::new();
        for package in &workspace.packages {
            if package.dir.starts_with("vendor/") {
                continue;
            }
            let path = workspace.root.join(&package.dir).join("Cargo.toml");
            let manifest: toml::Table = std::fs::read_to_string(path).unwrap().parse().unwrap();
            let per_target = manifest
                .get("target")
                .and_then(toml::Value::as_table)
                .into_iter()
                .flat_map(|targets| targets.values())
                .filter_map(toml::Value::as_table);
            for section in std::iter::once(&manifest).chain(per_target) {
                let entries = TABLES
                    .iter()
                    .filter_map(|table| section.get(*table)?.as_table())
                    .flatten();
                for (name, entry) in entries {
                    // A path dependency is one of the workspace's own crates.
                    if entry.get("path").is_some() {
                        continue;
                    }
                    users.entry(name.clone()).or_default().insert(&package.name);
                    if entry.get("workspace").is_none() {
                        literal.insert(name.clone());
                    }
                }
            }
        }
        let own: BTreeSet<&str> = workspace
            .packages
            .iter()
            .map(|package| package.name.as_str())
            .collect();
        let scattered: Vec<&String> = literal
            .iter()
            .filter(|name| users[*name].len() > 1 && !own.contains(name.as_str()))
            .collect();
        assert!(
            scattered.is_empty(),
            "named by more than one manifest with a version of their own: {scattered:?}"
        );
    }
}
