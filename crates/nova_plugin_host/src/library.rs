//! Loading a CLAP plugin file: finding its binary, `clap_entry`, init and deinit.

use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, Weak};

use clap_sys::entry::clap_plugin_entry;
use clap_sys::factory::plugin_factory::{CLAP_PLUGIN_FACTORY_ID, clap_plugin_factory};
use clap_sys::plugin::clap_plugin_descriptor;
use clap_sys::version::clap_version_is_compatible;

use crate::error::ScanError;
use crate::strings::text;

/// Libraries loaded in this process, by canonical path: CLAP asks hosts to call
/// `init` once per load, so every user of a file shares one.
static LOADED: Mutex<Vec<(PathBuf, Weak<Inner>)>> = Mutex::new(Vec::new());
/// Signalled each time a load has run `deinit` and left [`LOADED`].
static DEINITIALISED: Condvar = Condvar::new();

struct Inner {
    path: PathBuf,
    binary: PathBuf,
    entry: &'static clap_plugin_entry,
}

// SAFETY: the entry is a static table of thread-safe function pointers; CLAP allows
// `get_factory` from any thread, and init/deinit are serialised by `LOADED`.
unsafe impl Send for Inner {}
// SAFETY: as above.
unsafe impl Sync for Inner {}

impl Drop for Inner {
    fn drop(&mut self) {
        // Under the registry lock, so a new load of the same file can't run init while
        // deinit is running (CLAP forbids calling them concurrently).
        let mut loaded = LOADED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(deinit) = self.entry.deinit {
            // SAFETY: init succeeded for this load; this is the matching deinit.
            unsafe { deinit() };
        }
        // Only now may the file be initialised again (`ClapLibrary::load` waits for this).
        let this: *const Self = self;
        loaded.retain(|(_, weak)| !std::ptr::eq(weak.as_ptr(), this));
        DEINITIALISED.notify_all();
        // The binary stays mapped: unloading code that may have left threads, TLS
        // destructors or atexit handlers behind is a classic host crash, and a later load of
        // the same file reuses the mapping (calling init again).
    }
}

/// A loaded and initialised CLAP file (`clap_entry.init` done; `deinit` when the last
/// clone, and every instance created from it, is gone).
#[derive(Clone)]
pub struct ClapLibrary {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for ClapLibrary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClapLibrary")
            .field("path", &self.inner.path)
            .field("binary", &self.inner.binary)
            .finish()
    }
}

