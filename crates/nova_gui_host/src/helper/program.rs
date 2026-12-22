//! Where a helper's executable comes from: a file, or bytes embedded in the plugin.
//!
//! A CLAP on Linux is one file, so a plugin carries its helper inside its own binary
//! (`nova build` embeds it) and runs it from memory: an anonymous `memfd` holding the
//! program, executed through `/proc/self/fd`. Where memory can't be executed (the
//! `vm.memfd_noexec=2` sysctl), the program is written once to the user's cache folder and
//! run from there, after checking that the folder's file system allows it; never `/tmp`,
//! which is often mounted `noexec`. Before every start from there the file is opened and
//! checked (this user's, writable by nobody else, the embedded bytes exactly) and run
//! through that open descriptor, so a file someone replaced isn't run.

use std::io;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

/// A helper program.
#[derive(Clone)]
pub enum HelperProgram {
    /// An executable file.
    Path(PathBuf),
    /// An executable embedded in the plugin; `name` names it in the cache folder and
    /// names its memory file (`/proc/<pid>/exe` reads `memfd:<name>`). A process list
    /// shows the command it was started as, `/proc/self/fd/<n>`.
    Embedded {
        /// The program's name, without a path.
        name: &'static str,
        /// The whole executable.
        bytes: &'static [u8],
    },
}

impl std::fmt::Debug for HelperProgram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Path(path) => f.debug_tuple("Path").field(path).finish(),
            Self::Embedded { name, bytes } => f
                .debug_struct("Embedded")
                .field("name", name)
                .field("len", &bytes.len())
                .finish(),
        }
    }
}

/// A program ready to start: its path, and what must stay open until it has started.
pub(super) struct Executable {
    path: PathBuf,
    _open: Option<OwnedFd>,
}

impl Executable {
    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}

/// One way to start a [`HelperProgram`]. Nothing is created or written until
/// [`prepare`](Self::prepare): the cache folder is left alone whenever the program starts
/// from memory.
pub(super) enum Candidate<'a> {
    File(&'a Path),
    #[cfg(target_os = "linux")]
    InMemory {
        name: &'static str,
        bytes: &'static [u8],
    },
    #[cfg(target_os = "linux")]
    Extracted {
        name: &'static str,
        bytes: &'static [u8],
    },
    /// Only Linux runs its editor in a helper; elsewhere a helper is a file.
    #[cfg(not(target_os = "linux"))]
    Unsupported,
}

impl Candidate<'_> {
    pub(super) fn prepare(&self) -> io::Result<Executable> {
        match *self {
            Self::File(path) => Ok(Executable {
                path: path.to_path_buf(),
                _open: None,
            }),
            #[cfg(target_os = "linux")]
            Self::InMemory { name, bytes } => linux::in_memory(name, bytes),
            #[cfg(target_os = "linux")]
            Self::Extracted { name, bytes } => linux::extracted(name, bytes),
            #[cfg(not(target_os = "linux"))]
            Self::Unsupported => Err(io::ErrorKind::Unsupported.into()),
        }
    }
}

