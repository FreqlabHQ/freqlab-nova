//! The plugin browser's model: every installed plugin from the cached scan, the user's
//! favourites and recent picks, search and filters, and a rescan that runs in the
//! background.
//!
//! Scanning itself is `nova_plugin_host`'s: each file in a helper process with a time
//! limit, results cached and only changed files rescanned, crashing or hanging files
//! blocked until the user retries them.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use nova_plugin_host::{
    Category, KnownPluginList, OutOfProcessScanner, PluginDescription, PluginFormat, ScanControl,
};
use serde::{Deserialize, Serialize};

use crate::helper::HelperError;
use crate::lock::{UpdateLock, lock};

/// How many plugins "recent" remembers.
pub const RECENT_LIMIT: usize = 20;

/// Plugin kinds the browser filters by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// Makes sound from notes (a synth, a sampler).
    Instrument,
    /// Processes audio.
    Effect,
    /// Processes notes (an arpeggiator, a MIDI transformer).
    NoteEffect,
    /// Analyses audio without changing it (a meter, a tuner).
    Analyzer,
    /// None of the above, or not known.
    Other,
}

impl From<Category> for Kind {
    fn from(category: Category) -> Self {
        match category {
            Category::Instrument => Self::Instrument,
            Category::Effect => Self::Effect,
            Category::NoteEffect => Self::NoteEffect,
            Category::Analyzer => Self::Analyzer,
            Category::Other => Self::Other,
        }
    }
}

/// The main bus's shape, for the layout filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LayoutClass {
    /// No audio output (a MIDI effect).
    None,
    /// One channel.
    Mono,
    /// Two channels.
    Stereo,
    /// More than two channels.
    Surround,
    /// Not known: the scan didn't create the plugin.
    Unknown,
}

impl LayoutClass {
    fn of(outputs: Option<&[u32]>) -> Self {
        match outputs.map(|ports| ports.first().copied()) {
            None => Self::Unknown,
            Some(None) | Some(Some(0)) => Self::None,
            Some(Some(1)) => Self::Mono,
            Some(Some(2)) => Self::Stereo,
            Some(Some(_)) => Self::Surround,
        }
    }
}

/// One plugin, as the browser shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogEntry {
    /// Unique across formats (`clap:com.vendor.plugin`, `au:aufx:dely:appl`).
    pub identifier: String,
    /// The plugin's ID in its format (a CLAP ID, a VST3 class ID, an AU's
    /// `type:subtype:manufacturer`).
    pub id: String,
    /// The display name.
    pub name: String,
    /// The vendor's name (may be empty).
    pub vendor: String,
    /// The version string, unparsed.
    pub version: String,
    /// `CLAP`, `VST3`, `AU` or `AUv3`.
    pub format: String,
    /// What the plugin does, from its features (an AU's from its type).
    pub kind: Kind,
    /// The plugin's file or bundle.
    pub path: PathBuf,
    /// Channels per audio input port, main first (empty when unknown or none).
    pub inputs: Vec<u32>,
    /// Channels per audio output port, main first (empty when unknown or none).
    pub outputs: Vec<u32>,
    /// The main output bus's shape.
    pub layout: LayoutClass,
    /// Takes notes: it has a note input port, or (ports unknown) it is an instrument.
    pub midi_input: bool,
    /// Whether it has an editor; `None` when the scan didn't create the plugin.
    pub has_editor: Option<bool>,
    /// In the user's favourites.
    pub favourite: bool,
    /// Position in the recent list (0: the last one picked).
    pub recent: Option<usize>,
}

/// A file whose scan failed.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogFailure {
    /// The file or bundle that failed.
    pub path: PathBuf,
    /// Why the scan failed, for the user.
    pub error: String,
    /// Left out of automatic rescans until the user retries it.
    pub blocked: bool,
}

/// What the browser asks for.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CatalogQuery {
    /// Words that must all appear in the name, vendor, ID or format (any case).
    pub text: String,
    /// `CLAP`, `VST3`, `AU`, `AUv3`; empty for all.
    pub formats: Vec<String>,
    /// Kinds to show; empty for all.
    pub kinds: Vec<Kind>,
    /// Only this vendor (any case); `None` or empty for all.
    pub vendor: Option<String>,
    /// Main output shapes to show; empty for all.
    pub layouts: Vec<LayoutClass>,
    /// Only the favourites.
    pub favourites_only: bool,
    /// Only recent picks, most recent first.
    pub recent_only: bool,
}

