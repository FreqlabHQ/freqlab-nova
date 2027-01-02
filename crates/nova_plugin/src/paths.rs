//! Where things live on this machine: the user's folders, this plugin's data and preset
//! folders, the log folder, the host's executable and the plugin's own binary and
//! bundle.
//!
//! Every function returns `None` when the platform has no such folder or the lookup
//! fails; none creates a folder. They read the environment and the file system, so call
//! them from `Dsp::prepare_data`, `Dsp::run_task` or a `MainThread`, never from `process`.
//!
//! Files a plugin ships with: small ones (wavetables, impulse responses) are best embedded
//! with `include_bytes!`, which can't go missing. Files it needs as files, and large content
//! shared by every format, are plugin.toml `[resources]`, found through [`Resources`]
//! (`nova_generated::RESOURCES`). Files the user adds belong under [`plugin_data`].

use std::path::{Path, PathBuf};

use crate::info::PluginInfo;

mod resources;
pub use resources::Resources;

/// The user's home folder.
pub fn home() -> Option<PathBuf> {
    dirs::home_dir()
}

/// The user's desktop folder.
pub fn desktop() -> Option<PathBuf> {
    dirs::desktop_dir()
}

/// The user's documents folder.
pub fn documents() -> Option<PathBuf> {
    dirs::document_dir()
}

/// The per-user folder applications keep their data in: `~/Library/Application Support`
/// (macOS), `%APPDATA%` (Windows), `$XDG_DATA_HOME` or `~/.local/share` elsewhere.
pub fn app_data() -> Option<PathBuf> {
    dirs::data_dir()
}

/// This plugin's own data folder, `<app_data>/<vendor>/<name>`: settings, user samples,
/// caches. Not created; names are made safe for the file system.
/// Pass the generated `nova_generated::PLUGIN`.
pub fn plugin_data(info: &PluginInfo) -> Option<PathBuf> {
    app_data().map(|root| plugin_data_in(&root, info.vendor, info.name))
}

fn plugin_data_in(root: &Path, vendor: &str, name: &str) -> PathBuf {
    root.join(crate::user_presets::safe_name(vendor))
        .join(crate::user_presets::safe_name(name))
}

/// The folder the editor's preset browser saves user presets to, which hosts also index
/// through CLAP preset discovery: `~/Library/Audio/Presets/<vendor>/<name>` (macOS),
/// `%APPDATA%\<vendor>\<name>\Presets` (Windows), `$XDG_DATA_HOME/<vendor>/<name>/presets`
/// elsewhere. `NOVA_USER_PRESETS` overrides it.
pub fn user_presets(info: &PluginInfo) -> Option<PathBuf> {
    crate::user_presets::dir(info)
}

/// The folder this plugin's log file is in, once the log has been opened (it opens on the
/// first record).
pub fn log_dir() -> Option<PathBuf> {
    nova_log::current_log_dir()
}

/// The executable of the process the plugin runs in: the DAW, a plugin scanner, a
/// sandbox process (Logic's AUHostingService), or the standalone app.
pub fn host_executable() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

/// The plugin's binary: the dynamic library inside the bundle (a `.clap` file itself on
/// Windows and Linux). In tests and the offline runner it is the test executable.
pub fn plugin_binary() -> Option<PathBuf> {
    module_path(plugin_binary as *const () as usize)
}

/// The plugin's bundle: the outermost `.clap`, `.vst3`, `.component`, `.aaxplugin` or
/// `.app` around [`plugin_binary`]. `None` when the binary isn't in one (tests).
pub fn plugin_bundle() -> Option<PathBuf> {
    bundle_of(&plugin_binary()?)
}

/// The outermost ancestor of `binary` (or `binary` itself) named like a plugin bundle.
fn bundle_of(binary: &Path) -> Option<PathBuf> {
    const BUNDLES: [&str; 6] = ["clap", "vst3", "component", "aaxplugin", "app", "appex"];
    binary
        .ancestors()
        .filter(|path| {
            path.extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| {
                    BUNDLES
                        .iter()
                        .any(|bundle| extension.eq_ignore_ascii_case(bundle))
                })
        })
        .last()
        .map(Path::to_path_buf)
}

/// The file of the loaded module that contains `address`.
#[cfg(unix)]
fn module_path(address: usize) -> Option<PathBuf> {
    use std::ffi::{CStr, OsStr, c_char, c_int, c_void};
    use std::os::unix::ffi::OsStrExt;

    /// `Dl_info` from `<dlfcn.h>`: the same four fields on macOS, Linux and the BSDs.
    #[repr(C)]
    struct DlInfo {
        file_name: *const c_char,
        base: *mut c_void,
        symbol_name: *const c_char,
        symbol_address: *mut c_void,
    }
    unsafe extern "C" {
        fn dladdr(address: *const c_void, info: *mut DlInfo) -> c_int;
    }

    let mut info = DlInfo {
        file_name: std::ptr::null(),
        base: std::ptr::null_mut(),
        symbol_name: std::ptr::null(),
        symbol_address: std::ptr::null_mut(),
    };
    // SAFETY: `info` is a valid `Dl_info` to fill in; dladdr accepts any address and
    // returns 0 when no loaded module contains it.
    let found = unsafe { dladdr(address as *const c_void, &mut info) };
    if found == 0 || info.file_name.is_null() {
        return None;
    }
    // SAFETY: on success `dli_fname` is a NUL-terminated path owned by the loader, valid
    // while the module is loaded; this code is in that module.
    let name = unsafe { CStr::from_ptr(info.file_name) };
    let path = PathBuf::from(OsStr::from_bytes(name.to_bytes()));
    // A program started through a relative path reports it as given.
    Some(std::fs::canonicalize(&path).unwrap_or(path))
}

