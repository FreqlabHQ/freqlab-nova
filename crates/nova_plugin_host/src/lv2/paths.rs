//! Files a plugin's state names (LV2 `state:mapPath`, `state:makePath`,
//! `state:freePath`).
//!
//! A plugin hands the host a file's path to store and gets back the form it stores; this
//! host stores the path as it is, so state names files where they are on this machine.
//! Files a plugin makes for its state go in a folder of the plugin's own under the user's
//! data folder, and a relative path it stored is found there. Paths the host hands out
//! are allocated with the C allocator: a plugin may free them itself.

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Component, Path, PathBuf};

use super::ffi::Feature;

pub(crate) const MAP_PATH: &str = "http://lv2plug.in/ns/ext/state#mapPath";
pub(crate) const MAKE_PATH: &str = "http://lv2plug.in/ns/ext/state#makePath";
pub(crate) const FREE_PATH: &str = "http://lv2plug.in/ns/ext/state#freePath";

/// `LV2_State_Map_Path`.
#[repr(C)]
struct MapPath {
    handle: *mut c_void,
    abstract_path: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_char,
    absolute_path: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_char,
}

/// `LV2_State_Make_Path`.
#[repr(C)]
struct MakePath {
    handle: *mut c_void,
    path: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_char,
}

/// `LV2_State_Free_Path`.
#[repr(C)]
struct FreePath {
    handle: *mut c_void,
    free_path: unsafe extern "C" fn(*mut c_void, *mut c_char),
}

/// The three features and the folder they make files in, at addresses that stay put.
pub(crate) struct Paths {
    _folder: Box<PathBuf>,
    _map: Box<MapPath>,
    _make: Box<MakePath>,
    _free: Box<FreePath>,
    _uris: Vec<CString>,
    list: Vec<Feature>,
}

// SAFETY: the features point at the boxes `Paths` owns, which no call changes; the
// callbacks only read the folder.
unsafe impl Send for Paths {}
// SAFETY: as above.
unsafe impl Sync for Paths {}

impl Paths {
    /// The features for a plugin whose state's files go in `folder`.
    pub(crate) fn new(folder: PathBuf) -> Self {
        let mut folder = Box::new(folder);
        let handle = (&mut *folder as *mut PathBuf).cast::<c_void>();
        let mut map = Box::new(MapPath {
            handle,
            abstract_path,
            absolute_path,
        });
        let mut make = Box::new(MakePath {
            handle,
            path: make_path,
        });
        let mut free = Box::new(FreePath { handle, free_path });
        let given: [(&str, *mut c_void); 3] = [
            (MAP_PATH, (&mut *map as *mut MapPath).cast()),
            (MAKE_PATH, (&mut *make as *mut MakePath).cast()),
            (FREE_PATH, (&mut *free as *mut FreePath).cast()),
        ];
        let uris: Vec<CString> = given
            .iter()
            .filter_map(|(uri, _)| CString::new(*uri).ok())
            .collect();
        let list = uris
            .iter()
            .zip(given)
            .map(|(uri, (_, data))| Feature {
                uri: uri.as_ptr(),
                data,
            })
            .collect();
        Self {
            _folder: folder,
            _map: map,
            _make: make,
            _free: free,
            _uris: uris,
            list,
        }
    }

    /// The features, valid while `self` is.
    pub(crate) fn features(&self) -> impl Iterator<Item = *const Feature> {
        self.list.iter().map(|feature| feature as *const Feature)
    }
}

/// The folder for the files of a plugin's state: `Freqlab Nova/LV2 State/<plugin>` in the
/// user's data folder (the temporary folder without one).
pub(crate) fn folder_for(plugin_uri: &str) -> PathBuf {
    let name: String = plugin_uri
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("Freqlab Nova")
        .join("LV2 State")
        .join(name)
}

/// Whether `path` names a file on this machine: not [`names_elsewhere`], and on Windows
/// either a path on a drive (`C:\...`, `\\?\C:\...`) or a relative one. Paths from a
/// state or a preset are checked before a plugin is handed them.
pub(crate) fn is_local(path: &str) -> bool {
    let here = !path.contains('\0') && !names_elsewhere(path.as_bytes());
    #[cfg(windows)]
    {
        use std::path::Prefix;
        let on_a_drive = match Path::new(path).components().next() {
            Some(Component::Prefix(prefix)) => {
                matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            }
            Some(Component::RootDir) => false,
            _ => true,
        };
        here && on_a_drive
    }
    #[cfg(not(windows))]
    here
}

