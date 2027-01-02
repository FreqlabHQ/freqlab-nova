//! The list of plugins a host knows about: scanned once, cached on disk, rescanned only
//! when a file changes, with files that crash or hang the scanner blocked.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::description::{Category, PluginDescription, modified_time};
use crate::error::{CrashInfo, ScanError};
use crate::scan::{OutOfProcessScanner, ScanControl, Scanner};

/// The cache format version [`KnownPluginList::save`] writes. 2: VST3, AU and LV2
/// plugins have their note dialects.
const CACHE_VERSION: u32 = 2;

/// A file that failed to scan, and its modification time then (it is retried once it
/// changes, unless blocked).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanFailure {
    /// Why the scan failed.
    pub error: ScanError,
    /// The file's modification time at the failed scan (seconds since the Unix epoch).
    pub modified: Option<u64>,
}

/// What a [`KnownPluginList::scan`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanReport {
    /// Files scanned (new or changed since the last scan).
    pub scanned: Vec<PathBuf>,
    /// Files skipped: unchanged, or blocked.
    pub skipped: Vec<PathBuf>,
    /// Files that failed to scan, with why.
    pub failed: Vec<(PathBuf, ScanError)>,
    /// Identifiers of plugins added or updated.
    pub found: Vec<String>,
}

/// How [`KnownPluginList::sorted`] orders plugins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SortOrder {
    /// By name, case-insensitively.
    Name,
    /// By vendor, case-insensitively.
    Vendor,
    /// Instruments, effects, note effects, analyzers, then the rest.
    Category,
    /// By [`PluginFormat`](crate::PluginFormat): CLAP, VST3, AU.
    Format,
}

/// Plugins found by scanning, with the files that failed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KnownPluginList {
    version: u32,
    plugins: Vec<PluginDescription>,
    failures: BTreeMap<PathBuf, ScanFailure>,
    /// Files never scanned automatically (they crashed or hung a scanner, or the user
    /// blocked them).
    blocked: BTreeSet<PathBuf>,
}

impl KnownPluginList {
    /// An empty list, at the current cache format.
    pub fn new() -> Self {
        Self {
            version: CACHE_VERSION,
            ..Self::default()
        }
    }

