//! Files replaced whole. A file is written under a temporary name beside its target,
//! synced, and renamed over it, so a crash, a full disk or a reader meets either the old
//! file or the new one, never half of one.
//!
//! [`write_atomically`] takes the bytes in one call; [`AtomicFile`] is the same thing for
//! a writer that streams or seeks. [`read`] and [`read_to_string`] read a file another
//! process may be replacing: on Windows, opening a file at the moment it is replaced can
//! be refused, and they try again.
//!
//! [`PrivateTempDir`] is a folder of the process's own in the temp folder, for files it
//! shares with the processes it starts.
//!
//! Only the bytes change: a target that exists keeps its permissions, and a target that
//! is a link is written through, to the file the link names. On Unix the temporary file
//! is created with the target's permissions, so no one who can't open the target can open
//! it, even before its first byte.
//!
//! Two limits. The file's bytes are synced but the folder is not, so after a power cut
//! the path may still hold the old file. And a process killed while writing leaves its
//! temporary file (`<name>.<process>-<n>.tmp`) beside the target, where nothing removes
//! it.

#![forbid(unsafe_code)]

use std::fs::{File, Permissions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

mod temp_dir;

pub use temp_dir::PrivateTempDir;

/// Writes `bytes` to `path` through an [`AtomicFile`].
///
/// # Errors
///
/// Whatever creating, writing, syncing or renaming the file reports. `path` is then as it
/// was and no temporary file is left.
pub fn write_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = AtomicFile::create(path)?;
    file.write_all(bytes)?;
    file.commit()
}

/// [`std::fs::read`], for a file another process may be replacing.
///
/// On Windows, opening a file while it is being replaced can be refused with access
/// denied or a sharing violation for a moment. The read is then tried again, for up to
/// [`REPLACE_WAIT`]. Elsewhere a replace never refuses an open, and this is
/// [`std::fs::read`].
///
/// # Errors
///
/// What [`std::fs::read`] reports; on Windows, a refusal that outlasts [`REPLACE_WAIT`].
pub fn read(path: &Path) -> io::Result<Vec<u8>> {
    #[cfg(windows)]
    return retrying(|| std::fs::read(path), REPLACE_WAIT);
    #[cfg(not(windows))]
    std::fs::read(path)
}

/// [`std::fs::read_to_string`], for a file another process may be replacing (see
/// [`read`]).
///
/// # Errors
///
/// As [`read`], and the file isn't UTF-8.
pub fn read_to_string(path: &Path) -> io::Result<String> {
    #[cfg(windows)]
    return retrying(|| std::fs::read_to_string(path), REPLACE_WAIT);
    #[cfg(not(windows))]
    std::fs::read_to_string(path)
}

/// How long [`read`] keeps trying a file whose open Windows refuses: a replace takes far
/// less, and a refusal that lasts is a real one.
pub const REPLACE_WAIT: Duration = Duration::from_millis(500);

/// `attempt`, tried again while it fails as an open of a file being replaced does on
/// Windows (`ERROR_ACCESS_DENIED`, `ERROR_SHARING_VIOLATION`), until `wait` has passed.
#[cfg(any(windows, test))]
fn retrying<T>(mut attempt: impl FnMut() -> io::Result<T>, wait: Duration) -> io::Result<T> {
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    let deadline = std::time::Instant::now() + wait;
    loop {
        match attempt() {
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
                ) && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(1));
            }
            result => return result,
        }
    }
}

/// A file being written beside the path it will replace.
///
/// It reads, writes and seeks as a [`File`] does. [`commit`](Self::commit) puts it at the
/// target path; dropped without that, it is removed and the target is untouched.
///
/// The temporary file is this value's own: several writers, in one process or in several,
/// may replace the same path at once, and the path then holds one of their files whole.
#[derive(Debug)]
pub struct AtomicFile {
    file: File,
    temporary: PathBuf,
    target: PathBuf,
    committed: bool,
}