/// Whether a value reads as a path or file URI that would have the system reach out to
/// another machine or a device: a network share (`//server/share`, `\\server\share`), an
/// NT path (`\??\UNC\...`), or a `file:` URI naming a host or, once decoded, one of those.
/// The value is read as a plugin reads text: up to its first NUL, as bytes.
///
/// Checked on every text value a state or a preset gives a plugin (a path, a string, a
/// URI), since a plugin may take a string for a path. What a plugin keeps in values of its
/// own format (a chunk, an object) is its own to read, as with any plugin format's state.
pub(crate) fn names_elsewhere(value: &[u8]) -> bool {
    let value = value.split(|byte| *byte == 0).next().unwrap_or_default();
    let separator = |byte: &u8| *byte == b'/' || *byte == b'\\';
    let starts = |prefix: &[u8]| value.starts_with(prefix);
    // `\\?\C:\...` is a drive here, written so Windows takes it as it is: only that
    // spelling, with no `..` that a plugin tidying the path could climb out by.
    let verbatim_drive = value.starts_with(br"\\?\")
        && value.get(4).is_some_and(u8::is_ascii_alphabetic)
        && value.get(5) == Some(&b':')
        && matches!(value.get(6), None | Some(b'\\'))
        && !value.split(separator).any(|part| part == b"..");
    if value.len() >= 2 && separator(&value[0]) && separator(&value[1]) && !verbatim_drive {
        return true;
    }
    if starts(b"\\??\\") || starts(b"/??/") {
        return true;
    }
    if value.len() >= 5 && value[..5].eq_ignore_ascii_case(b"file:") {
        // Only a `file:` URI this host reads as a file here (no host, or `localhost`),
        // and whose path isn't itself one of the above.
        let Ok(text) = std::str::from_utf8(value) else {
            return true;
        };
        let uri = format!("file:{}", &text[5..]);
        return match super::store::file_uri_to_path(&uri) {
            Some(path) => path
                .to_str()
                .is_none_or(|path| names_elsewhere(path.as_bytes())),
            None => true,
        };
    }
    false
}

/// A copy of `text` from the C allocator, for the plugin to free; null for text with a NUL.
fn c_copy(text: &str) -> *mut c_char {
    let Ok(text) = CString::new(text) else {
        return std::ptr::null_mut();
    };
    let bytes = text.as_bytes_with_nul();
    // SAFETY: room for the bytes and their NUL, filled before it is handed out.
    unsafe {
        let copy = libc::malloc(bytes.len()).cast::<c_char>();
        if !copy.is_null() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr().cast::<c_char>(), copy, bytes.len());
        }
        copy
    }
}

/// The text a plugin passed, if it is UTF-8.
///
/// # Safety
///
/// `text` is null or NUL-terminated, valid for the call.
unsafe fn text<'a>(text: *const c_char) -> Option<&'a str> {
    if text.is_null() {
        return None;
    }
    // SAFETY: as the caller promises.
    unsafe { CStr::from_ptr(text) }.to_str().ok()
}

/// The folder the handle points to.
///
/// # Safety
///
/// `handle` is null or the folder `Paths` keeps, alive as long as the features.
unsafe fn folder<'a>(handle: *mut c_void) -> Option<&'a Path> {
    // SAFETY: as the caller promises.
    unsafe { handle.cast::<PathBuf>().as_ref() }.map(PathBuf::as_path)
}

/// A path relative to the folder that stays in it: no root, no `..`.
fn within(relative: &str) -> Option<&Path> {
    let path = Path::new(relative);
    path.components()
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
        .then_some(path)
}

unsafe extern "C" fn abstract_path(_: *mut c_void, path: *const c_char) -> *mut c_char {
    // SAFETY: the plugin's NUL-terminated path.
    unsafe { text(path) }.map_or(std::ptr::null_mut(), c_copy)
}

unsafe extern "C" fn absolute_path(handle: *mut c_void, path: *const c_char) -> *mut c_char {
    // SAFETY: the plugin's NUL-terminated path.
    let Some(path) = (unsafe { text(path) }).filter(|path| is_local(path)) else {
        return std::ptr::null_mut();
    };
    if Path::new(path).is_absolute() {
        return c_copy(path);
    }
    // SAFETY: the handle the features were made with.
    let (Some(folder), Some(relative)) = (unsafe { folder(handle) }, within(path)) else {
        return std::ptr::null_mut();
    };
    folder
        .join(relative)
        .to_str()
        .map_or(std::ptr::null_mut(), c_copy)
}

unsafe extern "C" fn make_path(handle: *mut c_void, path: *const c_char) -> *mut c_char {
    // SAFETY: as above.
    let (Some(folder), Some(relative)) = (unsafe { folder(handle) }, unsafe { text(path) }) else {
        return std::ptr::null_mut();
    };
    let Some(relative) = within(relative) else {
        return std::ptr::null_mut();
    };
    let made = folder.join(relative);
    if let Some(parent) = made.parent()
        && std::fs::create_dir_all(parent).is_err()
    {
        return std::ptr::null_mut();
    }
    made.to_str().map_or(std::ptr::null_mut(), c_copy)
}