/// Favourites and recent picks, kept in a small JSON file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserLibrary {
    /// Favourite plugins' [`CatalogEntry::identifier`]s.
    pub favourites: BTreeSet<String>,
    /// Most recent first.
    pub recent: Vec<String>,
}

impl UserLibrary {
    /// Reads `path`; a missing or unreadable file is an empty library (logged), never an
    /// error: losing favourites must not stop the browser.
    pub fn load(path: &Path) -> Self {
        Self::read(path).unwrap_or_else(|error| {
            log::warn!("{}: {error}; starting empty", path.display());
            Self::default()
        })
    }

    /// The library in `path`: empty when there is no file, an error when it can't be read
    /// or isn't a library.
    fn read(path: &Path) -> std::io::Result<Self> {
        match nova_files::read(path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    /// Writes the library to `path` atomically, creating its folder if needed.
    ///
    /// # Errors
    ///
    /// The folder can't be created or the file can't be written.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let json = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        nova_files::write_atomically(path, &json)
    }

    /// Adds `identifier` to the favourites, or removes it.
    pub fn set_favourite(&mut self, identifier: &str, favourite: bool) {
        if favourite {
            self.favourites.insert(identifier.to_owned());
        } else {
            self.favourites.remove(identifier);
        }
    }

    /// Puts `identifier` first in the recent list.
    pub fn picked(&mut self, identifier: &str) {
        self.recent.retain(|recent| recent != identifier);
        self.recent.insert(0, identifier.to_owned());
        self.recent.truncate(RECENT_LIMIT);
    }
}

fn format_label(description: &PluginDescription, v3: &HashSet<String>) -> String {
    if description.format == PluginFormat::Au && v3.contains(&description.id) {
        "AUv3".into()
    } else {
        description.format.name().into()
    }
}

/// Builds the browser's entry for a scanned plugin.
pub(crate) fn entry(
    description: &PluginDescription,
    library: &UserLibrary,
    v3: &HashSet<String>,
) -> CatalogEntry {
    let identifier = description.identifier();
    let ports = description.ports.as_ref();
    let kind = match description.category() {
        // AU types say what a unit is when the features don't.
        Category::Other if description.format == PluginFormat::Au => au_kind(&description.id),
        category => category.into(),
    };
    CatalogEntry {
        id: description.id.clone(),
        name: description.name.clone(),
        vendor: description.vendor.clone(),
        version: description.version.clone(),
        format: format_label(description, v3),
        kind,
        path: description.path.clone(),
        inputs: ports.map(|p| p.audio_inputs.clone()).unwrap_or_default(),
        outputs: ports.map(|p| p.audio_outputs.clone()).unwrap_or_default(),
        layout: LayoutClass::of(ports.map(|p| p.audio_outputs.as_slice())),
        midi_input: ports.map_or(kind == Kind::Instrument, |p| p.note_inputs > 0),
        has_editor: ports.map(|p| p.has_gui),
        favourite: library.favourites.contains(&identifier),
        recent: library
            .recent
            .iter()
            .position(|recent| *recent == identifier),
        identifier,
    }
}

/// An AU's kind from its type code (`aumu` instruments, `aumi` MIDI processors...).
fn au_kind(id: &str) -> Kind {
    match id.split(':').next() {
        Some("aumu") => Kind::Instrument,
        Some("aumi") => Kind::NoteEffect,
        Some("aufx" | "aumf") => Kind::Effect,
        _ => Kind::Other,
    }
}

fn matches(entry: &CatalogEntry, query: &CatalogQuery) -> bool {
    let haystack = format!(
        "{} {} {} {}",
        entry.name, entry.vendor, entry.id, entry.format
    )
    .to_lowercase();
    query
        .text
        .split_whitespace()
        .all(|word| haystack.contains(&word.to_lowercase()))
        && (query.formats.is_empty()
            || query
                .formats
                .iter()
                .any(|f| f.eq_ignore_ascii_case(&entry.format)))
        && (query.kinds.is_empty() || query.kinds.contains(&entry.kind))
        && query
            .vendor
            .as_ref()
            .is_none_or(|vendor| vendor.is_empty() || entry.vendor.eq_ignore_ascii_case(vendor))
        && (query.layouts.is_empty() || query.layouts.contains(&entry.layout))
        && (!query.favourites_only || entry.favourite)
        && (!query.recent_only || entry.recent.is_some())
}

/// The entries `query` asks for: recent ones in the order they were picked when
/// `recent_only`, else favourites first, then by name.
pub fn query<'a>(entries: &'a [CatalogEntry], query: &CatalogQuery) -> Vec<&'a CatalogEntry> {
    let mut found: Vec<&CatalogEntry> = entries.iter().filter(|e| matches(e, query)).collect();
    if query.recent_only {
        found.sort_by_key(|entry| entry.recent);
    } else {
        found.sort_by(|a, b| {
            b.favourite
                .cmp(&a.favourite)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.format.cmp(&b.format))
        });
    }
    found
}

