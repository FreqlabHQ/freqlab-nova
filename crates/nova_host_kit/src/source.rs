//! Where hosted plugins come from.
//!
//! A [`PluginSource`] lists plugins, resolves one to something loadable (a bundle on disk
//! and its version), and tells the host when that changes: a build is ready (with a hint
//! about renamed parameters), a build failed, the preview closed, the source works on
//! another project, or it disconnected (see [`crate::binding`] for what a slot does about
//! each). Nova ships two: the locally scanned plugins ([`ScannedSource`], what the browser
//! shows) and one bundle watched for new builds ([`WatchedBundleSource`], hot reload). A
//! product adds its own (a companion app handing over builds, a store catalog) by
//! implementing the trait in its own crate; nothing here talks to another process or the
//! network, and a source that does belongs to the product.

use std::path::{Path, PathBuf};

use nova_plugin_host::{OutOfProcessScanner, PluginDescription, Scanner};
use serde::Serialize;

use crate::catalog::{Catalog, CatalogEntry};
use crate::helper::HelperError;
use crate::rematch::MappingHint;
use crate::watch::{BundleWatcher, WatchEvent};

/// A plugin a source offers.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceEntry {
    /// The plugin as the browser lists it (its fields sit at this entry's top level in JSON).
    #[serde(flatten)]
    pub entry: CatalogEntry,
    /// The source's name (the "loaded from" badge).
    pub source: String,
    /// An icon the browser shows: a `data:` URL or a path inside the product's UI bundle.
    pub icon: Option<String>,
}

/// A plugin resolved to what the host loads.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    /// The plugin to load: its format, ID and file.
    pub description: PluginDescription,
    /// The version to show and record (a build number, a release version).
    pub version: String,
}

/// What changed in a source since it was last polled.
///
/// Events name an *identity*: what a slot binds to and follows. A source that hosts one
/// plugin per identity uses the plugin's identifier; one that builds projects (whose
/// plugin may change ID between builds) names the project, and gives the identifier of
/// the plugin to load for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum SourceEvent {
    /// The list itself changed (a rescan finished).
    ListChanged,
    /// A build of `identity` is ready to load: a new one, or an older one again (a
    /// rollback). `hint` says which parameters the source renamed or renumbered.
    BuildReady {
        /// What slots bind to and follow.
        identity: String,
        /// The plugin to load for it ([`CatalogEntry::identifier`]).
        identifier: String,
        /// The build's version, to show and record.
        version: String,
        /// Parameters the source renamed or renumbered, if it knows.
        hint: Option<MappingHint>,
    },
    /// A build of `identity` failed; the last one is still the one to host.
    BuildFailed {
        /// The identity whose build failed.
        identity: String,
        /// Why, for the user.
        reason: String,
    },
    /// The source closed `identity`'s preview or can't offer it now.
    Unavailable {
        /// The identity no longer offered.
        identity: String,
        /// Why, for the user.
        reason: String,
    },
    /// The source works on `identity` now (a companion app opened another project).
    IdentityChanged {
        /// The identity the source works on now.
        identity: String,
        /// The plugin to load for it ([`CatalogEntry::identifier`]).
        identifier: String,
        /// Its current build's version.
        version: String,
    },
    /// The source lost its link (a companion app quit).
    Disconnected {
        /// Why, for the user.
        reason: String,
    },
}

/// Why a source couldn't resolve a plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SourceError {
    /// The source doesn't offer this identifier.
    NotFound(String),
    /// The source can't give it now (a scan failed, the companion app isn't running).
    Unavailable(String),
}

