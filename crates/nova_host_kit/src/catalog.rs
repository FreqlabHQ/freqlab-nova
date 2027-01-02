//! The plugin browser's model: every installed plugin from the cached scan, the user's
//! favourites and recent picks, search and filters, and a rescan that runs in the
//! background.
//!
//! Scanning itself is `nova_plugin_host`'s: each file in a helper process with a time
//! limit, results cached and only changed files rescanned, crashing or hanging files
//! blocked until the user retries them. Instances sharing a data folder share the cached
//! list and take turns scanning into it ([`scan`]).

mod scan;

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use nova_plugin_host::{Category, KnownPluginList, PluginDescription, PluginFormat};
use serde::{Deserialize, Serialize};

use crate::helper::HelperError;
use crate::lock::{UpdateLock, lock};
use scan::{ScanJob, ScanLock, ScanRun};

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
    /// A few words on why the scan failed, for the user.
    pub summary: String,
    /// Why the scan failed, in full.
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
    let kind = kind_of(description);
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

/// What a plugin does, from its features (an AU's from its type when they don't say).
pub(crate) fn kind_of(description: &PluginDescription) -> Kind {
    match description.category() {
        Category::Other if description.format == PluginFormat::Au => au_kind(&description.id),
        category => category.into(),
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
    /// Another instance sharing the plugin list is scanning: this one waits for it, shows
    /// what it found, and then scans whatever is still new.
    pub waiting: bool,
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

/// A scan asked for while another instance was scanning.
#[derive(Debug)]
struct Pending {
    full: bool,
    retry: Vec<PathBuf>,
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
    waiting: Option<Pending>,
    /// Plugins from outside the scanned folders ([`add`](Self::add)), kept when the list is
    /// read again.
    added: Vec<PluginDescription>,
}

impl Drop for Catalog {
    /// Stops a running scan, which saves the files it finished before it ends.
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            job.control.stop();
            let _ = job.join();
        }
    }
}

impl std::fmt::Debug for Catalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Catalog")
            .field("config", &self.config)
            .field("plugins", &self.list.plugins().len())
            .field("library", &self.library)
            .field("progress", &*lock(&self.progress))
            .field("scanning", &self.job.is_some())
            .field("waiting", &self.waiting)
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
            waiting: None,
            added: Vec::new(),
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
                summary: failure.error.summary().to_owned(),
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

    /// Stops the running scan, keeping what it found, or gives up waiting for another
    /// instance's. The files not finished are scanned next time.
    pub fn stop_scan(&mut self) {
        if let Some(job) = &self.job {
            job.control.stop();
        }
        if self.waiting.take().is_some() {
            *lock(&self.progress) = ScanProgress {
                stopped: true,
                ..ScanProgress::default()
            };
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
    /// already running is left to finish. While another instance sharing the list scans,
    /// this one waits for it ([`ScanProgress::waiting`]) and then scans from the list it
    /// saved, so the files that one scanned aren't scanned again.
    pub fn rescan(&mut self, full: bool, retry: &[PathBuf]) {
        if self.job.is_some() {
            return;
        }
        if let Some(waiting) = &mut self.waiting {
            waiting.full |= full;
            waiting.retry.extend_from_slice(retry);
            return;
        }
        let helper = match self.config.helper.clone() {
            Ok(helper) => helper,
            Err(error) => {
                lock(&self.progress).error = Some(format!("no scanner helper: {error}"));
                return;
            }
        };
        let Some(scan_lock) = ScanLock::try_take(&self.config.cache) else {
            self.waiting = Some(Pending {
                full,
                retry: retry.to_vec(),
            });
            *lock(&self.progress) = ScanProgress {
                running: true,
                waiting: true,
                ..ScanProgress::default()
            };
            return;
        };
        // Another instance may have scanned since this one read the list.
        let saved = self.reload();
        let base = saved.unwrap_or_else(|| self.list.clone());
        let mut list = if full {
            let mut fresh = KnownPluginList::new();
            for path in base.blocked() {
                fresh.block(path);
            }
            fresh
        } else {
            base
        };
        for path in retry {
            list.unblock(path);
        }
        *lock(&self.progress) = ScanProgress {
            running: true,
            ..ScanProgress::default()
        };
        let run = ScanRun {
            helper,
            list,
            paths: self.config.search_paths.clone(),
            jobs: self.config.jobs.max(1),
            cache: self.config.cache.clone(),
            lock: scan_lock,
        };
        match ScanJob::start(run, self.progress.clone()) {
            Ok(job) => self.job = Some(job),
            Err(error) => {
                *lock(&self.progress) = ScanProgress {
                    error: Some(format!("couldn't start the scan: {error}")),
                    ..ScanProgress::default()
                };
            }
        }
    }

    /// The list as the last scan saved it (this instance's or another's), now shown, with
    /// the Audio Units from the registry and the plugins [`add`](Self::add)ed. `None`, with
    /// the list shown kept, when there is no file to read (no data folder) or it can't be
    /// read.
    fn reload(&mut self) -> Option<KnownPluginList> {
        if self.config.cache.as_os_str().is_empty() {
            return None;
        }
        match KnownPluginList::load(&self.config.cache) {
            Ok(saved) => {
                self.show(saved.clone());
                Some(saved)
            }
            Err(error) => {
                log::warn!("{}: {error}", self.config.cache.display());
                None
            }
        }
    }

    /// Shows `list`, with the Audio Units from the registry and the plugins added.
    fn show(&mut self, list: KnownPluginList) {
        self.list = list;
        for description in &self.added {
            self.list.add(description.clone());
        }
        self.add_registered_audio_units();
        self.refresh();
    }

    /// Picks up a finished scan, or starts the one that waited for another instance's
    /// (call from the main thread now and then). True when the list changed.
    pub fn poll(&mut self) -> bool {
        if let Some(Pending { full, retry }) = self.waiting.take() {
            self.rescan(full, &retry);
            // Started: the list shown is the one the other instance saved.
            return self.waiting.is_none();
        }
        let Some(job) = self.job.take_if(|job| job.is_finished()) else {
            return false;
        };
        let mut progress = lock(&self.progress).clone();
        progress.running = false;
        progress.current = None;
        progress.stopped = job.control.is_stopped();
        match job.join() {
            Some(scanned) => {
                progress.error = scanned.save_error;
                self.show(scanned.list);
            }
            None => progress.error = Some("the scan stopped unexpectedly".into()),
        }
        *lock(&self.progress) = progress;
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

    /// Adds a plugin found outside the scanned folders (a build under development). It
    /// stays listed when a scan or another instance changes the list.
    pub fn add(&mut self, description: PluginDescription) {
        self.added
            .retain(|added| !(added.path == description.path && added.id == description.id));
        self.added.push(description.clone());
        self.list.add(description);
        self.refresh();
    }
}

#[cfg(test)]
mod tests;
