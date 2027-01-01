//! The catalog's background scan. Every instance of a host keeps its plugin list in one
//! data folder, in this process and in others, so a scan first takes the list's scan lock:
//! one instance scans at a time, and the others wait for it and then start from the list it
//! saved. The scan saves what it found itself, so a rack closed in the middle of one keeps
//! the files it finished.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use nova_plugin_host::{KnownPluginList, OutOfProcessScanner, ScanControl};

use super::ScanProgress;
use crate::lock::{lock, lock_options, try_lock};

/// The right to scan into a plugin list and save it: the lock on `<list>.scan.lock`, held
/// until dropped. The lock file stays, as [`UpdateLock`](crate::lock::UpdateLock)'s do.
#[derive(Debug)]
pub(super) struct ScanLock(
    #[allow(dead_code, reason = "held for the lock it carries")] Option<File>,
);

impl ScanLock {
    /// The lock on scanning into `list`, or `None` while another instance holds it. A lock
    /// that can't be made (no data folder, a filesystem without locks) counts as taken,
    /// logged: at worst two instances then scan the same files, as they did without one.
    pub(super) fn try_take(list: &Path) -> Option<Self> {
        if list.as_os_str().is_empty() {
            return Some(Self(None));
        }
        let mut name = list.as_os_str().to_owned();
        name.push(".scan.lock");
        let opened = list
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| {
                lock_options()
                    .create(true)
                    .truncate(false)
                    .open(Path::new(&name))
            });
        match opened {
            Ok(file) if try_lock(&file) => Some(Self(Some(file))),
            Ok(_) => None,
            // Windows: opening the lock file is taking it, and another holder shows as a
            // sharing violation.
            #[cfg(windows)]
            Err(error) if error.raw_os_error() == Some(32) => None,
            Err(error) => {
                log::warn!("{}: {error}; scanning without the lock", list.display());
                Some(Self(None))
            }
        }
    }
}

/// What a finished scan leaves: the list, saved already unless `save_error` says why not.
pub(super) struct Scanned {
    pub(super) list: KnownPluginList,
    pub(super) save_error: Option<String>,
}

/// What a scan is given to run.
pub(super) struct ScanRun {
    pub(super) helper: PathBuf,
    pub(super) list: KnownPluginList,
    pub(super) paths: Vec<PathBuf>,
    pub(super) jobs: usize,
    /// Where the list is saved when the scan ends.
    pub(super) cache: PathBuf,
    pub(super) lock: ScanLock,
}

/// A scan running on a thread of its own.
pub(super) struct ScanJob {
    thread: JoinHandle<Scanned>,
    pub(super) control: Arc<ScanControl>,
}

impl ScanJob {
    /// Starts `run`, reporting to `progress` as files finish. The thread saves the list and
    /// then lets go of the lock, so the next instance to scan starts from this one's list.
    ///
    /// # Errors
    ///
    /// The thread couldn't be started.
    pub(super) fn start(run: ScanRun, progress: Arc<Mutex<ScanProgress>>) -> std::io::Result<Self> {
        let control = Arc::new(ScanControl::new());
        let scan_control = control.clone();
        let thread = std::thread::Builder::new()
            .name("nova-plugin-scan".into())
            .spawn(move || {
                let ScanRun {
                    helper,
                    mut list,
                    paths,
                    jobs,
                    cache,
                    lock: held,
                } = run;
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
                let save_error = list
                    .save(&cache)
                    .err()
                    .map(|error| format!("couldn't save the plugin list: {error}"));
                drop(held);
                Scanned { list, save_error }
            })?;
        Ok(Self { thread, control })
    }

    pub(super) fn is_finished(&self) -> bool {
        self.thread.is_finished()
    }

    /// Waits for the scan to end. `None` when its thread panicked.
    pub(super) fn join(self) -> Option<Scanned> {
        self.thread.join().ok()
    }
}