/// The file of the loaded module that contains `address`.
#[cfg(windows)]
fn module_path(address: usize) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    use windows_sys::Win32::Foundation::HMODULE;
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };

    let mut module: HMODULE = std::ptr::null_mut();
    // SAFETY: with FROM_ADDRESS the "name" argument is an address inside a module, and
    // UNCHANGED_REFCOUNT means there is no handle to release afterwards.
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            address as *const u16,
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
fn module_path(_address: usize) -> Option<PathBuf> {
    None
}

/// Shows `path` in the system's file manager (Finder, Explorer, the desktop's): selected in
/// its folder on macOS, a folder opened or a file selected elsewhere. For a plugin's "show
/// presets folder" or "show the exported file". Nothing is opened or run: an app bundle is
/// selected, not launched. `[main-thread]`, or any thread but the audio thread.
///
/// # Errors
///
/// When `path` isn't absolute, isn't on a local disk (Windows), doesn't exist, or the file
/// manager couldn't be started.
pub fn reveal(path: &Path) -> Result<(), String> {
    if !is_local_absolute(path) {
        return Err(format!(
            "{}: only an absolute path on a local disk can be shown",
            path.display()
        ));
    }
    let metadata =
        std::fs::metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
    show_in_file_manager(path, metadata.is_dir())
}

#[cfg(target_os = "macos")]
fn show_in_file_manager(path: &Path, _is_dir: bool) -> Result<(), String> {
    // `-R` for folders too: `open` on a folder that is a bundle (an app) would launch it.
    let mut command = std::process::Command::new("/usr/bin/open");
    command.arg("-R").arg(path);
    run_and_reap(command)
}

#[cfg(windows)]
fn show_in_file_manager(path: &Path, is_dir: bool) -> Result<(), String> {
    use std::os::windows::process::CommandExt as _;
    // By full path, so a program of that name beside the host can't run instead.
    let system = std::env::var_os("SystemRoot").ok_or("no SystemRoot to find Explorer in")?;
    let mut command = std::process::Command::new(Path::new(&system).join("explorer.exe"));
    // Explorer reads its own command line: the path quoted, so a comma in it isn't taken
    // for the next switch (Windows paths can't hold a quote), and without the `\\?\`
    // prefix a canonical path has, which Explorer doesn't take.
    let shown = path.to_string_lossy();
    let shown = shown.strip_prefix(r"\\?\").unwrap_or(&shown);
    if is_dir {
        command.raw_arg(format!("\"{shown}\""));
    } else {
        command.raw_arg(format!("/select,\"{shown}\""));
    }
    run_and_reap(command)
}

#[cfg(not(any(target_os = "macos", windows)))]
fn show_in_file_manager(path: &Path, is_dir: bool) -> Result<(), String> {
    let folder = if is_dir {
        path
    } else {
        path.parent().unwrap_or(path)
    };
    // Not waited for: xdg-open may stay as long as the file manager it started.
    run_detached("xdg-open", folder.as_os_str())
}

/// Whether `path` is absolute and, on Windows, on a local disk: one that can be looked at
/// without reaching out to a network share. Check it before touching the file system for a
/// path the editor gave.
pub(crate) fn is_local_absolute(path: &Path) -> bool {
    #[cfg(windows)]
    if let Some(std::path::Component::Prefix(prefix)) = path.components().next()
        && !matches!(
            prefix.kind(),
            std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)
        )
    {
        return false;
    }
    path.is_absolute()
}

/// Starts `program` with `argument` in the background of a shell that exits at once, and
/// waits for the shell only. `xdg-open` can stay for as long as the program it started
/// runs (its generic fallback runs it in the foreground), so nothing of this library waits
/// for it: once the shell is gone it belongs to init, which reaps it.
/// Used outside Linux only by the editor's own tests.
#[cfg(all(unix, any(not(target_os = "macos"), all(test, feature = "editor"))))]
pub(crate) fn run_detached(program: &str, argument: &std::ffi::OsStr) -> Result<(), String> {
    // The program and its argument are the script's parameters, never part of its text.
    const SCRIPT: &str = r#"command -v "$1" >/dev/null || exit 127; "$1" "$2" >/dev/null 2>&1 &"#;
    let status = std::process::Command::new("/bin/sh")
        .args(["-c", SCRIPT, "sh", program])
        .arg(argument)
        .status()
        .map_err(|error| error.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{program} isn't installed"))
    }
}