/// Every vendor, for the vendor filter.
pub fn vendors(entries: &[CatalogEntry]) -> Vec<String> {
    let set: BTreeSet<&str> = entries
        .iter()
        .map(|entry| entry.vendor.as_str())
        .filter(|vendor| !vendor.is_empty())
        .collect();
    set.into_iter().map(str::to_owned).collect()
}

/// Progress of a scan, read by the browser while it runs.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanProgress {
    /// A scan is in progress.
    pub running: bool,
    /// Files scanned so far.
    pub done: usize,
    /// Files to scan.
    pub total: usize,
    /// The file scanned last.
    pub current: Option<PathBuf>,
    /// The files being scanned now, longest first.
    pub scanning: Vec<ScanningFile>,
    /// The scan was stopped: it is ending, or it ended before scanning every file.
    pub stopped: bool,
    /// Why the last scan couldn't run at all (no helper, unwritable cache).
    pub error: Option<String>,
}

/// A file being scanned, while a scan runs.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanningFile {
    /// The plugin file or bundle.
    pub path: PathBuf,
    /// How long it has taken so far, in seconds.
    pub seconds: f64,
}

/// Where the catalog keeps its files and finds plugins.
#[derive(Debug, Clone)]
pub struct CatalogConfig {
    /// The cached scan (`KnownPluginList`'s JSON).
    pub cache: PathBuf,
    /// Favourites and recent picks.
    pub library: PathBuf,
    /// Folders to scan (default: every format's standard folders).
    pub search_paths: Vec<PathBuf>,
    /// The scanner helper (see [`crate::helper`]), or why there is none (shown when a scan
    /// is asked for).
    pub helper: Result<PathBuf, HelperError>,
    /// Scanner children at once.
    pub jobs: usize,
}

impl CatalogConfig {
    /// Files in `folder`, the standard search paths, and the helper found next to this
    /// binary.
    pub fn in_folder(folder: &Path) -> Self {
        Self {
            cache: folder.join("plugins.json"),
            library: folder.join("library.json"),
            search_paths: nova_plugin_host::all_search_paths(),
            helper: crate::helper::locate_helper(),
            jobs: 4,
        }
    }
}

struct ScanJob {
    thread: JoinHandle<KnownPluginList>,
    control: Arc<ScanControl>,
}

/// The plugin list, the user's library, and a background rescan.
pub struct Catalog {
    config: CatalogConfig,
    list: KnownPluginList,
    library: UserLibrary,
    /// Identifiers of version 3 Audio Units (from the registry).
    v3: HashSet<String>,
    entries: Vec<CatalogEntry>,
    progress: Arc<Mutex<ScanProgress>>,
    job: Option<ScanJob>,
}

impl std::fmt::Debug for Catalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Catalog")
            .field("config", &self.config)
            .field("plugins", &self.list.plugins().len())
            .field("library", &self.library)
            .field("progress", &*lock(&self.progress))
            .field("scanning", &self.job.is_some())
            .finish_non_exhaustive()
    }
}

impl Catalog {
    /// Reads the cached list and the library (both may be missing).
    pub fn open(config: CatalogConfig) -> Self {
        let list = KnownPluginList::load(&config.cache).unwrap_or_else(|error| {
            log::warn!(
                "{}: {error}; the plugin list starts empty",
                config.cache.display()
            );
            KnownPluginList::new()
        });
        let library = UserLibrary::load(&config.library);
        let mut catalog = Self {
            config,
            list,
            library,
            v3: HashSet::new(),
            entries: Vec::new(),
            progress: Arc::new(Mutex::new(ScanProgress::default())),
            job: None,
        };
        // Not in the cached list: the registry is the system's to keep.
        catalog.add_registered_audio_units();
        catalog.refresh();
        catalog
    }