impl AtomicFile {
    /// Starts a file that will replace `path`, or the file `path` leads to when it is a
    /// link. The folder of that file must exist.
    ///
    /// # Errors
    ///
    /// The temporary file could not be created, or `path` is a chain of more than
    /// [`MAX_LINKS`] links.
    pub fn create(path: &Path) -> io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let target = through_links(path)?;
        let path = target.as_path();
        let mut temporary = path.as_os_str().to_owned();
        temporary.push(format!(".{}-{n}.tmp", std::process::id()));
        let temporary = PathBuf::from(temporary);
        let mut options = File::options();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        if let Some(replaced) = permissions_of(path)? {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            // Set as the file is made, not after: a file made open and closed later
            // could be opened in between, and read for as long as it is written. The
            // umask can only narrow this; `commit` sets the exact permissions.
            options.mode(replaced.mode() & 0o7777);
        }
        let file = options.open(&temporary)?;
        Ok(Self {
            file,
            temporary,
            target,
            committed: false,
        })
    }

    /// Syncs the file to disk and renames it over the target path, with the permissions
    /// of the file it replaces, if there is one.
    ///
    /// # Errors
    ///
    /// Setting the permissions, the sync or the rename failed. The target is then as it
    /// was and the temporary file is removed.
    pub fn commit(mut self) -> io::Result<()> {
        if let Some(replaced) = permissions_of(&self.target)? {
            self.file.set_permissions(replaced)?;
        }
        self.file.sync_all()?;
        std::fs::rename(&self.temporary, &self.target)?;
        self.committed = true;
        Ok(())
    }
}

