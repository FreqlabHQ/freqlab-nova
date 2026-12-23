//! File locks shared with other processes (instances of a host keep one data folder), and
//! mutexes that stay usable after a holder panicked.

use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Locks `mutex`, even if a thread panicked holding it: what it guards is plain data that
/// each holder leaves whole.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Takes the file's lock if no one holds it. The lock goes with the file handle.
#[cfg(unix)]
pub(crate) fn try_lock(file: &File) -> bool {
    use std::os::fd::AsRawFd;
    // SAFETY: the descriptor is open for as long as `file` is borrowed.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

/// Elsewhere the lock is the open handle itself ([`lock_options`] refuses to share it).
#[cfg(not(unix))]
pub(crate) fn try_lock(_file: &File) -> bool {
    true
}

/// How a lock file is opened, by its owner and by whoever checks whether it is held.
pub(crate) fn lock_options() -> std::fs::OpenOptions {
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_DELETE only: a second open fails while the owner's handle is open,
        // and the file can still be renamed and deleted.
        options.share_mode(0x4);
    }
    options
}

/// The right to read a file, change what was read and write it back, without another
/// instance's change in between being lost. Held until dropped.
///
/// The lock is a file of its own beside the one it guards (`<file>.lock`), which stays
/// there: the guarded file is replaced whole on every write, so it can't carry the lock.
///
/// An update goes ahead without a lock that can't be taken (a filesystem without locks,
/// a lock file that can't be made, on Windows a holder that outlasts the wait). The files
/// guarded hold what the user chose, and a choice never saved is a worse loss than the
/// one the lock prevents: another instance's change made in the same instant. The file
/// is still replaced whole, so it is never left damaged. Every update takes the lock
/// through [`UpdateLock::acquire`], so the stores can't differ on this.
#[derive(Debug)]
pub(crate) struct UpdateLock(#[allow(dead_code, reason = "held for the lock it carries")] File);

impl UpdateLock {
    /// Waits for the lock on `file`, making the file's folder first. `None`, with a
    /// warning logged, when the lock can't be taken: the update is then made without it.
    pub(crate) fn acquire(file: &Path) -> Option<Self> {
        let mut name = file.as_os_str().to_owned();
        name.push(".lock");
        file.parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| Self::wait(Path::new(&name)))
            .inspect_err(|error| {
                log::warn!("{}: {error}; updating it unlocked", file.display());
            })
            .ok()
            .map(Self)
    }

    #[cfg(unix)]
    fn wait(lock: &Path) -> io::Result<File> {
        use std::os::fd::AsRawFd;
        let file = lock_options().create(true).truncate(false).open(lock)?;
        loop {
            // SAFETY: the descriptor is open for as long as `file` lives.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
                return Ok(file);
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    /// Opening the lock file is taking it; another holder shows as a sharing violation,
    /// which is waited out for as long as an update could take.
    #[cfg(not(unix))]
    fn wait(lock: &Path) -> io::Result<File> {
        use std::time::{Duration, Instant};
        const SHARING_VIOLATION: i32 = 32;
        const PATIENCE: Duration = Duration::from_secs(5);
        let started = Instant::now();
        loop {
            match lock_options().create(true).truncate(false).open(lock) {
                Err(error)
                    if error.raw_os_error() == Some(SHARING_VIOLATION)
                        && started.elapsed() < PATIENCE =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                opened => return opened,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_update_waits_for_the_one_before_it() {
        let file = crate::testing::scratch("update-lock").join("list.json");
        std::fs::write(&file, b"0").unwrap();
        let writers: Vec<_> = (0..4)
            .map(|_| {
                let file = file.clone();
                std::thread::spawn(move || {
                    for _ in 0..50 {
                        let _lock = UpdateLock::acquire(&file).unwrap();
                        let count: u32 = std::fs::read_to_string(&file).unwrap().parse().unwrap();
                        std::fs::write(&file, (count + 1).to_string()).unwrap();
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "200");
    }

    #[test]
    fn the_lock_makes_the_folder_it_lives_in() {
        let file = crate::testing::scratch("update-lock-fresh").join("new/data/list.json");
        assert!(UpdateLock::acquire(&file).is_some());
        assert!(file.with_file_name("list.json.lock").is_file());
    }

    #[test]
    fn a_lock_that_cant_be_taken_is_none() {
        let file = crate::testing::scratch("update-lock-refused").join("list.json");
        // A folder where the lock file belongs: it can't be opened for writing.
        std::fs::create_dir(file.with_file_name("list.json.lock")).unwrap();
        assert!(UpdateLock::acquire(&file).is_none());
    }
}