impl HelperProgram {
    /// The ways to start this program, best first: an embedded one from memory, then from
    /// the cache folder.
    pub(super) fn candidates(&self) -> Vec<Candidate<'_>> {
        match *self {
            Self::Path(ref path) => vec![Candidate::File(path)],
            #[cfg(target_os = "linux")]
            Self::Embedded { name, bytes } => vec![
                Candidate::InMemory { name, bytes },
                Candidate::Extracted { name, bytes },
            ],
            #[cfg(not(target_os = "linux"))]
            Self::Embedded { .. } => vec![Candidate::Unsupported],
        }
    }

    /// Whether there is a program at all (an empty embedded one means the plugin was
    /// built without its helper).
    pub fn is_present(&self) -> bool {
        match self {
            Self::Path(path) => path.is_file(),
            Self::Embedded { bytes, .. } => !bytes.is_empty(),
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::fs;
    use std::io::{self, Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::path::{Path, PathBuf};

    use super::Executable;

    /// The program in an anonymous memory file.
    pub(super) fn in_memory(name: &str, bytes: &[u8]) -> io::Result<Executable> {
        // `MFD_EXEC` (Linux 6.3) asks for an executable file where `vm.memfd_noexec=1` makes
        // them non-executable by default; older kernels refuse the flag.
        const MFD_EXEC: libc::c_uint = 0x10;
        let c_name = std::ffi::CString::new(name).map_err(io::Error::other)?;
        let create = |flags| {
            // SAFETY: `c_name` is NUL-terminated and outlives the call.
            unsafe { libc::memfd_create(c_name.as_ptr(), flags) }
        };
        let mut fd = create(libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING | MFD_EXEC);
        if fd < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL) {
            fd = create(libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING);
        }
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `memfd_create` returned a new descriptor (checked non-negative) that
        // nothing else owns.
        let mut memory = fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        memory.write_all(bytes)?;
        // Nothing may change the program after this.
        // SAFETY: `memory` is open for the call; F_ADD_SEALS takes an int seal set.
        let sealed = unsafe {
            libc::fcntl(
                memory.as_raw_fd(),
                libc::F_ADD_SEALS,
                libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE | libc::F_SEAL_SEAL,
            )
        };
        if sealed != 0 {
            return Err(io::Error::last_os_error());
        }
        through_descriptor(&memory)
    }

    /// The program as a file in the user's cache folder (or data folder), written once per
    /// version and checked before each start.
    pub(super) fn extracted(name: &str, bytes: &[u8]) -> io::Result<Executable> {
        let file_name = format!("{name}-{:016x}", fnv1a(bytes));
        let mut last_error = io::Error::new(io::ErrorKind::NotFound, "no cache or data folder");
        for folder in executable_folders() {
            let program = extract_into(&folder, &file_name, bytes);
            match program.and_then(|program| through_descriptor(&program)) {
                Ok(executable) => return Ok(executable),
                Err(error) => {
                    log::warn!(
                        "editor helper: can't run it from {}: {error}",
                        folder.display()
                    );
                    last_error = error;
                }
            }
        }
        Err(last_error)
    }

    /// `program`, executed as `/proc/self/fd/<n>`: the child resolves the path to its own
    /// copy of the descriptor while `execve` opens the program, before close-on-exec
    /// descriptors close. What runs is the file that is open here, whatever its name
    /// points at by then.
    fn through_descriptor(program: &fs::File) -> io::Result<Executable> {
        // Above the helper's socket descriptor and stdio, so the child's `dup2` onto
        // `HELPER_SOCKET_FD` can't close it before `execve` opens it.
        // SAFETY: `program` is open for the call; F_DUPFD_CLOEXEC takes an int lower bound.
        let high = unsafe { libc::fcntl(program.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10) };
        if high < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fcntl` returned a new descriptor (checked non-negative) that nothing
        // else owns.
        let open = unsafe { OwnedFd::from_raw_fd(high) };
        Ok(Executable {
            path: PathBuf::from(format!("/proc/self/fd/{}", open.as_raw_fd())),
            _open: Some(open),
        })
    }

    /// `$XDG_CACHE_HOME/nova`, then `$XDG_DATA_HOME/nova` (with their usual defaults under
    /// `$HOME`).
    fn executable_folders() -> Vec<PathBuf> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let xdg = |variable: &str, fallback: &str| {
            std::env::var_os(variable)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .or_else(|| home.as_ref().map(|home| home.join(fallback)))
                .map(|base| base.join("nova"))
        };
        [
            xdg("XDG_CACHE_HOME", ".cache"),
            xdg("XDG_DATA_HOME", ".local/share"),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// The program's file in `folder`, open and checked ([`open_program`]); written first
    /// when no such file is there. `folder` is made if missing, private to this user.
    pub(super) fn extract_into(
        folder: &Path,
        file_name: &str,
        bytes: &[u8],
    ) -> io::Result<fs::File> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)?;
        let found = fs::metadata(folder)?;
        if !found.is_dir() || !is_ours_alone(&found) {
            return Err(refused(
                "the folder is someone else's, or others can write to it",
            ));
        }
        if mounted_noexec(folder)? {
            return Err(refused("the file system is mounted noexec"));
        }
        let path = folder.join(file_name);
        if let Ok(program) = open_program(&path, bytes) {
            return Ok(program);
        }
        // `write_atomically` writes through a link to the file it names; a link in the
        // program's place is removed instead, so the program is written in the folder.
        if fs::symlink_metadata(&path).is_ok_and(|found| found.file_type().is_symlink()) {
            fs::remove_file(&path)?;
        }
        nova_files::write_atomically(&path, bytes)?;
        // Made runnable through its descriptor, which a file of someone else's refuses.
        open_no_follow(&path)?.set_permissions(fs::Permissions::from_mode(0o700))?;
        open_program(&path, bytes)
    }

    /// Opens the program at `path` if it is one to run as this user's own: a regular file
    /// (not a link), this user's, runnable, writable by nobody else, and holding exactly
    /// `bytes`.
    fn open_program(path: &Path, bytes: &[u8]) -> io::Result<fs::File> {
        let mut program = open_no_follow(path)?;
        let found = program.metadata()?;
        if !found.is_file() || !is_ours_alone(&found) || found.mode() & 0o100 == 0 {
            return Err(refused("the file isn't this user's own program"));
        }
        let mut content = Vec::with_capacity(bytes.len());
        program.read_to_end(&mut content)?;
        if content != bytes {
            return Err(refused("the file isn't the embedded program"));
        }
        Ok(program)
    }

    fn open_no_follow(path: &Path) -> io::Result<fs::File> {
        fs::File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
    }

    /// Whether a file or folder is this user's, with no write permission for anyone else.
    fn is_ours_alone(found: &fs::Metadata) -> bool {
        // SAFETY: `geteuid` takes nothing and always succeeds.
        let user = unsafe { libc::geteuid() };
        found.uid() == user && found.mode() & 0o022 == 0
    }

    fn refused(why: &'static str) -> io::Error {
        io::Error::new(io::ErrorKind::PermissionDenied, why)
    }

    fn mounted_noexec(folder: &Path) -> io::Result<bool> {
        let c_path = std::ffi::CString::new(folder.as_os_str().as_encoded_bytes())
            .map_err(io::Error::other)?;
        // SAFETY: `statvfs` is plain integers, for which all-zero bytes are a valid value.
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: `c_path` is NUL-terminated and `stat` is a live, writable struct.
        if unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(stat.f_flag & libc::ST_NOEXEC != 0)
    }

    /// FNV-1a, 64-bit: a stable name per program version (not a security check; the content
    /// itself is compared before each start).
    pub(super) fn fnv1a(bytes: &[u8]) -> u64 {
        bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    mod extraction {
        use std::fs::{self, File, Permissions};
        use std::io::{ErrorKind, Read, Seek};
        use std::os::unix::fs::PermissionsExt;
        use std::path::PathBuf;

        use super::super::linux::extract_into;

        /// A folder name for one test, removed when dropped.
        struct CacheFolder(PathBuf);

        impl CacheFolder {
            fn new(test: &str) -> Self {
                let name = format!("nova-helper-extract-{test}-{}", std::process::id());
                let path = std::env::temp_dir().join(name);
                let _ = fs::remove_dir_all(&path);
                Self(path)
            }

            fn program(&self) -> PathBuf {
                self.0.join("helper")
            }
        }

        impl Drop for CacheFolder {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        fn mode(path: &std::path::Path) -> u32 {
            fs::metadata(path).unwrap().permissions().mode() & 0o777
        }

        fn content(mut file: File) -> Vec<u8> {
            let mut content = Vec::new();
            file.rewind().unwrap();
            file.read_to_end(&mut content).unwrap();
            content
        }

        #[test]
        fn a_program_is_written_private_and_rewritten_when_its_content_changed() {
            let folder = CacheFolder::new("rewritten");
            let first = extract_into(&folder.0, "helper", b"one").unwrap();
            assert_eq!(content(first), b"one");
            assert_eq!(mode(&folder.0), 0o700);
            assert_eq!(mode(&folder.program()), 0o700);

            fs::write(folder.program(), b"tampered").unwrap();
            let again = extract_into(&folder.0, "helper", b"one").unwrap();
            assert_eq!(content(again), b"one", "the content is checked");
            assert_eq!(fs::read(folder.program()).unwrap(), b"one");
            let names: Vec<_> = fs::read_dir(&folder.0)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert_eq!(names, ["helper"], "no temporary file is left");
        }

        #[test]
        fn the_checked_file_stays_the_one_in_hand_when_its_name_is_replaced() {
            let folder = CacheFolder::new("swapped");
            let checked = extract_into(&folder.0, "helper", b"one").unwrap();
            fs::remove_file(folder.program()).unwrap();
            fs::write(folder.program(), b"swapped in").unwrap();
            assert_eq!(content(checked), b"one");
        }

        #[test]
        fn a_matching_file_that_isnt_a_private_program_is_replaced() {
            let folder = CacheFolder::new("modes");
            drop(extract_into(&folder.0, "helper", b"one").unwrap());
            // The right content, but not runnable; then writable by others.
            for loose in [0o600, 0o777] {
                fs::set_permissions(folder.program(), Permissions::from_mode(loose)).unwrap();
                drop(extract_into(&folder.0, "helper", b"one").unwrap());
                assert_eq!(mode(&folder.program()), 0o700, "was {loose:o}");
            }
        }

        #[test]
        fn a_link_in_place_of_the_program_is_not_followed() {
            let folder = CacheFolder::new("link");
            drop(extract_into(&folder.0, "helper", b"one").unwrap());
            let elsewhere = folder.0.join("elsewhere");
            fs::rename(folder.program(), &elsewhere).unwrap();
            std::os::unix::fs::symlink(&elsewhere, folder.program()).unwrap();

            let program = extract_into(&folder.0, "helper", b"one").unwrap();
            assert_eq!(content(program), b"one");
            let replaced = fs::symlink_metadata(folder.program()).unwrap();
            assert!(replaced.is_file(), "a file took the link's place");
        }

        #[test]
        fn a_folder_others_can_write_to_is_refused() {
            let folder = CacheFolder::new("shared");
            fs::create_dir(&folder.0).unwrap();
            fs::set_permissions(&folder.0, Permissions::from_mode(0o777)).unwrap();
            let error = extract_into(&folder.0, "helper", b"one").unwrap_err();
            assert_eq!(error.kind(), ErrorKind::PermissionDenied);
            assert!(!folder.program().exists(), "nothing was written");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn names_follow_the_content() {
        assert_ne!(linux::fnv1a(b"helper 1"), linux::fnv1a(b"helper 2"));
        assert_eq!(linux::fnv1a(b""), 0xcbf2_9ce4_8422_2325);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_embedded_program_is_offered_from_memory_before_the_cache_folder() {
        // The bytes aren't a program: preparing either way would fail or leave a file.
        // Listing prepares neither.
        let program = HelperProgram::Embedded {
            name: "nova-helper-listing-test",
            bytes: b"not a program",
        };
        let candidates = program.candidates();
        assert!(matches!(candidates[0], Candidate::InMemory { .. }));
        assert!(matches!(candidates[1], Candidate::Extracted { .. }));
    }

    #[test]
    fn a_file_program_is_started_from_its_path() {
        let program = HelperProgram::Path(PathBuf::from("/opt/helper"));
        let candidates = program.candidates();
        assert_eq!(candidates.len(), 1);
        let executable = candidates[0].prepare().unwrap();
        assert_eq!(executable.path(), Path::new("/opt/helper"));
    }

    #[test]
    fn an_empty_embedded_program_is_absent() {
        let program = HelperProgram::Embedded {
            name: "x",
            bytes: &[],
        };
        assert!(!program.is_present());
    }
}
