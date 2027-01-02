//! Finding the helper program that scans plugins and runs them out of process, and the
//! folder a hosting product keeps its files in.
//!
//! The helper is any executable that calls `nova_plugin_host::helper_main()` first:
//! `nova-plugin-scanner` (built by `cargo build -p nova_plugin_host --features vst3 --bin
//! nova-plugin-scanner`; without the feature it scans CLAP, AU and LV2 only). An application
//! can re-run itself; a plugin can't (its binary is a library), so it looks for the helper
//! in its bundle and next to it. `nova build` puts it there, signed, for every plugin that
//! depends on nova_plugin_host.

use std::path::{Path, PathBuf};

#[cfg(unix)]
mod accounts;

#[cfg(unix)]
use accounts::{SystemAccounts, group_is_owners_alone};

/// The helper's file name in a bundle's `Contents/Helpers`. Beside a plugin that is one
/// file it is named after that file instead ([`nova_files::helper_beside`]).
pub const HELPER_NAME: &str = if cfg!(windows) {
    "nova-plugin-scanner.exe"
} else {
    "nova-plugin-scanner"
};

/// The extension of an executable's file name here.
const EXECUTABLE_EXTENSION: &str = if cfg!(windows) { ".exe" } else { "" };

/// Names the helper to use, before any other place is looked at.
pub const HELPER_ENV: &str = "NOVA_HOST_HELPER";

/// Where a helper could be, in the order they are tried: `$NOVA_HOST_HELPER`; inside the
/// bundle `binary` is in (`Contents/Helpers`, `Contents/MacOS`, `Contents/Resources`), or
/// next to `binary` when it isn't in a bundle, named after it (`Rack Plugin Scanner.exe`
/// beside `Rack.clap`); and, only with `dev` (debug builds), the
/// `target/release` and `target/debug` folders of the workspace this crate was built in.
/// A release build never looks at build-machine paths: on a user's machine whoever can
/// write there would choose the program the plugin runs.
pub fn helper_candidates(binary: Option<&Path>, env: Option<PathBuf>, dev: bool) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = env.into_iter().collect();
    if let Some(binary) = binary {
        let contents = binary
            .ancestors()
            .find(|dir| dir.file_name().is_some_and(|name| name == "Contents"));
        if let Some(contents) = contents {
            for folder in ["Helpers", "MacOS", "Resources"] {
                candidates.push(contents.join(folder).join(HELPER_NAME));
            }
        } else if let Some(helper) = nova_files::helper_beside(binary, EXECUTABLE_EXTENSION) {
            candidates.push(helper);
        }
    }
    // Debug builds only, so a release binary doesn't even hold the build machine's path.
    #[cfg(debug_assertions)]
    if dev {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        for profile in ["release", "debug"] {
            candidates.push(workspace.join(profile).join(HELPER_NAME));
        }
    }
    #[cfg(not(debug_assertions))]
    let _ = dev;
    candidates
}

/// Why a candidate helper wasn't used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UntrustedHelper {
    /// The candidate as found (before following links).
    pub path: PathBuf,
    /// Why it was refused.
    pub reason: String,
}

impl std::fmt::Display for UntrustedHelper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} isn't used: {}", self.path.display(), self.reason)
    }
}

impl std::error::Error for UntrustedHelper {}