impl std::fmt::Display for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(identifier) => {
                write!(f, "{identifier} isn't available from this source")
            }
            Self::Unavailable(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for SourceError {}

/// A provider of plugins to host. Called on the host's main thread.
pub trait PluginSource {
    /// Shown as the "loaded from" badge and in the browser.
    fn name(&self) -> &str;

    /// Every plugin the source offers now.
    fn entries(&self) -> Vec<SourceEntry>;

    /// What to load for `identifier` (a [`CatalogEntry::identifier`]).
    ///
    /// # Errors
    ///
    /// - [`SourceError::NotFound`]: the source doesn't offer `identifier`.
    /// - [`SourceError::Unavailable`]: the source can't give it now.
    fn resolve(&self, identifier: &str) -> Result<Resolved, SourceError>;

    /// Changes since the last call; called a few times a second.
    fn poll(&mut self) -> Vec<SourceEvent> {
        Vec::new()
    }
}

/// The locally installed plugins, from the catalog's cached scan.
#[derive(Debug)]
pub struct ScannedSource {
    catalog: Catalog,
}

impl ScannedSource {
    /// A source over `catalog`'s plugins; [`PluginSource::poll`] picks up its finished rescans.
    pub fn new(catalog: Catalog) -> Self {
        Self { catalog }
    }

    /// The catalog the entries come from.
    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    /// The catalog, to rescan or change favourites.
    pub fn catalog_mut(&mut self) -> &mut Catalog {
        &mut self.catalog
    }
}

impl PluginSource for ScannedSource {
    fn name(&self) -> &str {
        "Installed"
    }

    fn entries(&self) -> Vec<SourceEntry> {
        self.catalog
            .entries()
            .iter()
            .map(|entry| SourceEntry {
                entry: entry.clone(),
                source: self.name().into(),
                icon: None,
            })
            .collect()
    }

    fn resolve(&self, identifier: &str) -> Result<Resolved, SourceError> {
        let description = self
            .catalog
            .find(identifier)
            .ok_or_else(|| SourceError::NotFound(identifier.into()))?;
        Ok(Resolved {
            version: description.version.clone(),
            description: description.clone(),
        })
    }

    fn poll(&mut self) -> Vec<SourceEvent> {
        if self.catalog.poll() {
            vec![SourceEvent::ListChanged]
        } else {
            Vec::new()
        }
    }
}

/// One bundle on disk, watched for new builds: a plugin under development (a `nova dev`
/// or `nova build` output, or any bundle). Each build is scanned in the helper process (a
/// broken build must not take the host down) when it settles. Its identities are the
/// plugins' identifiers; a build that is missing or doesn't scan is a failed build, so the
/// last one keeps playing while the next compiles.
#[derive(Debug)]
pub struct WatchedBundleSource {
    watcher: BundleWatcher,
    /// The helper that scans each build, or why there is none.
    scanner: Result<OutOfProcessScanner, HelperError>,
    plugins: Vec<PluginDescription>,
    /// Why the last build couldn't be scanned.
    error: Option<String>,
    /// Counts the builds seen, as the version.
    build: u32,
}

impl WatchedBundleSource {
    /// Watches `bundle`, scanning it with the helper at `helper`: what
    /// [`crate::helper::locate_helper`] returned, whose reason for finding none is this
    /// source's [`error`](Self::error).
    pub fn new(bundle: impl Into<PathBuf>, helper: Result<&Path, &HelperError>) -> Self {
        let mut source = Self {
            watcher: BundleWatcher::new(bundle),
            scanner: helper.map(OutOfProcessScanner::new).map_err(Clone::clone),
            plugins: Vec::new(),
            error: None,
            build: 1,
        };
        source.scan();
        source
    }

    /// Watches with `watcher` instead (its path and settle period), and scans its bundle now.
    pub fn with_watcher(mut self, watcher: BundleWatcher) -> Self {
        self.watcher = watcher;
        self.scan();
        self
    }

    /// The bundle watched.
    pub fn path(&self) -> &Path {
        self.watcher.path()
    }

    /// Why the current build couldn't be scanned (or there is no helper), if it couldn't.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// How many builds this source has seen, counting the first scan as 1; part of each
    /// build's version.
    pub fn build(&self) -> u32 {
        self.build
    }

    fn scan(&mut self) {
        let scanner = match &self.scanner {
            Ok(scanner) => scanner,
            Err(error) => {
                self.error = Some(format!("no helper to read the build with: {error}"));
                return;
            }
        };
        match scanner.scan(self.watcher.path()) {
            Ok(plugins) => {
                self.plugins = plugins;
                self.error = None;
            }
            Err(error) => {
                self.plugins.clear();
                self.error = Some(error.to_string());
            }
        }
    }
}

impl PluginSource for WatchedBundleSource {
    fn name(&self) -> &str {
        "Development build"
    }

    fn entries(&self) -> Vec<SourceEntry> {
        let library = crate::catalog::UserLibrary::default();
        self.plugins
            .iter()
            .map(|description| SourceEntry {
                entry: crate::catalog::entry(description, &library, &Default::default()),
                source: self.name().into(),
                icon: None,
            })
            .collect()
    }

    fn resolve(&self, identifier: &str) -> Result<Resolved, SourceError> {
        if let Some(error) = &self.error {
            return Err(SourceError::Unavailable(error.clone()));
        }
        let description = self
            .plugins
            .iter()
            .find(|p| p.identifier() == identifier)
            .ok_or_else(|| SourceError::NotFound(identifier.into()))?;
        Ok(Resolved {
            description: description.clone(),
            version: format!("{} (build {})", description.version, self.build),
        })
    }

    fn poll(&mut self) -> Vec<SourceEvent> {
        let failed = |plugins: &[PluginDescription], reason: &str| {
            plugins
                .iter()
                .map(|p| SourceEvent::BuildFailed {
                    identity: p.identifier(),
                    reason: reason.to_owned(),
                })
                .collect()
        };
        match self.watcher.poll() {
            None => Vec::new(),
            Some(WatchEvent::Missing) => failed(&self.plugins, "the build is gone (rebuilding?)"),
            Some(WatchEvent::Changed) => {
                let before = self.plugins.clone();
                self.build += 1;
                self.scan();
                if let Some(error) = &self.error {
                    return failed(&before, &format!("the new build doesn't scan: {error}"));
                }
                let mut events = vec![SourceEvent::ListChanged];
                events.extend(self.plugins.iter().map(|p| SourceEvent::BuildReady {
                    identity: p.identifier(),
                    identifier: p.identifier(),
                    version: format!("{} (build {})", p.version, self.build),
                    hint: None,
                }));
                events
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A product's own source: a fixed list, as a store catalog might give.
    struct Shelf(Vec<PluginDescription>);

    impl PluginSource for Shelf {
        fn name(&self) -> &str {
            "Shelf"
        }
        fn entries(&self) -> Vec<SourceEntry> {
            self.0
                .iter()
                .map(|d| SourceEntry {
                    entry: crate::catalog::entry(d, &Default::default(), &Default::default()),
                    source: "Shelf".into(),
                    icon: Some("data:image/png;base64,".into()),
                })
                .collect()
        }
        fn resolve(&self, identifier: &str) -> Result<Resolved, SourceError> {
            self.0
                .iter()
                .find(|d| d.identifier() == identifier)
                .map(|d| Resolved {
                    description: d.clone(),
                    version: d.version.clone(),
                })
                .ok_or_else(|| SourceError::NotFound(identifier.into()))
        }
    }

    #[test]
    fn a_product_source_is_used_through_the_trait() {
        let description = PluginDescription {
            format: nova_plugin_host::PluginFormat::Clap,
            id: "com.shop.verb".into(),
            name: "Verb".into(),
            vendor: "Shop".into(),
            version: "2.1".into(),
            description: String::new(),
            url: String::new(),
            manual_url: String::new(),
            support_url: String::new(),
            features: vec!["audio-effect".into()],
            path: "/store/Verb.clap".into(),
            index: 0,
            clap_version: String::new(),
            modified: None,
            ports: None,
        };
        let mut source: Box<dyn PluginSource> = Box::new(Shelf(vec![description]));
        let entries = source.entries();
        assert_eq!(entries[0].source, "Shelf");
        let json = serde_json::to_value(&entries[0]).unwrap();
        assert_eq!(json["identifier"], "clap:com.shop.verb");
        assert_eq!(json["source"], "Shelf");
        assert_eq!(source.resolve("clap:com.shop.verb").unwrap().version, "2.1");
        assert!(source.resolve("clap:other").is_err());
        assert!(source.poll().is_empty());
    }

    #[test]
    fn a_watched_bundle_without_a_helper_reports_why() {
        let source = WatchedBundleSource::new("/nowhere/Missing.clap", Err(&HelperError::Missing));
        assert!(source.entries().is_empty());
        let Err(SourceError::Unavailable(error)) = source.resolve("clap:x") else {
            panic!("the source resolved a plugin");
        };
        assert!(
            error.starts_with("no helper to read the build with: no nova-plugin-scanner"),
            "{error}"
        );

        // A helper that was found and refused is named, with the reason.
        let refused = HelperError::Untrusted(vec![crate::helper::UntrustedHelper {
            path: "/shared/nova-plugin-scanner".into(),
            reason: "writable by other users (mode 777, group 20)".into(),
        }]);
        let source = WatchedBundleSource::new("/nowhere/Missing.clap", Err(&refused));
        assert_eq!(
            source.error(),
            Some(
                "no helper to read the build with: /shared/nova-plugin-scanner isn't used: \
                 writable by other users (mode 777, group 20)"
            )
        );
    }
}