    /// Reads a list saved by [`save`](Self::save). A missing file is an empty list; an
    /// unreadable or newer-format file is an error (rescan rather than trust it).
    ///
    /// # Errors
    ///
    /// [`ScanError::Io`] if the file can't be read, isn't a list, or is from a newer
    /// cache format.
    pub fn load(path: &Path) -> Result<Self, ScanError> {
        let text = match nova_files::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Self::new()),
            Err(error) => return Err(error.into()),
        };
        let mut list: Self = serde_json::from_str(&text).map_err(|error| ScanError::Io {
            message: format!("{}: {error}", path.display()),
        })?;
        if list.version > CACHE_VERSION {
            return Err(ScanError::Io {
                message: format!(
                    "{} is from a newer version (cache format {})",
                    path.display(),
                    list.version
                ),
            });
        }
        list.upgrade();
        Ok(list)
    }

    /// Brings a list from an older cache format up to this one: plugins whose
    /// descriptions that format lacked something for are rescanned (they stay listed until
    /// then).
    fn upgrade(&mut self) {
        if self.version < 2 {
            // Before 2, only CLAP plugins had note dialects.
            for plugin in &mut self.plugins {
                if plugin.format != crate::PluginFormat::Clap {
                    plugin.modified = None;
                }
            }
        }
        self.version = CACHE_VERSION;
    }

    /// Writes the list as JSON, atomically: instances of a host that share the file may
    /// save at the same time.
    ///
    /// # Errors
    ///
    /// [`ScanError::Io`] if the parent directory can't be created or the file can't be
    /// written.
    pub fn save(&self, path: &Path) -> Result<(), ScanError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self).map_err(|error| ScanError::Io {
            message: error.to_string(),
        })?;
        nova_files::write_atomically(path, json.as_bytes())?;
        Ok(())
    }

    /// Every known plugin, in the order found.
    pub fn plugins(&self) -> &[PluginDescription] {
        &self.plugins
    }

    /// Number of known plugins.
    pub fn len(&self) -> usize {
        self.plugins.len()
    }

    /// Whether no plugin is known.
    pub fn is_empty(&self) -> bool {
        self.plugins.is_empty()
    }

    /// The plugin with this ID (the first, if several files offer it).
    pub fn find(&self, id: &str) -> Option<&PluginDescription> {
        self.plugins.iter().find(|plugin| plugin.id == id)
    }

    /// The plugin with this [`identifier`](PluginDescription::identifier).
    pub fn find_identifier(&self, identifier: &str) -> Option<&PluginDescription> {
        self.plugins
            .iter()
            .find(|plugin| plugin.identifier() == identifier)
    }

    /// Plugins in a file.
    pub fn in_file<'a>(
        &'a self,
        path: &'a Path,
    ) -> impl Iterator<Item = &'a PluginDescription> + 'a {
        self.plugins
            .iter()
            .filter(move |plugin| plugin.path == path)
    }

    /// Plugins in an order for a menu, ties broken by name then ID.
    pub fn sorted(&self, order: SortOrder) -> Vec<&PluginDescription> {
        let mut plugins: Vec<&PluginDescription> = self.plugins.iter().collect();
        let category = |plugin: &PluginDescription| match plugin.category() {
            Category::Instrument => 0,
            Category::Effect => 1,
            Category::NoteEffect => 2,
            Category::Analyzer => 3,
            Category::Other => 4,
        };
        plugins.sort_by(|a, b| {
            let first = match order {
                SortOrder::Name => std::cmp::Ordering::Equal,
                SortOrder::Vendor => a.vendor.to_lowercase().cmp(&b.vendor.to_lowercase()),
                SortOrder::Category => category(a).cmp(&category(b)),
                SortOrder::Format => a.format.cmp(&b.format),
            };
            first
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        });
        plugins
    }

    /// Adds or replaces (same file and ID) a description.
    pub fn add(&mut self, description: PluginDescription) {
        self.plugins
            .retain(|plugin| !(plugin.path == description.path && plugin.id == description.id));
        self.plugins.push(description);
    }

    /// Forgets a file's plugins and failure (not its block).
    pub fn remove_file(&mut self, path: &Path) {
        self.plugins.retain(|plugin| plugin.path != path);
        self.failures.remove(path);
    }

    /// Forgets plugins whose files are gone. Returns their identifiers.
    pub fn remove_missing(&mut self) -> Vec<String> {
        let mut removed = Vec::new();
        self.plugins.retain(|plugin| {
            let present = plugin.path.exists();
            if !present {
                removed.push(plugin.identifier());
            }
            present
        });
        self.failures.retain(|path, _| path.exists());
        removed
    }

    /// Forgets everything except blocks.
    pub fn clear(&mut self) {
        self.plugins.clear();
        self.failures.clear();
    }

    /// Files that failed to scan, by path.
    pub fn failures(&self) -> &BTreeMap<PathBuf, ScanFailure> {
        &self.failures
    }

    /// Files never scanned automatically.
    pub fn blocked(&self) -> &BTreeSet<PathBuf> {
        &self.blocked
    }

    /// Whether `path` is blocked from automatic scans.
    pub fn is_blocked(&self, path: &Path) -> bool {
        self.blocked.contains(path)
    }

    /// Never scans this file automatically, and forgets its plugins.
    pub fn block(&mut self, path: &Path) {
        self.plugins.retain(|plugin| plugin.path != path);
        self.blocked.insert(path.to_path_buf());
    }

    /// Lets a blocked file be scanned again (at the next scan).
    pub fn unblock(&mut self, path: &Path) -> bool {
        self.failures.remove(path);
        self.blocked.remove(path)
    }

    /// Whether a file is new or changed since it was scanned (or failed), and not blocked.
    pub fn needs_scan(&self, path: &Path) -> bool {
        if self.is_blocked(path) {
            return false;
        }
        let modified = modified_time(path);
        if let Some(failure) = self.failures.get(path) {
            return failure.modified != modified;
        }
        let mut plugins = self.in_file(path).peekable();
        if plugins.peek().is_none() {
            return true;
        }
        plugins.any(|plugin| plugin.modified != modified)
    }

    /// Scans one file now (even if unchanged or blocked), replacing what was known about
    /// it. A file that crashes or hangs the scanner is blocked. Returns how many plugins
    /// it holds.
    ///
    /// # Errors
    ///
    /// The scanner's [`ScanError`] for the file, which is also recorded as its failure.
    pub fn scan_file(&mut self, scanner: &dyn Scanner, path: &Path) -> Result<usize, ScanError> {
        let result = scanner.scan(path);
        self.record(path, result)
    }

    fn record(
        &mut self,
        path: &Path,
        result: Result<Vec<PluginDescription>, ScanError>,
    ) -> Result<usize, ScanError> {
        self.remove_file(path);
        match result {
            Ok(found) => {
                self.blocked.remove(path);
                let count = found.len();
                for mut description in found {
                    // Keyed by the path the host scanned (the scanner may canonicalise).
                    description.path = path.to_path_buf();
                    self.add(description);
                }
                Ok(count)
            }
            Err(error) => {
                if error.is_fatal() {
                    self.blocked.insert(path.to_path_buf());
                }
                self.failures.insert(
                    path.to_path_buf(),
                    ScanFailure {
                        error: error.clone(),
                        modified: modified_time(path),
                    },
                );
                Err(error)
            }
        }
    }

    /// Finds every plugin file under `paths` and scans the ones that are new or changed
    /// ([`needs_scan`](Self::needs_scan)), calling `progress(file, done, total)` before
    /// each. Plugins of files that disappeared stay listed; see
    /// [`remove_missing`](Self::remove_missing).
    pub fn scan(
        &mut self,
        scanner: &dyn Scanner,
        paths: &[PathBuf],
        mut progress: impl FnMut(&Path, usize, usize),
    ) -> ScanReport {
        let files = crate::paths::find_plugins(paths);
        let mut report = ScanReport::default();
        for (index, file) in files.iter().enumerate() {
            progress(file, index, files.len());
            if !self.needs_scan(file) {
                report.skipped.push(file.clone());
                continue;
            }
            report.scanned.push(file.clone());
            match self.scan_file(scanner, file) {
                Ok(_) => report
                    .found
                    .extend(self.in_file(file).map(PluginDescription::identifier)),
                Err(error) => report.failed.push((file.clone(), error)),
            }
        }
        report
    }

    /// As [`scan`](Self::scan), with up to `jobs` scanner children at once. Each file
    /// still gets a child of its own, so a crash or hang takes down only that one. Results
    /// are recorded in file order; `progress(file, done, total)` is called as each child
    /// finishes.
    pub fn scan_parallel(
        &mut self,
        scanner: &OutOfProcessScanner,
        paths: &[PathBuf],
        jobs: usize,
        progress: impl FnMut(&Path, usize, usize),
    ) -> ScanReport {
        self.scan_parallel_with(scanner, paths, jobs, &ScanControl::new(), progress)
    }

    /// As [`scan_parallel`](Self::scan_parallel), stopped or skipping files through
    /// `control` from another thread. A skipped file is blocked like one that hung; after a
    /// stop, the files not finished stay as they were, to be scanned next time.
    pub fn scan_parallel_with(
        &mut self,
        scanner: &OutOfProcessScanner,
        paths: &[PathBuf],
        jobs: usize,
        control: &ScanControl,
        mut progress: impl FnMut(&Path, usize, usize),
    ) -> ScanReport {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let files = crate::paths::find_plugins(paths);
        let mut report = ScanReport::default();
        let mut todo = Vec::new();
        for file in &files {
            if self.needs_scan(file) {
                todo.push(file.clone());
            } else {
                report.skipped.push(file.clone());
            }
        }
        let next = AtomicUsize::new(0);
        let mut results = Vec::with_capacity(todo.len());
        std::thread::scope(|scope| {
            let (sender, receiver) = std::sync::mpsc::channel();
            for _ in 0..jobs.clamp(1, todo.len().max(1)) {
                let (sender, next, todo) = (sender.clone(), &next, &todo);
                scope.spawn(move || {
                    while !control.is_stopped() {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(file) = todo.get(index) else { break };
                        if sender
                            .send((index, scanner.scan_with(file, control)))
                            .is_err()
                        {
                            break;
                        }
                    }
                });
            }
            drop(sender);
            for (done, (index, result)) in receiver.iter().enumerate() {
                progress(&todo[index], done + 1, todo.len());
                results.push((index, result));
            }
        });
        results.sort_unstable_by_key(|&(index, _)| index);
        for (index, result) in results {
            let file = &todo[index];
            if matches!(result, Err(ScanError::Stopped)) {
                continue;
            }
            report.scanned.push(file.clone());
            match self.record(file, result) {
                Ok(_) => report
                    .found
                    .extend(self.in_file(file).map(PluginDescription::identifier)),
                Err(error) => report.failed.push((file.clone(), error)),
            }
        }
        report
    }

    /// After a crash during an in-process scan with a dead man's pedal
    /// ([`InProcessScanner::with_dead_mans_pedal`](crate::InProcessScanner::with_dead_mans_pedal)):
    /// blocks the file the pedal names, removes the pedal, and returns the file.
    pub fn recover_dead_mans_pedal(&mut self, pedal: &Path) -> Option<PathBuf> {
        let text = std::fs::read_to_string(pedal).ok()?;
        let _ = std::fs::remove_file(pedal);
        let path = PathBuf::from(text.trim());
        if path.as_os_str().is_empty() {
            return None;
        }
        self.remove_file(&path);
        self.blocked.insert(path.clone());
        self.failures.insert(
            path.clone(),
            ScanFailure {
                error: ScanError::Crashed(CrashInfo {
                    signal: None,
                    code: None,
                    stderr: "the host stopped while scanning this file".into(),
                }),
                modified: modified_time(&path),
            },
        );
        Some(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::description::PluginFormat;
    use std::cell::RefCell;

    fn description(
        path: &Path,
        id: &str,
        name: &str,
        vendor: &str,
        features: &[&str],
    ) -> PluginDescription {
        PluginDescription {
            format: PluginFormat::Clap,
            id: id.into(),
            name: name.into(),
            vendor: vendor.into(),
            version: "1".into(),
            description: String::new(),
            url: String::new(),
            manual_url: String::new(),
            support_url: String::new(),
            features: features.iter().map(|f| f.to_string()).collect(),
            path: path.to_path_buf(),
            index: 0,
            clap_version: "1.2.2".into(),
            modified: modified_time(path),
            ports: None,
        }
    }

    /// A scanner that answers from a table and counts its calls.
    struct Fake {
        calls: RefCell<Vec<PathBuf>>,
        answer: fn(&Path) -> Result<Vec<PluginDescription>, ScanError>,
    }

    impl Scanner for Fake {
        fn scan(&self, path: &Path) -> Result<Vec<PluginDescription>, ScanError> {
            self.calls.borrow_mut().push(path.to_path_buf());
            (self.answer)(path)
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nova-known-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn answer(path: &Path) -> Result<Vec<PluginDescription>, ScanError> {
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        match name.as_str() {
            "crash" => Err(ScanError::Crashed(CrashInfo {
                signal: Some(11),
                code: None,
                stderr: String::new(),
            })),
            "broken" => Err(ScanError::NoEntry),
            _ => Ok(vec![description(
                path,
                &format!("com.test.{name}"),
                &name,
                "Test",
                &["audio-effect"],
            )]),
        }
    }

    #[test]
    fn a_list_from_before_dialects_rescans_the_formats_that_lacked_them() {
        let dir = scratch("upgrade");
        let (clap, vst3) = (dir.join("a.clap"), dir.join("b.vst3"));
        std::fs::write(&clap, b"").unwrap();
        std::fs::write(&vst3, b"").unwrap();
        let mut old = KnownPluginList::new();
        old.version = 1;
        old.plugins
            .push(description(&clap, "com.test.a", "A", "Test", &[]));
        let mut other = description(&vst3, "B0", "B", "Test", &[]);
        other.format = PluginFormat::Vst3;
        old.plugins.push(other);
        let file = dir.join("list.json");
        old.save(&file).unwrap();
        let list = KnownPluginList::load(&file).unwrap();
        assert_eq!(list.version, CACHE_VERSION);
        assert!(!list.needs_scan(&clap));
        assert!(list.needs_scan(&vst3), "rescanned for its dialects");
        assert_eq!(list.len(), 2, "still listed meanwhile");
    }

    #[test]
    fn unchanged_files_are_skipped_and_crashing_ones_blocked() {
        let dir = scratch("scan");
        for name in ["good", "crash", "broken"] {
            std::fs::write(dir.join(format!("{name}.clap")), b"").unwrap();
        }
        let scanner = Fake {
            calls: RefCell::new(Vec::new()),
            answer,
        };
        let mut list = KnownPluginList::new();
        let mut seen = 0;
        let report = list.scan(&scanner, std::slice::from_ref(&dir), |_, _, total| {
            seen += 1;
            assert_eq!(total, 3);
        });
        assert_eq!(seen, 3);
        assert_eq!(report.scanned.len(), 3);
        assert_eq!(report.found, ["clap:com.test.good"]);
        assert_eq!(report.failed.len(), 2);
        assert!(list.is_blocked(&dir.join("crash.clap")));
        assert!(!list.is_blocked(&dir.join("broken.clap")));
        assert!(list.find("com.test.good").is_some());

        // Nothing changed: nothing is scanned again, the crash stays blocked, the broken
        // file isn't retried until it changes.
        scanner.calls.borrow_mut().clear();
        let report = list.scan(&scanner, std::slice::from_ref(&dir), |_, _, _| {});
        assert!(report.scanned.is_empty(), "{report:?}");
        assert_eq!(report.skipped.len(), 3);
        assert!(scanner.calls.borrow().is_empty());

        assert!(list.unblock(&dir.join("crash.clap")));
        assert!(list.needs_scan(&dir.join("crash.clap")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_list_survives_a_save_and_load() {
        let dir = scratch("cache");
        let file = dir.join("a.clap");
        std::fs::write(&file, b"").unwrap();
        let mut list = KnownPluginList::new();
        list.add(description(&file, "com.a", "A", "V", &["instrument"]));
        list.block(&dir.join("bad.clap"));
        let cache = dir.join("cache/plugins.json");
        list.save(&cache).unwrap();
        let loaded = KnownPluginList::load(&cache).unwrap();
        assert_eq!(loaded, list);
        assert!(
            !loaded.needs_scan(&file),
            "the cached modification time matches"
        );
        assert_eq!(
            KnownPluginList::load(&dir.join("none.json")).unwrap(),
            KnownPluginList::new()
        );
        std::fs::write(&cache, b"{ not json").unwrap();
        assert!(KnownPluginList::load(&cache).is_err());
        std::fs::write(
            &cache,
            br#"{"version": 99, "plugins": [], "failures": {}, "blocked": []}"#,
        )
        .unwrap();
        assert!(
            KnownPluginList::load(&cache).is_err(),
            "a newer format is refused"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plugins_sort_by_name_vendor_or_category() {
        let path = Path::new("/x.clap");
        let mut list = KnownPluginList::new();
        list.add(description(path, "b", "beta", "Zed", &["audio-effect"]));
        list.add(description(path, "a", "Alpha", "Acme", &["audio-effect"]));
        list.add(description(path, "c", "Gamma", "Mid", &["instrument"]));
        let names =
            |order| -> Vec<String> { list.sorted(order).iter().map(|p| p.name.clone()).collect() };
        assert_eq!(names(SortOrder::Name), ["Alpha", "beta", "Gamma"]);
        assert_eq!(names(SortOrder::Vendor), ["Alpha", "Gamma", "beta"]);
        assert_eq!(names(SortOrder::Category), ["Gamma", "Alpha", "beta"]);
        list.add(description(path, "a", "Alpha 2", "Acme", &["audio-effect"]));
        assert_eq!(list.len(), 3, "same file and ID replaces");
    }

    #[test]
    fn a_dead_mans_pedal_blocks_the_file_that_was_being_scanned() {
        let dir = scratch("pedal");
        let pedal = dir.join("scanning.txt");
        let culprit = dir.join("culprit.clap");
        std::fs::write(&pedal, culprit.to_string_lossy().as_bytes()).unwrap();
        let mut list = KnownPluginList::new();
        assert_eq!(list.recover_dead_mans_pedal(&pedal), Some(culprit.clone()));
        assert!(list.is_blocked(&culprit));
        assert!(!pedal.exists());
        assert_eq!(list.recover_dead_mans_pedal(&pedal), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_files_are_forgotten_on_request() {
        let dir = scratch("missing");
        let file = dir.join("gone.clap");
        std::fs::write(&file, b"").unwrap();
        let mut list = KnownPluginList::new();
        list.add(description(&file, "com.gone", "Gone", "V", &[]));
        std::fs::remove_file(&file).unwrap();
        assert_eq!(list.remove_missing(), ["clap:com.gone"]);
        assert!(list.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