unsafe extern "C" fn free_path(_: *mut c_void, path: *mut c_char) {
    // SAFETY: a path this host handed out with the C allocator, freed once.
    unsafe { libc::free(path.cast()) };
}

#[cfg(test)]
mod tests {
    use nova_files::PrivateTempDir;

    use super::*;

    /// A path the host handed out, as text, freed.
    fn taken(path: *mut c_char) -> Option<String> {
        if path.is_null() {
            return None;
        }
        // SAFETY: a NUL-terminated path from the C allocator, read then freed once.
        let text = unsafe { CStr::from_ptr(path) }
            .to_string_lossy()
            .into_owned();
        // SAFETY: as above.
        unsafe { free_path(std::ptr::null_mut(), path) };
        Some(text)
    }

    #[test]
    fn paths_are_kept_as_they_are_and_made_only_inside_the_folder() {
        let dir = PrivateTempDir::new("nova-lv2-paths").unwrap();
        let paths = Paths::new(dir.path().join("state"));
        let handle = paths._map.handle;
        let text = if cfg!(windows) {
            "C:\\samples\\kick.wav"
        } else {
            "/samples/kick.wav"
        };
        let sample = CString::new(text).unwrap();
        // SAFETY: the features' own handle, with NUL-terminated paths.
        unsafe {
            assert_eq!(
                taken(abstract_path(handle, sample.as_ptr())).as_deref(),
                Some(text)
            );
            assert_eq!(
                taken(absolute_path(handle, sample.as_ptr())).as_deref(),
                Some(text)
            );
            let relative = taken(absolute_path(handle, c"take/one.wav".as_ptr())).unwrap();
            assert_eq!(
                Path::new(&relative),
                dir.path().join("state").join("take/one.wav")
            );
            let made = taken(make_path(handle, c"take/two.wav".as_ptr())).unwrap();
            assert!(
                Path::new(&made).parent().unwrap().is_dir(),
                "its folder made"
            );
            assert!(make_path(handle, c"../escape.wav".as_ptr()).is_null());
            assert!(make_path(handle, c"/etc/passwd".as_ptr()).is_null());
            assert!(absolute_path(handle, c"../escape.wav".as_ptr()).is_null());
            assert!(absolute_path(handle, c"//server/share/kick.wav".as_ptr()).is_null());
            assert!(absolute_path(handle, c"\\??\\UNC\\server\\share\\x".as_ptr()).is_null());
            assert!(absolute_path(handle, c"\\\\server\\share\\kick.wav".as_ptr()).is_null());
        }
        assert_eq!(paths.features().count(), 3);
    }

    #[test]
    fn a_plugins_folder_is_named_for_it_in_plain_characters() {
        let folder = folder_for("http://example.com/plugins#Amp 2");
        assert!(folder.ends_with("LV2 State/http___example.com_plugins_Amp_2"));
    }

    #[test]
    fn text_naming_another_machine_or_a_device_is_told_apart() {
        for elsewhere in [
            "//server/share/kick.wav",
            "\\\\server\\share\\kick.wav",
            "\\??\\UNC\\server\\share\\x",
            "\\??\\pipe\\x",
            "file://server/share/kick.wav",
            "FILE://server/x",
            "file:////server/share/x",
            "file://localhost//server/share/x",
            "file:///%2F%2Fserver/share/x",
            "file://%5C%5Cserver/x",
            "file:relative",
            "//?/C:/../UNC/server/share/x",
            "\\\\?/C:/../UNC/server/share/x",
            "\\\\?\\C:\\..\\UNC\\server\\share\\x",
            "\\\\?\\C:x",
        ] {
            assert!(names_elsewhere(elsewhere.as_bytes()), "{elsewhere}");
            assert!(!is_local(elsewhere), "{elsewhere}");
        }
        for here in [
            "file:///samples/kick.wav",
            "file://localhost/samples/x",
            "take/one.wav",
            "hello",
        ] {
            assert!(!names_elsewhere(here.as_bytes()), "{here}");
        }
        assert!(is_local("take/one.wav"));
        assert!(!names_elsewhere(b"\xff\xfe//x"), "not at the start");
        assert!(names_elsewhere(b"//server\0ignored"), "read up to its NUL");
        assert!(!names_elsewhere(b"fine\0//after"), "read up to its NUL");
        #[cfg(windows)]
        {
            assert!(is_local("C:\\Samples\\kick.wav"));
            assert!(is_local("\\\\?\\C:\\Samples\\kick.wav"));
            assert!(!is_local("\\\\.\\pipe\\x"));
            assert!(!is_local("\\Samples\\kick.wav"), "rooted without a drive");
        }
        #[cfg(not(windows))]
        assert!(is_local("/samples/kick.wav"));
    }
}