    /// Where this catalog keeps its files and finds plugins.
    pub fn config(&self) -> &CatalogConfig {
        &self.config
    }

    /// Every known plugin as the browser shows it, in scan order (see [`query`] to filter and
    /// sort).
    pub fn entries(&self) -> &[CatalogEntry] {
        &self.entries
    }

    /// Every known plugin's full description, from the scan and the AU registry.
    pub fn plugins(&self) -> &[PluginDescription] {
        self.list.plugins()
    }

    /// The plugin with this [`CatalogEntry::identifier`], if known.
    pub fn find(&self, identifier: &str) -> Option<&PluginDescription> {
        self.list.find_identifier(identifier)
    }

    /// The favourites and recent picks.
    pub fn library(&self) -> &UserLibrary {
        &self.library
    }

    /// Files whose scan failed, and whether each is blocked.
    pub fn failures(&self) -> Vec<CatalogFailure> {
        self.list
            .failures()
            .iter()
            .map(|(path, failure)| CatalogFailure {
                path: path.clone(),
                error: failure.error.to_string(),
                blocked: self.list.is_blocked(path),
            })
            .collect()
    }

    /// The current or last scan's progress.
    pub fn progress(&self) -> ScanProgress {
        let mut progress = lock(&self.progress).clone();
        if let Some(job) = &self.job {
            progress.scanning = job
                .control
                .scanning()
                .into_iter()
                .map(|(path, taken)| ScanningFile {
                    path,
                    seconds: taken.as_secs_f64(),
                })
                .collect();
            progress.stopped = job.control.is_stopped();
        }
        progress
    }

    /// Stops the running scan, keeping what it found. The files it didn't finish are
    /// scanned next time.
    pub fn stop_scan(&self) {
        if let Some(job) = &self.job {
            job.control.stop();
        }
    }

    /// Skips `path` in the running scan: its scanner process is killed, and the file is
    /// blocked until the user retries it.
    pub fn skip(&self, path: &Path) {
        if let Some(job) = &self.job {
            job.control.skip(path);
        }
    }

    /// Adds `identifier` to the favourites, or removes it, and saves the library (merged with
    /// the file on disk, which other host instances share).
    pub fn set_favourite(&mut self, identifier: &str, favourite: bool) {
        self.change_library(|library| library.set_favourite(identifier, favourite));
    }

    /// Records a plugin the user loaded.
    pub fn picked(&mut self, identifier: &str) {
        self.change_library(|library| library.picked(identifier));
    }

    /// Applies `change` to the library as it is on disk now, not as this catalog read it
    /// when it opened: other instances of the host keep their favourites in the same file.
    /// A file that can't be read is left as it is: the change then holds for this instance
    /// only.
    fn change_library(&mut self, change: impl FnOnce(&mut UserLibrary)) {
        let path = &self.config.library;
        let _lock = UpdateLock::acquire(path);
        let on_disk = if path.exists() {
            UserLibrary::read(path).map(Some)
        } else {
            Ok(None)
        };
        match on_disk {
            Ok(on_disk) => {
                if let Some(library) = on_disk {
                    self.library = library;
                }
                change(&mut self.library);
                if let Err(error) = self.library.save(path) {
                    log::warn!("{}: {error}", path.display());
                }
            }
            Err(error) => {
                log::warn!("{}: {error}; the change isn't saved", path.display());
                change(&mut self.library);
            }
        }
        self.refresh();
    }

    fn refresh(&mut self) {
        self.entries = self
            .list
            .plugins()
            .iter()
            .map(|description| entry(description, &self.library, &self.v3))
            .collect();
    }