/// The program to run for `path`, once it is known to be safe: a regular file that only
/// this user, root and the system's administrators can replace. On Unix that is `path`
/// with every link followed, since those are the folders that were checked: a link left
/// in the path could be pointed elsewhere afterwards. Elsewhere than Unix, `path` itself,
/// checked only to be a file.
///
/// On Unix the file and every folder above it must:
///
/// - belong to this user or to root;
/// - not be writable by everyone, except a folder with the sticky bit (as `/tmp`), where
///   only an entry's owner can replace it;
/// - not be writable by its group, except a sticky folder, a group that is its owner's
///   alone (the private group Linux distributions give each user: the owner's primary
///   group, named after the owner, that no other account is in), or on macOS an entry
///   that belongs to root and to the `admin` or `wheel` group. That is how the system
///   keeps `/Applications` and `/Library/Audio/Plug-Ins`, where everything installed for
///   all users lives: their members administer the machine and can already become root.
///
/// # Errors
///
/// [`UntrustedHelper`] with the reason when `path` can't be resolved or read, isn't a
/// file, or (on Unix) it or a folder above it fails a rule above.
pub fn check_trusted(path: &Path) -> Result<PathBuf, UntrustedHelper> {
    let refuse = |reason: String| UntrustedHelper {
        path: path.to_path_buf(),
        reason,
    };
    #[cfg(unix)]
    let program = path
        .canonicalize()
        .map_err(|error| refuse(error.to_string()))?;
    #[cfg(not(unix))]
    let program = path.to_path_buf();
    let meta = std::fs::metadata(&program).map_err(|error| refuse(error.to_string()))?;
    if !meta.is_file() {
        return Err(refuse("not a file".into()));
    }
    #[cfg(unix)]
    {
        // SAFETY: geteuid has no preconditions.
        let me = unsafe { libc::geteuid() };
        let owners_alone = |owner, group| group_is_owners_alone(&SystemAccounts, owner, group);
        if let Some(reason) = Entry::of(&meta).open_to_others(me, owners_alone) {
            return Err(refuse(reason));
        }
        for dir in program.ancestors().skip(1) {
            let meta = std::fs::metadata(dir).map_err(|error| refuse(error.to_string()))?;
            if let Some(reason) = Entry::of(&meta).open_to_others(me, owners_alone) {
                return Err(refuse(format!("its folder {}: {reason}", dir.display())));
            }
        }
    }
    Ok(program)
}

/// The groups whose members administer the machine, as group IDs: an entry root owns
/// may be writable by one of them (see [`check_trusted`]). macOS's `wheel` and `admin`,
/// whose IDs the system fixes; no other system here has the convention.
#[cfg(unix)]
const ADMIN_GROUPS: &[u32] = if cfg!(target_os = "macos") {
    &[0, 80]
} else {
    &[]
};

/// What [`check_trusted`] reads of a file or folder.
#[cfg(unix)]
#[derive(Debug, Clone, Copy)]
struct Entry {
    owner: u32,
    group: u32,
    mode: u32,
    folder: bool,
}

#[cfg(unix)]
impl Entry {
    fn of(meta: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            owner: meta.uid(),
            group: meta.gid(),
            mode: meta.mode(),
            folder: meta.is_dir(),
        }
    }

    /// Why a user other than `me`, root and the administrators could replace this entry
    /// (for a folder, an entry in it); `None` when none can. `owners_alone(owner, group)`
    /// says whether a group has no member but that owner; it is asked only about an entry
    /// that only its group's write access leaves open.
    fn open_to_others(
        self,
        me: u32,
        owners_alone: impl FnOnce(u32, u32) -> bool,
    ) -> Option<String> {
        const ROOT: u32 = 0;
        if self.owner != me && self.owner != ROOT {
            return Some(format!(
                "owned by user {}, not by this user or root",
                self.owner
            ));
        }
        let sticky = self.folder && self.mode & 0o1000 != 0;
        let (group_writable, world_writable) = (self.mode & 0o020 != 0, self.mode & 0o002 != 0);
        if sticky || !(world_writable || group_writable) {
            return None;
        }
        let group_administers = self.owner == ROOT && ADMIN_GROUPS.contains(&self.group);
        if !world_writable && (group_administers || owners_alone(self.owner, self.group)) {
            return None;
        }
        Some(format!(
            "writable by other users (mode {:o}, group {})",
            self.mode & 0o777,
            self.group
        ))
    }
}

/// Why [`locate_helper`] found no helper to run.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum HelperError {
    /// None of the places a helper may be in holds one.
    Missing,
    /// Every helper found was refused: each, with its reason.
    Untrusted(Vec<UntrustedHelper>),
}

