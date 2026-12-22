//! A folder of this process's own in the temp folder.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// A new directory in the temp folder that only this user can enter, removed with its
/// contents when dropped.
///
/// It is created, never reused: an existing path (or a link planted at it in a shared
/// `/tmp`) is refused and another name tried, so files put there can't be redirected.
#[derive(Debug)]
pub struct PrivateTempDir(PathBuf);

impl PrivateTempDir {
    /// A new directory whose name starts with `prefix`.
    ///
    /// # Errors
    ///
    /// The directory could not be created, or sixteen names in a row were taken.
    pub fn new(prefix: &str) -> io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let base = std::env::temp_dir();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.subsec_nanos());
        let mut taken = None;
        for _ in 0..16 {
            let dir = base.join(format!(
                "{prefix}-{}-{}-{nanos:08x}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match owner_only().create(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => taken = Some(error),
                Err(error) => return Err(error),
            }
        }
        Err(taken.unwrap_or_else(|| io::Error::other("no free directory name")))
    }

    /// Where the directory is.
    pub fn path(&self) -> &Path {
        &self.0
    }
}

/// A builder for a directory with mode 0700 from its creation. Windows gives a directory
/// under the user's own temp folder that folder's access list, which is the user's alone.
fn owner_only() -> std::fs::DirBuilder {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        builder
    }
    #[cfg(not(unix))]
    std::fs::DirBuilder::new()
}

impl Drop for PrivateTempDir {
    fn drop(&mut self) {
        // Nothing to report to; what stays is left to the system's own clearing of the
        // temp folder.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_directory_is_new_and_only_its_user_can_enter() {
        let first = PrivateTempDir::new("nova-test").unwrap();
        let second = PrivateTempDir::new("nova-test").unwrap();
        assert_ne!(first.path(), second.path());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(first.path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        // A file is created new there: one already present (or a planted link) is refused.
        let file = first.path().join("stderr.txt");
        std::fs::File::create_new(&file).unwrap();
        assert!(std::fs::File::create_new(&file).is_err());
    }

    #[test]
    fn the_directory_goes_with_its_contents_when_dropped() {
        let dir = PrivateTempDir::new("nova-guard").unwrap();
        let path = dir.path().to_owned();
        std::fs::write(path.join("stderr.txt"), b"x").unwrap();
        assert!(path.is_dir());
        drop(dir);
        assert!(!path.exists());
    }
}
