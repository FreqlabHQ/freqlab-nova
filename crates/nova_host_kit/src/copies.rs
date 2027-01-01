//! Copies of plugin bundles, and who may delete them.
//!
//! A host copies a bundle before loading it in process (a library stays loaded under its
//! path, so a rebuilt plugin at the same path would come back as the old code) and to keep
//! the last build that worked. Several instances of a host, in one process or in several,
//! share a product's data folder, so nothing here deletes by location alone:
//!
//! - A [`BundleCopy`] deletes its own folder when dropped.
//! - A [`ProcessFolder`] is one process's folder under a shared root. It holds a locked
//!   file for as long as the process lives and is deleted when its last user in the
//!   process goes.
//! - Opening a process folder removes the folders of processes that died without cleaning
//!   up: those whose lock file is no longer locked. A live process's folder is never
//!   touched, whatever its age.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::SystemTime;

use crate::lock::{lock, lock_options, try_lock};

/// When a bundle's files were last written and how big they are together: a rebuild
/// changes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    modified: SystemTime,
    bytes: u64,
}

impl Stamp {
    /// `bundle`'s stamp (a file, or every file in a bundle folder); `None` when it can't
    /// be read.
    fn of(bundle: &Path) -> Option<Self> {
        let metadata = std::fs::symlink_metadata(bundle).ok()?;
        if !metadata.is_dir() {
            return Some(Self {
                modified: metadata.modified().ok()?,
                bytes: metadata.len(),
            });
        }
        let mut stamp = Self {
            modified: SystemTime::UNIX_EPOCH,
            bytes: 0,
        };
        for entry in std::fs::read_dir(bundle).ok()? {
            let inner = Self::of(&entry.ok()?.path())?;
            stamp.modified = stamp.modified.max(inner.modified);
            stamp.bytes += inner.bytes;
        }
        Some(stamp)
    }
}

/// Bundles loaded in this process from their own path, as they were then: the library
/// stays loaded for the process's life, and the same path loads it again.
static LOADED_IN_PROCESS: Mutex<Vec<(PathBuf, Option<Stamp>)>> = Mutex::new(Vec::new());

/// Whether `bundle` changed since this process loaded it from its own path (by any slot or
/// rack): loading the path again would bring back the old code, so a fresh copy must be
/// loaded instead. False for a bundle the process hasn't loaded.
pub(crate) fn changed_since_loaded(bundle: &Path) -> bool {
    let loaded = lock(&LOADED_IN_PROCESS);
    let Some((_, then)) = loaded.iter().find(|(path, _)| path == bundle) else {
        return false;
    };
    // A bundle that can't be read either time is taken as changed: a copy is always right.
    then.is_none() || *then != Stamp::of(bundle)
}

/// Notes that `bundle` was loaded in this process. Only the first load of a path counts:
/// later ones from the same path get that library, and the others come from copies.
pub(crate) fn note_loaded_in_process(bundle: &Path) {
    let mut loaded = lock(&LOADED_IN_PROCESS);
    if !loaded.iter().any(|(path, _)| path == bundle) {
        loaded.push((bundle.to_path_buf(), Stamp::of(bundle)));
    }
}

/// A copy of a bundle in a folder of its own. Dropping it deletes the folder.
#[derive(Debug)]
pub struct BundleCopy {
    folder: PathBuf,
    bundle: PathBuf,
}

impl BundleCopy {
    /// Copies `bundle` (a file or a bundle folder) into a new folder under `dir`.
    ///
    /// # Errors
    ///
    /// `bundle` has no file name, or creating the folders or copying any file fails (the
    /// partial copy is deleted).
    pub fn make(bundle: &Path, dir: &Path) -> std::io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = bundle
            .file_name()
            .ok_or_else(|| std::io::Error::other("a bundle path without a file name"))?;
        std::fs::create_dir_all(dir)?;
        // A folder already under the next name (left by a process whose ID this one has
        // now) is someone else's: it is neither reused nor removed.
        let folder = loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let folder = dir.join(format!("{}-{n}", std::process::id()));
            match std::fs::create_dir(&folder) {
                Ok(()) => break folder,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        };
        let copy = Self {
            bundle: folder.join(name),
            folder,
        };
        copy_tree(bundle, &copy.bundle)?;
        Ok(copy)
    }

    /// The copied bundle.
    pub fn path(&self) -> &Path {
        &self.bundle
    }

    /// The folder made for the copy, which holds nothing else.
    pub fn folder(&self) -> &Path {
        &self.folder
    }
}