impl std::fmt::Display for HelperError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => write!(
                f,
                "no {HELPER_NAME} in the plugin's bundle: `nova build` puts it in Contents/Helpers (beside a single-file plugin, as `<name> Plugin Scanner`); otherwise build it with `cargo build -p nova_plugin_host --features vst3 --bin nova-plugin-scanner`, put it there, or set {HELPER_ENV}"
            ),
            Self::Untrusted(refused) => {
                for (index, helper) in refused.iter().enumerate() {
                    if index > 0 {
                        f.write_str("; ")?;
                    }
                    helper.fmt(f)?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for HelperError {}

/// The first trusted helper (see [`helper_candidates`]) for the binary this code is in, as
/// the path [`check_trusted`] says to run, or why there is none.
///
/// # Errors
///
/// - [`HelperError::Missing`]: no candidate exists.
/// - [`HelperError::Untrusted`]: every candidate that exists was refused by
///   [`check_trusted`].
pub fn locate_helper() -> Result<PathBuf, HelperError> {
    let env = std::env::var_os(HELPER_ENV).map(PathBuf::from);
    let mut refused = Vec::new();
    for path in helper_candidates(own_binary().as_deref(), env, cfg!(debug_assertions)) {
        if !path.exists() {
            continue;
        }
        match check_trusted(&path) {
            Ok(program) => return Ok(program),
            Err(error) => {
                log::warn!("{error}");
                refused.push(error);
            }
        }
    }
    Err(if refused.is_empty() {
        HelperError::Missing
    } else {
        HelperError::Untrusted(refused)
    })
}

/// The library or executable this code was linked into (a plugin's own binary, not the
/// DAW's).
pub(crate) fn own_binary() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        let mut info = std::mem::MaybeUninit::<libc::Dl_info>::zeroed();
        let address = own_binary as *const () as *const libc::c_void;
        // SAFETY: dladdr fills `info` for an address inside a loaded image; the function's
        // own address always is.
        let found = unsafe { libc::dladdr(address, info.as_mut_ptr()) };
        if found == 0 {
            return None;
        }
        // SAFETY: dladdr succeeded, so `info` is initialised.
        let info = unsafe { info.assume_init() };
        if info.dli_fname.is_null() {
            return None;
        }
        // SAFETY: a NUL-terminated path owned by the dynamic loader.
        let name = unsafe { std::ffi::CStr::from_ptr(info.dli_fname) };
        use std::os::unix::ffi::OsStrExt;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(name.to_bytes())))
    }
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::Foundation::HMODULE;
        use windows_sys::Win32::System::LibraryLoader::{
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            GetModuleFileNameW, GetModuleHandleExW,
        };

        // The module this function is in: the plugin's DLL, not the host's executable
        // (which `current_exe` would name).
        let mut module: HMODULE = std::ptr::null_mut();
        // SAFETY: with FROM_ADDRESS the "name" argument is an address inside a module, and
        // UNCHANGED_REFCOUNT means there is no handle to release afterwards.
        let found = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                own_binary as *const () as *const u16,
                &mut module,
            )
        };
        if found == 0 {
            return None;
        }
        // Long paths: grow until the name fits (a full buffer means it was cut).
        let mut buffer = vec![0u16; 512];
        loop {
            // SAFETY: the buffer is valid for `buffer.len()` UTF-16 units.
            let written =
                unsafe { GetModuleFileNameW(module, buffer.as_mut_ptr(), buffer.len() as u32) }
                    as usize;
            if written == 0 {
                return None;
            }
            if written < buffer.len() {
                return Some(PathBuf::from(OsString::from_wide(&buffer[..written])));
            }
            if buffer.len() >= 32_768 {
                return None;
            }
            buffer.resize(buffer.len() * 2, 0);
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

/// The folder a hosting product named `product` keeps its plugin list, favourites and
/// logs in: `~/Library/Application Support/<product>` (macOS), `%APPDATA%\<product>`
/// (Windows), `$XDG_DATA_HOME/<product>` or `~/.local/share/<product>` (elsewhere).
pub fn data_dir(product: &str) -> Option<PathBuf> {
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    let base = if cfg!(target_os = "macos") {
        home()?.join("Library").join("Application Support")
    } else if cfg!(windows) {
        PathBuf::from(std::env::var_os("APPDATA")?)
    } else {
        match std::env::var_os("XDG_DATA_HOME") {
            Some(dir) => PathBuf::from(dir),
            None => home()?.join(".local").join("share"),
        }
    };
    Some(base.join(product))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bundled_helper_is_looked_for_inside_the_bundle_only() {
        let binary = Path::new("/Plugins/Rack.clap/Contents/MacOS/Rack");
        let release = helper_candidates(Some(binary), Some("/custom/helper".into()), false);
        assert_eq!(
            release,
            vec![
                PathBuf::from("/custom/helper"),
                Path::new("/Plugins/Rack.clap/Contents/Helpers").join(HELPER_NAME),
                Path::new("/Plugins/Rack.clap/Contents/MacOS").join(HELPER_NAME),
                Path::new("/Plugins/Rack.clap/Contents/Resources").join(HELPER_NAME),
            ],
            "no build-machine paths and nothing outside the bundle in a release build"
        );
        let dev = helper_candidates(Some(binary), None, true);
        assert!(
            dev.last()
                .unwrap()
                .ends_with(Path::new("debug").join(HELPER_NAME))
        );
    }

    #[test]
    fn a_plain_file_looks_beside_itself_for_a_helper_named_after_it() {
        let candidates = helper_candidates(Some(Path::new("/opt/Rack.clap")), None, false);
        let name = format!("Rack Plugin Scanner{EXECUTABLE_EXTENSION}");
        assert_eq!(candidates, vec![Path::new("/opt").join(name)]);
    }

    #[cfg(unix)]
    #[test]
    fn helpers_others_could_replace_are_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("nova-host-kit-trust-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let helper = dir.join(HELPER_NAME);
        std::fs::write(&helper, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        let program = helper.canonicalize().unwrap();
        assert_eq!(check_trusted(&helper), Ok(program.clone()));

        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o777)).unwrap();
        let error = check_trusted(&helper).unwrap_err();
        assert!(
            error
                .reason
                .starts_with("writable by other users (mode 777"),
            "{error}"
        );

        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        let error = check_trusted(&helper).unwrap_err();
        assert!(error.reason.starts_with("its folder"), "{error}");
        // A sticky world-writable folder (as /tmp) only lets owners replace entries.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o1777)).unwrap();
        assert_eq!(check_trusted(&helper), Ok(program));

        assert!(check_trusted(&dir).is_err(), "a folder isn't a program");
        assert!(check_trusted(&dir.join("missing")).is_err());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A link's own folder is never trusted, because the link is never run: the program
    /// is the file it led to when the folders above that file were checked.
    #[cfg(unix)]
    #[test]
    fn a_link_to_a_helper_runs_the_helper_it_led_to() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::testing::scratch("trust-link");
        let (safe, open) = (dir.join("safe"), dir.join("open"));
        for (folder, mode) in [(&safe, 0o755), (&open, 0o777)] {
            std::fs::create_dir_all(folder).unwrap();
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        let helper = safe.join(HELPER_NAME);
        std::fs::write(&helper, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        let link = open.join(HELPER_NAME);
        std::os::unix::fs::symlink(&helper, &link).unwrap();

        let program = check_trusted(&link).unwrap();
        assert_eq!(program, helper.canonicalize().unwrap());
        assert!(!program.starts_with(open.canonicalize().unwrap()));

        // Pointed at a file anyone can replace, the link is refused for that file.
        let loose = open.join("loose");
        std::fs::write(&loose, b"#!/bin/sh\n").unwrap();
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&loose, &link).unwrap();
        let error = check_trusted(&link).unwrap_err();
        assert!(error.reason.starts_with("its folder"), "{error}");
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    const ME: u32 = 501;
    #[cfg(unix)]
    const SOMEONE_ELSE: u32 = 502;

    /// A group with other members, as far as the rule is told.
    #[cfg(unix)]
    fn shared_group(_owner: u32, _group: u32) -> bool {
        false
    }

    #[cfg(unix)]
    fn folder(owner: u32, group: u32, mode: u32) -> Entry {
        Entry {
            owner,
            group,
            mode,
            folder: true,
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_this_user_and_root_may_own_what_leads_to_a_helper() {
        assert_eq!(folder(ME, 20, 0o755).open_to_others(ME, shared_group), None);
        assert_eq!(folder(0, 0, 0o755).open_to_others(ME, shared_group), None);
        assert_eq!(
            folder(SOMEONE_ELSE, 20, 0o755).open_to_others(ME, shared_group),
            Some("owned by user 502, not by this user or root".into())
        );
        // Not even in a sticky folder's place: its owner replaces what they like.
        assert!(
            folder(SOMEONE_ELSE, 20, 0o1777)
                .open_to_others(ME, shared_group)
                .is_some()
        );
    }

    #[cfg(unix)]
    #[test]
    fn write_access_for_everyone_passes_only_with_the_sticky_bit() {
        assert_eq!(
            folder(0, 0, 0o777).open_to_others(ME, shared_group),
            Some("writable by other users (mode 777, group 0)".into()),
            "even root's, even with an administrators' group"
        );
        assert_eq!(folder(0, 0, 0o1777).open_to_others(ME, shared_group), None);
        let file = Entry {
            folder: false,
            ..folder(ME, 20, 0o1777)
        };
        assert!(
            file.open_to_others(ME, shared_group).is_some(),
            "the sticky bit protects a folder's entries, not a file"
        );
    }

    #[cfg(unix)]
    #[test]
    fn group_write_access_passes_only_for_the_systems_administrators() {
        const STAFF: u32 = 20;
        const ADMIN: u32 = 80;
        const WHEEL: u32 = 0;
        // Every user is in `staff`.
        assert_eq!(
            folder(0, STAFF, 0o775).open_to_others(ME, shared_group),
            Some("writable by other users (mode 775, group 20)".into())
        );
        // A folder of this user's that a group can write is whoever is in that group's.
        assert!(
            folder(ME, ADMIN, 0o775)
                .open_to_others(ME, shared_group)
                .is_some()
        );
        assert_eq!(
            folder(ME, STAFF, 0o1775).open_to_others(ME, shared_group),
            None
        );
        // `/Applications` and `/Library/Audio/Plug-Ins/*` as macOS makes them.
        let system = cfg!(target_os = "macos");
        assert_eq!(
            folder(0, ADMIN, 0o775)
                .open_to_others(ME, shared_group)
                .is_none(),
            system
        );
        assert_eq!(
            folder(0, WHEEL, 0o775)
                .open_to_others(ME, shared_group)
                .is_none(),
            system
        );
    }

    /// `~/.clap` and `target/` as a Linux distribution with user-private groups and a
    /// umask of 002 makes them: `775 me:me`.
    #[cfg(unix)]
    #[test]
    fn group_write_access_passes_for_a_group_that_is_the_owners_alone() {
        const PRIVATE: u32 = 1000;
        let private_group = |owner, group| (owner, group) == (ME, PRIVATE);
        assert_eq!(
            folder(ME, PRIVATE, 0o775).open_to_others(ME, private_group),
            None
        );
        assert_eq!(
            folder(ME, PRIVATE, 0o777).open_to_others(ME, private_group),
            Some("writable by other users (mode 777, group 1000)".into()),
            "write access for everyone is no one's private matter"
        );
        assert!(
            folder(ME, 20, 0o775)
                .open_to_others(ME, private_group)
                .is_some()
        );
        assert!(
            folder(SOMEONE_ELSE, PRIVATE, 0o775)
                .open_to_others(ME, |_, _| true)
                .is_some(),
            "someone else's folder, whatever its group"
        );
    }

    /// The folders a product installed for all users lives under.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_systems_own_install_folders_lead_to_a_trusted_helper() {
        // SAFETY: geteuid has no preconditions.
        let me = unsafe { libc::geteuid() };
        for path in ["/Applications", "/Library", "/Library/Audio/Plug-Ins"] {
            let meta = std::fs::metadata(path).unwrap();
            assert_eq!(
                Entry::of(&meta).open_to_others(me, shared_group),
                None,
                "{path}"
            );
        }
    }

    #[test]
    fn the_test_binary_knows_where_it_is() {
        let binary = own_binary().expect("dladdr finds the test binary");
        assert!(binary.exists(), "{}", binary.display());
    }
}