impl ClapLibrary {
    /// Loads a `.clap` file (or macOS bundle) and initialises it, or returns the copy
    /// already loaded in this process.
    ///
    /// This runs the plugin's code in this process. Scan unknown files with an
    /// [`OutOfProcessScanner`](crate::OutOfProcessScanner) first, so a crashing plugin takes
    /// down a child process rather than the host.
    ///
    /// # Errors
    ///
    /// - [`ScanError::NotAPlugin`] if the path doesn't exist or isn't a file or bundle.
    /// - [`ScanError::MissingBinary`] if a bundle has no binary to load.
    /// - [`ScanError::Load`] if the operating system refuses the binary.
    /// - [`ScanError::NoEntry`] if it exports no `clap_entry`.
    /// - [`ScanError::IncompatibleVersion`] if it was built for a CLAP version this host
    ///   can't run.
    /// - [`ScanError::InitFailed`] if `clap_entry.init` fails.
    pub fn load(path: &Path) -> Result<Self, ScanError> {
        let canonical = std::fs::canonicalize(path).map_err(|_| ScanError::NotAPlugin {
            path: path.to_path_buf(),
        })?;
        let mut loaded = LOADED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // A load of this file whose last user is going on another thread has not run
        // deinit yet: wait for it, so the plugin sees init, deinit, init and never two
        // inits in a row.
        while let Some((_, weak)) = loaded
            .iter()
            .find(|(loaded_path, _)| *loaded_path == canonical)
        {
            if let Some(inner) = weak.upgrade() {
                return Ok(Self { inner });
            }
            loaded = DEINITIALISED
                .wait(loaded)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        let binary = binary_path(&canonical)?;
        // SAFETY: loading a plugin binary runs its initialisers: the caller chose to host
        // this file (the documented risk of in-process loading).
        let library = unsafe { open(&binary) }.map_err(|error| ScanError::Load {
            message: error.to_string(),
        })?;
        // SAFETY: `clap_entry` is a data symbol; the symbol's value is its address.
        let entry = unsafe { library.get::<*const clap_plugin_entry>(b"clap_entry\0") }
            .map(|symbol| *symbol)
            .map_err(|_| ScanError::NoEntry)?;
        // SAFETY: a non-null `clap_entry` points at the plugin's static entry, which lives
        // as long as the mapping (forever: the library is never unloaded).
        let entry: &'static clap_plugin_entry =
            unsafe { entry.as_ref() }.ok_or(ScanError::NoEntry)?;
        std::mem::forget(library);
        let version = entry.clap_version;
        if !clap_version_is_compatible(version) {
            return Err(ScanError::IncompatibleVersion {
                major: version.major,
                minor: version.minor,
                revision: version.revision,
            });
        }
        let init_path = CString::new(canonical.to_string_lossy().as_bytes()).map_err(|_| {
            ScanError::NotAPlugin {
                path: canonical.clone(),
            }
        })?;
        let init = entry.init.ok_or(ScanError::InitFailed)?;
        // SAFETY: first init of this load, under the registry lock (never concurrent).
        if !unsafe { init(init_path.as_ptr()) } {
            return Err(ScanError::InitFailed);
        }
        let inner = Arc::new(Inner {
            path: canonical.clone(),
            binary,
            entry,
        });
        loaded.push((canonical, Arc::downgrade(&inner)));
        Ok(Self { inner })
    }

    /// The file's canonical path.
    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// The binary inside the bundle (the file itself outside macOS bundles).
    pub fn binary(&self) -> &Path {
        &self.inner.binary
    }

    /// The CLAP version the plugin was built against.
    pub fn clap_version(&self) -> (u32, u32, u32) {
        let version = self.inner.entry.clap_version;
        (version.major, version.minor, version.revision)
    }

    /// The factory with this ID, if the plugin offers it.
    pub(crate) fn raw_factory(&self, id: &CStr) -> Option<*const std::ffi::c_void> {
        let get_factory = self.inner.entry.get_factory?;
        // SAFETY: an initialised entry; the ID is NUL-terminated.
        let factory = unsafe { get_factory(id.as_ptr()) };
        (!factory.is_null()).then_some(factory)
    }

    pub(crate) fn factory(&self) -> Result<&clap_plugin_factory, ScanError> {
        let get_factory = self.inner.entry.get_factory.ok_or(ScanError::NoFactory)?;
        // SAFETY: an initialised entry; the factory ID is NUL-terminated.
        let factory =
            unsafe { get_factory(CLAP_PLUGIN_FACTORY_ID.as_ptr()) } as *const clap_plugin_factory;
        // SAFETY: the factory is static for the life of the (never unloaded) library.
        unsafe { factory.as_ref() }.ok_or(ScanError::NoFactory)
    }

    /// The plugins this file offers.
    ///
    /// # Errors
    ///
    /// [`ScanError::NoFactory`] if the file has no usable plugin factory;
    /// [`ScanError::BadDescriptor`] if a descriptor is null or its ID is null or not UTF-8.
    pub fn descriptors(&self) -> Result<Vec<ClapDescriptor>, ScanError> {
        let factory = self.factory()?;
        let count = factory
            .get_plugin_count
            // SAFETY: `factory` is the plugin factory of a loaded library that `self` keeps loaded.
            .map_or(0, |count| unsafe { count(factory) });
        let get = factory.get_plugin_descriptor.ok_or(ScanError::NoFactory)?;
        (0..count)
            .map(|index| {
                // SAFETY: index < count, on an initialised factory.
                let descriptor = unsafe { get(factory, index).as_ref() }.ok_or_else(|| {
                    ScanError::BadDescriptor {
                        index,
                        message: "null descriptor".into(),
                    }
                })?;
                ClapDescriptor::read(index, descriptor)
            })
            .collect()
    }
}

/// A plugin's CLAP descriptor, copied out of the library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClapDescriptor {
    /// Position in the factory.
    pub index: u32,
    /// The plugin's ID (`com.vendor.plugin`).
    pub id: String,
    /// Display name.
    pub name: String,
    /// Vendor name; empty when it gives none (as are the other text fields).
    pub vendor: String,
    /// Vendor or product website.
    pub url: String,
    /// Manual URL.
    pub manual_url: String,
    /// Support URL.
    pub support_url: String,
    /// Version string.
    pub version: String,
    /// One-line description.
    pub description: String,
    /// CLAP feature strings (`instrument`, `audio-effect`, `stereo`...), at most 256.
    pub features: Vec<String>,
    /// The CLAP version the plugin was built against, `(major, minor, revision)`.
    pub clap_version: (u32, u32, u32),
}

/// Features after this many are ignored (a guard against an unterminated list).
const MAX_FEATURES: usize = 256;

impl ClapDescriptor {
    fn read(index: u32, raw: &clap_plugin_descriptor) -> Result<Self, ScanError> {
        if raw.id.is_null() {
            return Err(ScanError::BadDescriptor {
                index,
                message: "null plugin ID".into(),
            });
        }
        // SAFETY: non-null and NUL-terminated per the CLAP ABI.
        let id = unsafe { CStr::from_ptr(raw.id) }
            .to_str()
            .map_err(|_| ScanError::BadDescriptor {
                index,
                message: "plugin ID isn't UTF-8".into(),
            })?
            .to_owned();
        let mut features = Vec::new();
        if !raw.features.is_null() {
            for offset in 0..MAX_FEATURES {
                // SAFETY: a NULL-terminated array of C strings.
                let feature = unsafe { *raw.features.add(offset) };
                if feature.is_null() {
                    break;
                }
                features.push(text(feature));
            }
        }
        Ok(Self {
            index,
            id,
            name: text(raw.name),
            vendor: text(raw.vendor),
            url: text(raw.url),
            manual_url: text(raw.manual_url),
            support_url: text(raw.support_url),
            version: text(raw.version),
            description: text(raw.description),
            features,
            clap_version: (
                raw.clap_version.major,
                raw.clap_version.minor,
                raw.clap_version.revision,
            ),
        })
    }
}