fn permissions_of(path: &Path) -> io::Result<Option<Permissions>> {
    match std::fs::metadata(path) {
        Ok(file) => Ok(Some(file.permissions())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// The most links [`AtomicFile::create`] follows to reach a file (Linux's own limit).
pub const MAX_LINKS: usize = 40;

/// `path`, or the file it leads to when it is a link (which needn't exist yet).
fn through_links(path: &Path) -> io::Result<PathBuf> {
    let mut target = path.to_owned();
    for _ in 0..=MAX_LINKS {
        // Anything that isn't a link, a missing file included, is the target itself.
        let Ok(link) = std::fs::read_link(&target) else {
            return Ok(target);
        };
        // A relative link is relative to its own folder; `join` keeps an absolute one.
        target = match target.parent() {
            Some(folder) => folder.join(link),
            None => link,
        };
    }
    Err(io::Error::other(format!(
        "{}: more than {MAX_LINKS} links deep",
        path.display()
    )))
}

impl Drop for AtomicFile {
    fn drop(&mut self) {
        if !self.committed {
            // Nothing to report to: the write already failed or was abandoned.
            let _ = std::fs::remove_file(&self.temporary);
        }
    }
}

impl Read for AtomicFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read(buf)
    }
}

impl Write for AtomicFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Seek for AtomicFile {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new, empty folder in the temp folder, removed when dropped.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "nova-files-{name}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<_> = std::fs::read_dir(&self.0)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn writers_racing_on_one_path_each_leave_a_whole_file() {
        let folder = Folder::new("race");
        let path = folder.0.join("list.json");
        let writers: Vec<_> = (0..8_u8)
            .map(|writer| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let bytes = vec![b'a' + writer; 64 * 1024];
                    for _ in 0..20 {
                        write_atomically(&path, &bytes).unwrap();
                        let read = read(&path).unwrap();
                        assert_eq!(read.len(), bytes.len());
                        assert!(
                            read.iter().all(|byte| *byte == read[0]),
                            "one writer's bytes, never a mix"
                        );
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        assert_eq!(folder.names(), ["list.json"], "no temporary file stays");
    }

    #[test]
    fn a_refused_open_is_tried_again_until_the_wait_runs_out() {
        let refused = || io::Error::from_raw_os_error(5);
        let mut tries = 0;
        let read = retrying(
            || {
                tries += 1;
                if tries < 3 { Err(refused()) } else { Ok(tries) }
            },
            Duration::from_secs(5),
        );
        assert_eq!(read.unwrap(), 3);

        let started = std::time::Instant::now();
        let error = retrying(|| Err::<(), _>(refused()), Duration::from_millis(20)).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(5));
        assert!(started.elapsed() >= Duration::from_millis(20));

        tries = 0;
        let missing = retrying(
            || {
                tries += 1;
                Err::<(), _>(io::Error::from(io::ErrorKind::NotFound))
            },
            Duration::from_secs(5),
        );
        assert_eq!(missing.unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(tries, 1, "any other error is returned at once");
    }

    #[test]
    fn a_failed_commit_leaves_the_target_and_no_temporary_file() {
        let folder = Folder::new("failed");
        let path = folder.0.join("taken");
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("kept"), b"x").unwrap();
        // A file can't be renamed over a folder that isn't empty.
        assert!(write_atomically(&path, b"new").is_err());
        assert_eq!(folder.names(), ["taken"]);
        assert_eq!(std::fs::read(path.join("kept")).unwrap(), b"x");
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_file_keeps_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let folder = Folder::new("mode");
        let path = folder.0.join("settings.json");
        std::fs::write(&path, b"old").unwrap();
        std::fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;

        let mut file = AtomicFile::create(&path).unwrap();
        assert_eq!(
            mode(&file.temporary),
            0o600,
            "private before its first byte"
        );
        file.write_all(b"new").unwrap();
        // Permissions changed while the file was written are the ones it gets.
        std::fs::set_permissions(&path, Permissions::from_mode(0o640)).unwrap();
        file.commit().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(mode(&path), 0o640);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_written_through_to_its_file() {
        use std::os::unix::fs::symlink;
        let folder = Folder::new("link");
        std::fs::create_dir(folder.0.join("real")).unwrap();
        let file = folder.0.join("real/list.json");
        std::fs::write(&file, b"old").unwrap();
        // A relative link, and a link to that link.
        symlink("real/list.json", folder.0.join("list.json")).unwrap();
        symlink(folder.0.join("list.json"), folder.0.join("alias.json")).unwrap();

        write_atomically(&folder.0.join("alias.json"), b"new").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        for link in ["list.json", "alias.json"] {
            let link = folder.0.join(link);
            assert!(
                link.symlink_metadata().unwrap().is_symlink(),
                "still a link"
            );
        }
        assert_eq!(folder.names(), ["alias.json", "list.json", "real"]);

        // A link to a file that doesn't exist yet makes that file.
        symlink("real/later.json", folder.0.join("later.json")).unwrap();
        write_atomically(&folder.0.join("later.json"), b"made").unwrap();
        assert_eq!(
            std::fs::read(folder.0.join("real/later.json")).unwrap(),
            b"made"
        );

        symlink("loop.json", folder.0.join("loop.json")).unwrap();
        let error = write_atomically(&folder.0.join("loop.json"), b"x").unwrap_err();
        assert!(
            error.to_string().ends_with("more than 40 links deep"),
            "{error}"
        );
    }

    #[test]
    fn the_target_keeps_its_old_bytes_until_the_commit() {
        let folder = Folder::new("commit");
        let path = folder.0.join("take.wav");
        std::fs::write(&path, b"old").unwrap();

        let mut abandoned = AtomicFile::create(&path).unwrap();
        abandoned.write_all(b"half a fi").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        drop(abandoned);
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        assert_eq!(
            folder.names(),
            ["take.wav"],
            "the abandoned file is removed"
        );

        let mut file = AtomicFile::create(&path).unwrap();
        file.write_all(b"....body").unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        file.write_all(b"head").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        file.commit().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"headbody");
        assert_eq!(folder.names(), ["take.wav"]);
    }
}