impl Drop for BundleCopy {
    fn drop(&mut self) {
        // On Windows a library still loaded can't be deleted: its process folder goes
        // when the process does.
        if let Err(error) = std::fs::remove_dir_all(&self.folder) {
            log::debug!(
                "host kit: couldn't remove {}: {error}",
                self.folder.display()
            );
        }
    }
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(from)?;
    if meta.is_dir() {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
    } else if meta.file_type().is_symlink() {
        #[cfg(unix)]
        std::os::unix::fs::symlink(std::fs::read_link(from)?, to)?;
        #[cfg(not(unix))]
        std::fs::copy(from, to).map(drop)?;
    } else {
        std::fs::copy(from, to)?;
    }
    Ok(())
}

const LOCK_FILE: &str = ".lock";
const PROCESS_PREFIX: &str = "process-";

/// This process's folder under a root that other processes share.
#[derive(Debug)]
pub struct ProcessFolder {
    path: PathBuf,
    /// Locked while the process lives; the system unlocks it however the process ends.
    _lock: File,
}

impl ProcessFolder {
    /// This process's folder under `root`, made on first use and shared by every caller in
    /// the process; it is deleted when the last of them drops it. Folders that dead
    /// processes left under `root` are removed first.
    ///
    /// # Errors
    ///
    /// `root` or the process folder can't be created, or its lock file can't be created,
    /// locked or renamed into place.
    pub fn open(root: &Path) -> std::io::Result<Arc<Self>> {
        static OPEN: Mutex<Vec<(PathBuf, Weak<ProcessFolder>)>> = Mutex::new(Vec::new());
        let mut open = lock(&OPEN);
        open.retain(|(_, folder)| folder.strong_count() > 0);
        if let Some(folder) = open
            .iter()
            .find(|(of, _)| of == root)
            .and_then(|(_, folder)| folder.upgrade())
        {
            return Ok(folder);
        }
        std::fs::create_dir_all(root)?;
        remove_orphans(root);
        let folder = Arc::new(Self::create(root)?);
        open.push((root.to_path_buf(), Arc::downgrade(&folder)));
        Ok(folder)
    }

    fn create(root: &Path) -> std::io::Result<Self> {
        let since_epoch = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = root.join(format!(
            "{PROCESS_PREFIX}{}-{since_epoch:x}",
            std::process::id()
        ));
        std::fs::create_dir(&path)?;
        // Locked under another name first: a lock file is never seen unlocked while its
        // process lives, so a process starting at the same moment can't take the folder
        // for an orphan.
        let unnamed = path.join(".lock.new");
        let lock = lock_options()
            .create_new(true)
            .open(&unnamed)
            .and_then(|file| {
                if !try_lock(&file) {
                    return Err(std::io::Error::other("the folder's lock is already held"));
                }
                std::fs::rename(&unnamed, path.join(LOCK_FILE))?;
                Ok(file)
            });
        match lock {
            Ok(lock) => Ok(Self { path, _lock: lock }),
            Err(error) => {
                let _ = std::fs::remove_dir_all(&path);
                Err(error)
            }
        }
    }

    /// The folder; it exists until the last [`Arc`] to it drops.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ProcessFolder {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.path) {
            log::debug!("host kit: couldn't remove {}: {error}", self.path.display());
        }
    }
}

/// Removes the folders under `root` whose process is gone: process folders whose lock is
/// free. Anything else under `root` is left alone.
fn remove_orphans(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // A symlink is never followed: only real folders made here are candidates.
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with(PROCESS_PREFIX) {
            // Held (and kept open) until the folder is gone, so two processes starting
            // together don't both remove it.
            let orphaned = lock_options().open(path.join(LOCK_FILE)).is_ok_and(|lock| {
                let free = try_lock(&lock);
                if free {
                    remove(&path);
                }
                free
            });
            if !orphaned {
                log::trace!("host kit: {} belongs to a live process", path.display());
            }
        }
    }
}

