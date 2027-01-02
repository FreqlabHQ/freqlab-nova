//! The window, menus and event loop of each platform.

use std::sync::atomic::{AtomicBool, Ordering};

/// The extension of state files (File > Save State As).
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
const STATE_EXTENSION: &str = "novastate";

/// What a command says when the app is in the middle of something else on the main
/// thread (a plugin callback that opened a dialog): nothing was done.
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
pub(crate) const APP_BUSY: &str = "the app is busy; try again";

/// What the File menu's state commands tell the user in a dialog.
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
enum StateNotice {
    /// News, not a failure: the plugin keeps no state.
    NothingToSave,
    NotLoaded(String),
    NotSaved(String),
}

#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
impl StateNotice {
    fn title(&self) -> &'static str {
        match self {
            Self::NothingToSave => "Nothing to save",
            Self::NotLoaded(_) => "The state didn't load",
            Self::NotSaved(_) => "The state wasn't saved",
        }
    }

    fn text(&self) -> &str {
        match self {
            Self::NothingToSave => "The plugin keeps no state.",
            Self::NotLoaded(why) | Self::NotSaved(why) => why,
        }
    }
}

/// File > Load State, once a file is chosen: reads `path` and gives the plugin its
/// bytes through `load`, the platform's way to the app, which answers `None` while the
/// app is busy.
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
fn load_state_file(
    path: &std::path::Path,
    load: impl FnOnce(Vec<u8>) -> Option<Result<(), String>>,
) -> Result<(), StateNotice> {
    std::fs::read(path)
        .map_err(|error| error.to_string())
        .and_then(|bytes| load(bytes).unwrap_or_else(|| Err(APP_BUSY.to_string())))
        .map_err(StateNotice::NotLoaded)
}

/// File > Save State As, before a file is chosen: the state to write (`state` is
/// `App::plugin_state`'s answer), or what to tell the user instead.
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
fn state_to_save(state: Result<Option<Vec<u8>>, String>) -> Result<Vec<u8>, StateNotice> {
    match state {
        Ok(Some(state)) => Ok(state),
        Ok(None) => Err(StateNotice::NothingToSave),
        Err(error) => Err(StateNotice::NotSaved(error)),
    }
}

/// File > Save State As, once a file is chosen.
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
fn save_state_file(path: &std::path::Path, state: &[u8]) -> Result<(), StateNotice> {
    std::fs::write(path, state).map_err(|error| StateNotice::NotSaved(error.to_string()))
}

#[cfg(target_os = "macos")]
mod app_menus;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(all(target_os = "macos", not(feature = "webview-settings")))]
mod settings_menus;
#[cfg(all(target_os = "macos", feature = "webview-settings"))]
mod settings_window;
#[cfg(target_os = "macos")]
pub(crate) use macos::run;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::run;

#[cfg(all(any(target_os = "macos", windows), feature = "webview-settings"))]
mod settings_session;

/// Prepares the main thread before the plugin loads: on Windows, per-monitor DPI awareness
/// (before any window exists), the single-threaded apartment WebView2 and the file dialogs
/// need, and a console for stdout when there is none. Nothing elsewhere.
pub(crate) fn init_main_thread() {
    #[cfg(windows)]
    windows::init_main_thread();
}

/// The microphone permission: not needed when the app opens no input; the user's answer
/// on macOS; granted elsewhere, where the system asks no permission of desktop apps' audio
/// devices.
pub(crate) fn microphone_status(takes_input: bool) -> crate::settings_view::Microphone {
    if !takes_input {
        return crate::settings_view::Microphone::NotNeeded;
    }
    #[cfg(target_os = "macos")]
    return macos::microphone_status();
    #[cfg(not(target_os = "macos"))]
    crate::settings_view::Microphone::Granted
}

/// Asks the system for microphone access (macOS); nothing elsewhere.
pub(crate) fn request_microphone() {
    #[cfg(target_os = "macos")]
    macos::request_microphone();
}

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::run;
// Linux's window arithmetic, compiled elsewhere for its tests.
#[cfg(any(target_os = "linux", test))]
mod linux_layout;

// Linux without a display, and systems without a window of Nova's.
#[cfg(not(any(target_os = "macos", windows)))]
mod headless;
#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
pub(crate) use headless::run;

/// Set by SIGINT and SIGTERM (Ctrl+C and Ctrl+Break on Windows): the app quits as if
/// from its menu, saving its settings and state.
static QUIT: AtomicBool = AtomicBool::new(false);

fn quit_requested() -> bool {
    QUIT.load(Ordering::Relaxed)
}

#[cfg(unix)]
fn install_quit_signals() {
    extern "C" fn on_signal(_signal: libc::c_int) {
        // Only an atomic store: async-signal-safe.
        QUIT.store(true, Ordering::Relaxed);
    }
    let handler: extern "C" fn(libc::c_int) = on_signal;
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: a handler that only stores to an atomic.
        unsafe { libc::signal(signal, handler as libc::sighandler_t) };
    }
}

#[cfg(windows)]
fn install_quit_signals() {
    use ::windows::Win32::System::Console::SetConsoleCtrlHandler;
    use ::windows::core::BOOL;
    unsafe extern "system" fn on_control(_kind: u32) -> BOOL {
        QUIT.store(true, Ordering::Relaxed);
        true.into()
    }
    // SAFETY: a handler that only stores to an atomic.
    if let Err(error) = unsafe { SetConsoleCtrlHandler(Some(on_control), true) } {
        log::warn!("Ctrl+C won't save the session: no console handler ({error})");
    }
}