    /// Starts a scan in the background: changed files only, or (`full`) every file again,
    /// keeping the blocked ones blocked. Files in `retry` are unblocked first. A scan
    /// already running is left to finish.
    pub fn rescan(&mut self, full: bool, retry: &[PathBuf]) {
        if self.job.is_some() {
            return;
        }
        let helper = match self.config.helper.clone() {
            Ok(helper) => helper,
            Err(error) => {
                lock(&self.progress).error = Some(format!("no scanner helper: {error}"));
                return;
            }
        };
        let mut list = if full {
            let mut fresh = KnownPluginList::new();
            for path in self.list.blocked() {
                fresh.block(path);
            }
            fresh
        } else {
            self.list.clone()
        };
        for path in retry {
            list.unblock(path);
        }
        *lock(&self.progress) = ScanProgress {
            running: true,
            ..ScanProgress::default()
        };
        let progress = self.progress.clone();
        let paths = self.config.search_paths.clone();
        let jobs = self.config.jobs.max(1);
        let control = Arc::new(ScanControl::new());
        let scan_control = control.clone();
        let thread = std::thread::Builder::new()
            .name("nova-plugin-scan".into())
            .spawn(move || {
                let scanner = OutOfProcessScanner::new(helper);
                list.scan_parallel_with(
                    &scanner,
                    &paths,
                    jobs,
                    &scan_control,
                    |file, done, total| {
                        let mut progress = lock(&progress);
                        progress.done = done;
                        progress.total = total;
                        progress.current = Some(file.to_path_buf());
                    },
                );
                list.remove_missing();
                list
            });
        match thread {
            Ok(thread) => self.job = Some(ScanJob { thread, control }),
            Err(error) => {
                *lock(&self.progress) = ScanProgress {
                    error: Some(format!("couldn't start the scan: {error}")),
                    ..ScanProgress::default()
                };
            }
        }
    }

    /// Picks up a finished scan (call from the main thread now and then). True when the
    /// list changed.
    pub fn poll(&mut self) -> bool {
        if !self
            .job
            .as_ref()
            .is_some_and(|job| job.thread.is_finished())
        {
            return false;
        }
        let Some(job) = self.job.take() else {
            return false;
        };
        let mut progress = lock(&self.progress).clone();
        progress.running = false;
        progress.current = None;
        progress.stopped = job.control.is_stopped();
        match job.thread.join() {
            Ok(list) => {
                self.list = list;
                if let Err(error) = self.list.save(&self.config.cache) {
                    progress.error = Some(format!("couldn't save the plugin list: {error}"));
                }
                self.add_registered_audio_units();
            }
            Err(_) => progress.error = Some("the scan stopped unexpectedly".into()),
        }
        *lock(&self.progress) = progress;
        self.refresh();
        true
    }