fn remove(path: &Path) {
    if let Err(error) = std::fs::remove_dir_all(path) {
        log::debug!("host kit: couldn't remove {}: {error}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::scratch;

    fn bundle(dir: &Path) -> PathBuf {
        let bundle = dir.join("src/Plugin.clap");
        std::fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        std::fs::write(bundle.join("Contents/MacOS/Plugin"), b"binary").unwrap();
        std::fs::write(bundle.join("Contents/Info.plist"), b"plist").unwrap();
        bundle
    }

    #[test]
    fn a_copy_holds_the_whole_bundle_and_goes_when_dropped() {
        let dir = scratch("bundle-copy");
        let bundle = bundle(&dir);
        let first = BundleCopy::make(&bundle, &dir.join("copies")).unwrap();
        let second = BundleCopy::make(&bundle, &dir.join("copies")).unwrap();
        assert_ne!(first.path(), second.path(), "every copy has its own path");
        assert_eq!(first.path().file_name().unwrap(), "Plugin.clap");
        assert_eq!(
            std::fs::read(first.path().join("Contents/MacOS/Plugin")).unwrap(),
            b"binary"
        );
        let (folder, kept) = (first.folder().to_path_buf(), second.path().to_path_buf());
        drop(first);
        assert!(!folder.exists());
        assert!(kept.join("Contents/Info.plist").exists(), "only its own");
        assert!(bundle.join("Contents/Info.plist").exists());
    }

    /// A process folder as another process would have left it: locked while `File` lives.
    fn foreign_folder(root: &Path, name: &str) -> (PathBuf, File) {
        let path = root.join(name);
        std::fs::create_dir_all(path.join("1-0/Plugin.clap")).unwrap();
        let lock = lock_options()
            .create_new(true)
            .open(path.join(LOCK_FILE))
            .unwrap();
        assert!(try_lock(&lock));
        (path, lock)
    }

    #[test]
    fn opening_removes_dead_processes_folders_and_nothing_else() {
        let dir = scratch("process-folder");
        let root = dir.join("shadow");
        std::fs::create_dir_all(&root).unwrap();
        let (live, live_lock) = foreign_folder(&root, "process-111-a");
        let (dead, dead_lock) = foreign_folder(&root, "process-222-b");
        drop(dead_lock);
        // Not made here: a user's folder, a file, a link out of the root, a folder named
        // like no process folder, and a process folder without its lock file.
        let users = root.join("Samples");
        std::fs::create_dir_all(&users).unwrap();
        std::fs::write(users.join("kick.wav"), b"mine").unwrap();
        std::fs::write(root.join("notes.txt"), b"mine").unwrap();
        let outside = dir.join("Documents");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep.txt"), b"mine").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, root.join("process-333-c")).unwrap();
        let unrelated = root.join("builds/444-0");
        std::fs::create_dir_all(&unrelated).unwrap();
        let unlocked = root.join("process-555-d");
        std::fs::create_dir_all(&unlocked).unwrap();

        let folder = ProcessFolder::open(&root).unwrap();
        assert!(folder.path().starts_with(&root));
        assert!(live.join("1-0/Plugin.clap").exists(), "a live process's");
        assert!(!dead.exists(), "a dead process's");
        assert!(users.join("kick.wav").exists());
        assert!(root.join("notes.txt").exists());
        assert!(outside.join("keep.txt").exists());
        assert!(unrelated.exists());
        assert!(unlocked.exists());

        // The same folder for every user in the process, deleted with the last.
        let again = ProcessFolder::open(&root).unwrap();
        assert_eq!(again.path(), folder.path());
        let path = folder.path().to_path_buf();
        drop(folder);
        assert!(path.exists());
        drop(again);
        assert!(!path.exists());
        assert!(live.exists());
        drop(live_lock);
    }
}