/// Starts `command` and waits for it on a counted thread ([`crate::threads::spawn`]): a
/// child nobody waits for stays in the host's process table until the host quits. For
/// programs that return at once (`open`, `explorer`).
#[cfg(any(target_os = "macos", windows))]
fn run_and_reap(mut command: std::process::Command) -> Result<(), String> {
    let mut child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|error| format!("couldn't start the file manager: {error}"))?;
    if let Err(error) = crate::threads::spawn("nova-reveal", move || child.wait()) {
        log::warn!("couldn't wait for the file manager's process: {error}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revealing_a_path_that_isnt_there_or_isnt_absolute_fails_before_starting_anything() {
        let missing = std::env::temp_dir().join("nova-no-such-folder");
        let error = reveal(&missing).unwrap_err();
        assert!(error.contains("nova-no-such-folder"), "{error}");
        let error = reveal(Path::new("presets")).unwrap_err();
        assert!(error.contains("absolute"), "{error}");
    }

    #[test]
    fn only_absolute_paths_on_a_local_disk_count_as_local() {
        assert!(!is_local_absolute(Path::new("presets")));
        #[cfg(not(windows))]
        assert!(is_local_absolute(Path::new("/Users/a/presets")));
        #[cfg(windows)]
        {
            for local in [r"C:\Users\a\presets", r"\\?\C:\Users\a\presets"] {
                assert!(is_local_absolute(Path::new(local)), "{local}");
            }
            // Shares and devices: looking at them reaches out of the machine or the disk.
            for other in [
                r"\\server\share\presets",
                r"\\?\UNC\server\share\presets",
                r"\\.\pipe\presets",
                r"C:presets",
                r"\presets",
            ] {
                assert!(!is_local_absolute(Path::new(other)), "{other}");
            }
        }
    }

    #[test]
    fn user_folders_exist_and_the_plugin_folder_is_named_safely() {
        let home = home().expect("a home folder");
        assert!(home.is_absolute() && home.is_dir(), "{}", home.display());
        let data = app_data().expect("an application data folder");
        assert!(data.is_absolute(), "{}", data.display());
        // Desktop and Documents are absolute wherever the platform has them.
        for folder in [desktop(), documents()].into_iter().flatten() {
            assert!(folder.is_absolute(), "{}", folder.display());
        }
        // Separators and reserved characters in a vendor or plugin name can't leave the
        // data folder or name something the file system rejects.
        let folder = plugin_data_in(Path::new("/data"), "A/B: Audio", "../Delay?");
        assert_eq!(
            folder,
            Path::new("/data").join("A_B_ Audio").join("_Delay_")
        );
        assert!(folder.starts_with("/data"));
    }

    #[test]
    fn the_plugin_binary_is_the_module_this_code_runs_in() {
        // In a test, the code is in the test executable.
        let binary = plugin_binary().expect("the module containing this code");
        let executable = host_executable().expect("the test executable");
        assert_eq!(
            std::fs::canonicalize(&binary).expect("the binary exists"),
            std::fs::canonicalize(&executable).expect("the executable exists"),
        );
        assert_eq!(plugin_bundle(), None, "a test executable is in no bundle");
    }

    #[test]
    fn bundles_are_found_for_every_format_layout() {
        let cases = [
            // macOS bundles.
            (
                "/Library/Audio/Plug-Ins/CLAP/Gain.clap/Contents/MacOS/Gain",
                Some("/Library/Audio/Plug-Ins/CLAP/Gain.clap"),
            ),
            (
                "/Library/Audio/Plug-Ins/Components/Gain.component/Contents/MacOS/Gain",
                Some("/Library/Audio/Plug-Ins/Components/Gain.component"),
            ),
            (
                "/Library/Application Support/Avid/Audio/Plug-Ins/Gain.aaxplugin/Contents/MacOS/Gain",
                Some("/Library/Application Support/Avid/Audio/Plug-Ins/Gain.aaxplugin"),
            ),
            (
                "/Applications/Gain.app/Contents/MacOS/Gain",
                Some("/Applications/Gain.app"),
            ),
            // A VST3 bundle holds a binary with the same extension: the outer one wins.
            (
                "/usr/lib/vst3/Gain.vst3/Contents/x86_64-linux/Gain.so",
                Some("/usr/lib/vst3/Gain.vst3"),
            ),
            (
                "/vst3/Gain.VST3/Contents/x86_64-win/Gain.vst3",
                Some("/vst3/Gain.VST3"),
            ),
            // A CLAP on Windows and Linux is one file.
            ("/usr/lib/clap/Gain.clap", Some("/usr/lib/clap/Gain.clap")),
            ("/target/debug/deps/gain-0123abcd", None),
        ];
        for (binary, bundle) in cases {
            assert_eq!(
                bundle_of(Path::new(binary)),
                bundle.map(PathBuf::from),
                "{binary}"
            );
        }
    }
}