    /// Audio Units the system registry has but no bundle folder holds (Apple's own,
    /// app extensions: version 3 units), listed without being created.
    #[cfg(target_os = "macos")]
    fn add_registered_audio_units(&mut self) {
        let known: HashSet<String> = self
            .list
            .plugins()
            .iter()
            .filter(|p| p.format == PluginFormat::Au)
            .map(|p| p.id.clone())
            .collect();
        for info in nova_plugin_host::au::registered_components() {
            let description = info.to_description(None);
            if info.is_v3() {
                self.v3.insert(description.id.clone());
            }
            if !known.contains(&description.id) {
                self.list.add(description);
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn add_registered_audio_units(&mut self) {}

    /// Adds a plugin found outside the scanned folders (a build under development).
    pub fn add(&mut self, description: PluginDescription) {
        self.list.add(description);
        self.refresh();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_plugin_host::PortSummary;

    fn plugin(
        format: PluginFormat,
        id: &str,
        name: &str,
        vendor: &str,
        features: &[&str],
        outputs: Option<Vec<u32>>,
    ) -> PluginDescription {
        PluginDescription {
            format,
            id: id.into(),
            name: name.into(),
            vendor: vendor.into(),
            version: "1.0".into(),
            description: String::new(),
            url: String::new(),
            manual_url: String::new(),
            support_url: String::new(),
            features: features.iter().map(|f| (*f).to_owned()).collect(),
            path: PathBuf::from(format!("/plugins/{name}")),
            index: 0,
            clap_version: String::new(),
            modified: None,
            ports: outputs.map(|outputs| PortSummary {
                audio_inputs: vec![2],
                audio_outputs: outputs,
                note_inputs: 1,
                ..PortSummary::default()
            }),
        }
    }

    fn entries(library: &UserLibrary) -> Vec<CatalogEntry> {
        let v3 = HashSet::from(["aumu:Syn3:Demo".to_owned()]);
        [
            plugin(
                PluginFormat::Clap,
                "com.a.verb",
                "Hall Verb",
                "Acme",
                &["audio-effect"],
                Some(vec![2]),
            ),
            plugin(
                PluginFormat::Vst3,
                "com.a.verb",
                "Hall Verb",
                "Acme",
                &["audio-effect"],
                Some(vec![2]),
            ),
            plugin(
                PluginFormat::Clap,
                "com.b.synth",
                "Big Synth",
                "Beta",
                &["instrument"],
                Some(vec![2, 2]),
            ),
            plugin(
                PluginFormat::Clap,
                "com.b.up",
                "Upmix",
                "Beta",
                &["audio-effect"],
                Some(vec![6]),
            ),
            plugin(
                PluginFormat::Au,
                "aumu:Syn3:Demo",
                "Tiny",
                "Demo",
                &[],
                None,
            ),
        ]
        .iter()
        .map(|d| entry(d, library, &v3))
        .collect()
    }

    fn names(found: Vec<&CatalogEntry>) -> Vec<String> {
        found
            .iter()
            .map(|e| format!("{} {}", e.name, e.format))
            .collect()
    }

    #[test]
    fn entries_describe_kind_layout_and_format() {
        let all = entries(&UserLibrary::default());
        assert_eq!(all[2].kind, Kind::Instrument);
        assert_eq!(all[3].layout, LayoutClass::Surround);
        assert_eq!(all[4].format, "AUv3");
        assert_eq!(all[4].kind, Kind::Instrument, "from the AU type");
        assert_eq!(all[4].layout, LayoutClass::Unknown);
        assert_eq!(all[0].identifier, "clap:com.a.verb");
    }

    #[test]
    fn search_and_filters_combine() {
        let all = entries(&UserLibrary::default());
        let q = |query: CatalogQuery| names(query_fn(&all, &query));
        fn query_fn<'a>(all: &'a [CatalogEntry], q: &CatalogQuery) -> Vec<&'a CatalogEntry> {
            query(all, q)
        }
        assert_eq!(
            q(CatalogQuery {
                text: "verb".into(),
                ..Default::default()
            }),
            ["Hall Verb CLAP", "Hall Verb VST3"]
        );
        assert_eq!(
            q(CatalogQuery {
                text: "hall vst3".into(),
                ..Default::default()
            }),
            ["Hall Verb VST3"]
        );
        assert_eq!(
            q(CatalogQuery {
                kinds: vec![Kind::Instrument],
                ..Default::default()
            }),
            ["Big Synth CLAP", "Tiny AUv3"]
        );
        assert_eq!(
            q(CatalogQuery {
                vendor: Some("beta".into()),
                layouts: vec![LayoutClass::Surround],
                ..Default::default()
            }),
            ["Upmix CLAP"]
        );
        assert_eq!(
            q(CatalogQuery {
                formats: vec!["auv3".into()],
                ..Default::default()
            }),
            ["Tiny AUv3"]
        );
        assert_eq!(vendors(&all), ["Acme", "Beta", "Demo"]);
    }

    #[test]
    fn favourites_sort_first_and_recent_keeps_pick_order() {
        let mut library = UserLibrary::default();
        library.set_favourite("clap:com.b.up", true);
        library.picked("clap:com.a.verb");
        library.picked("clap:com.b.synth");
        library.picked("clap:com.a.verb");
        let all = entries(&library);
        assert_eq!(
            names(query(&all, &CatalogQuery::default()))[0],
            "Upmix CLAP"
        );
        assert_eq!(
            names(query(
                &all,
                &CatalogQuery {
                    recent_only: true,
                    ..Default::default()
                }
            )),
            ["Hall Verb CLAP", "Big Synth CLAP"]
        );
        assert_eq!(
            names(query(
                &all,
                &CatalogQuery {
                    favourites_only: true,
                    ..Default::default()
                }
            )),
            ["Upmix CLAP"]
        );
        for n in 0..30 {
            library.picked(&format!("clap:{n}"));
        }
        assert_eq!(library.recent.len(), RECENT_LIMIT);
    }

    #[test]
    fn the_library_survives_a_bad_file_and_round_trips() {
        let dir =
            std::env::temp_dir().join(format!("nova-host-kit-library-{}", std::process::id()));
        let path = dir.join("library.json");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(&path, b"{ not json").unwrap();
        assert_eq!(UserLibrary::load(&path), UserLibrary::default());
        let mut library = UserLibrary::default();
        library.set_favourite("clap:x", true);
        library.picked("clap:y");
        library.save(&path).unwrap();
        assert_eq!(UserLibrary::load(&path), library);
        assert_eq!(
            UserLibrary::load(&dir.join("missing.json")),
            UserLibrary::default()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_catalogs_on_one_folder_keep_each_others_favourites() {
        let dir = crate::testing::scratch("shared-library");
        let config = || CatalogConfig {
            helper: Err(HelperError::Missing),
            ..CatalogConfig::in_folder(&dir)
        };
        let (mut one, mut two) = (Catalog::open(config()), Catalog::open(config()));
        one.set_favourite("clap:a", true);
        two.set_favourite("clap:b", true);
        one.picked("clap:c");
        let saved = UserLibrary::load(&dir.join("library.json"));
        assert!(saved.favourites.contains("clap:a") && saved.favourites.contains("clap:b"));
        assert_eq!(saved.recent, vec!["clap:c"]);
        // Each write went through a file of its own, and none is left.
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .filter(|name| name.to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
        // The registry's Audio Units are listed straight after opening, without a scan.
        #[cfg(target_os = "macos")]
        assert!(
            Catalog::open(config())
                .plugins()
                .iter()
                .any(|plugin| plugin.format == PluginFormat::Au)
        );
    }

    #[test]
    fn the_first_change_in_a_new_data_folder_is_locked_and_saved() {
        let dir = crate::testing::scratch("new-library").join("not/made/yet");
        let mut catalog = Catalog::open(CatalogConfig {
            helper: Err(HelperError::Missing),
            ..CatalogConfig::in_folder(&dir)
        });
        catalog.set_favourite("clap:a", true);
        assert!(
            dir.join("library.json.lock").is_file(),
            "the lock was taken"
        );
        let saved = UserLibrary::load(&dir.join("library.json"));
        assert!(saved.favourites.contains("clap:a"));
    }

    #[test]
    fn a_library_file_that_cant_be_read_is_never_written_over() {
        let dir = crate::testing::scratch("unreadable-library");
        let path = dir.join("library.json");
        let unreadable = br#"{ "favourites": "from a newer version" }"#;
        std::fs::write(&path, unreadable).unwrap();
        let mut catalog = Catalog::open(CatalogConfig {
            helper: Err(HelperError::Missing),
            ..CatalogConfig::in_folder(&dir)
        });
        catalog.set_favourite("clap:a", true);
        catalog.picked("clap:b");
        assert_eq!(std::fs::read(&path).unwrap(), unreadable);
        // The changes still hold in this instance.
        assert!(catalog.library().favourites.contains("clap:a"));
        assert_eq!(catalog.library().recent, vec!["clap:b"]);
    }

    #[test]
    fn a_favourite_is_saved_where_the_lock_cant_be_taken() {
        let dir = crate::testing::scratch("unlocked-library");
        std::fs::create_dir(dir.join("library.json.lock")).unwrap();
        let mut catalog = Catalog::open(CatalogConfig {
            helper: Err(HelperError::Missing),
            ..CatalogConfig::in_folder(&dir)
        });
        catalog.set_favourite("clap:a", true);
        let saved = UserLibrary::load(&dir.join("library.json"));
        assert!(saved.favourites.contains("clap:a"));
    }

    #[test]
    fn a_rescan_without_a_helper_says_so() {
        let dir =
            std::env::temp_dir().join(format!("nova-host-kit-nohelper-{}", std::process::id()));
        let mut config = CatalogConfig::in_folder(&dir);
        config.helper = Err(HelperError::Untrusted(vec![
            crate::helper::UntrustedHelper {
                path: "/shared/nova-plugin-scanner".into(),
                reason: "owned by user 502, not by this user or root".into(),
            },
        ]));
        let mut catalog = Catalog::open(config);
        catalog.rescan(false, &[]);
        assert_eq!(
            catalog.progress().error.as_deref(),
            Some(
                "no scanner helper: /shared/nova-plugin-scanner isn't used: owned by user \
                 502, not by this user or root"
            )
        );
        assert!(!catalog.poll());
    }
}