/// The binary to load for a `.clap` path: on macOS a bundle's `CFBundleExecutable` in
/// `Contents/MacOS` (or the only file there), elsewhere the file itself.
///
/// # Errors
///
/// [`ScanError::NotAPlugin`] if the path is neither a file nor a directory;
/// [`ScanError::MissingBinary`] if a bundle has no `CFBundleExecutable` file and not
/// exactly one file in `Contents/MacOS`.
pub fn binary_path(path: &Path) -> Result<PathBuf, ScanError> {
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    if !path.is_dir() {
        return Err(ScanError::NotAPlugin {
            path: path.to_path_buf(),
        });
    }
    let macos = path.join("Contents").join("MacOS");
    if let Some(executable) = bundle_executable(&path.join("Contents").join("Info.plist")) {
        let binary = macos.join(executable);
        if binary.is_file() {
            return Ok(binary);
        }
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&macos)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_file())
                .collect()
        })
        .unwrap_or_default();
    match files.len() {
        1 => Ok(files.remove(0)),
        _ => Err(ScanError::MissingBinary {
            path: path.to_path_buf(),
        }),
    }
}

/// `CFBundleExecutable` from an Info.plist (XML or binary), if readable.
fn bundle_executable(info: &Path) -> Option<String> {
    let value = plist::Value::from_file(info).ok()?;
    let name = value
        .as_dictionary()?
        .get("CFBundleExecutable")?
        .as_string()?;
    // A name, not a path out of the bundle.
    (!name.is_empty() && !name.contains('/') && !name.contains('\\') && name != "..")
        .then(|| name.to_owned())
}

/// Opens a plugin binary. Linux binds every symbol now (`RTLD_NOW`): a library that needs
/// one its system lacks fails here, in the scanner, rather than when the host first calls
/// the missing function mid-session. Elsewhere libloading's defaults (lazy binding on macOS,
/// `LoadLibraryExW` on Windows) are kept.
///
/// # Safety
///
/// Loading runs the library's initialisers.
unsafe fn open(binary: &std::path::Path) -> Result<libloading::Library, libloading::Error> {
    #[cfg(target_os = "linux")]
    {
        use libloading::os::unix::{Library, RTLD_LOCAL, RTLD_NOW};
        // SAFETY: as the caller's.
        unsafe { Library::open(Some(binary), RTLD_NOW | RTLD_LOCAL) }.map(Into::into)
    }
    #[cfg(not(target_os = "linux"))]
    // SAFETY: as the caller's.
    unsafe {
        libloading::Library::new(binary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nova-lib-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_bundles_binary_comes_from_its_info_plist() {
        let dir = scratch("plist");
        let bundle = dir.join("Thing.clap");
        std::fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        std::fs::write(bundle.join("Contents/MacOS/Real"), b"").unwrap();
        std::fs::write(bundle.join("Contents/MacOS/Other"), b"").unwrap();
        std::fs::write(
            bundle.join("Contents/Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>CFBundleExecutable</key><string>Real</string></dict></plist>"#,
        )
        .unwrap();
        assert_eq!(
            binary_path(&bundle).unwrap(),
            bundle.join("Contents/MacOS/Real")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_bundle_without_a_plist_uses_its_only_binary_and_otherwise_fails() {
        let dir = scratch("noplist");
        let bundle = dir.join("Thing.clap");
        std::fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        assert_eq!(
            binary_path(&bundle),
            Err(ScanError::MissingBinary {
                path: bundle.clone()
            })
        );
        std::fs::write(bundle.join("Contents/MacOS/Only"), b"").unwrap();
        assert_eq!(
            binary_path(&bundle).unwrap(),
            bundle.join("Contents/MacOS/Only")
        );
        // A plist naming a path outside the bundle is ignored.
        std::fs::write(
            bundle.join("Contents/Info.plist"),
            r#"<plist version="1.0"><dict><key>CFBundleExecutable</key><string>../../../x</string></dict></plist>"#,
        )
        .unwrap();
        assert_eq!(
            binary_path(&bundle).unwrap(),
            bundle.join("Contents/MacOS/Only")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn files_that_arent_plugins_fail_to_load_with_a_reason() {
        let dir = scratch("bad");
        assert!(matches!(
            ClapLibrary::load(&dir.join("missing.clap")),
            Err(ScanError::NotAPlugin { .. })
        ));
        let garbage = dir.join("garbage.clap");
        std::fs::write(&garbage, b"this is not a shared library").unwrap();
        assert!(matches!(
            ClapLibrary::load(&garbage),
            Err(ScanError::Load { .. })
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
