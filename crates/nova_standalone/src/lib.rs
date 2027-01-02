//! The native standalone app: a plugin driven by Nova's own audio and MIDI devices, in a
//! window with the plugin's editor, the Audio/MIDI settings (a WebView page for a plugin with
//! a web editor, native menus otherwise) and a transport.
//!
//! `nova build` compiles the plugin crate as a program with `--cfg nova_format_standalone`
//! (`[build] backends = { standalone = "native" }`), and `nova_plugin::export_entry!` then
//! emits `fn main` calling [`run`]. Each plugin of a bundle gets its own app
//! ([`StandaloneConfig::plugin_id`]).
//!
//! - [`engine::Engine`] is the audio callback: device channels to the plugin's ports and
//!   back, MIDI placed at the frame it arrived in, the transport, the plugin's MIDI out.
//! - [`app::App`] owns the plugin on the main thread: it opens and reopens the stream as
//!   devices come and go, activates the plugin at the stream's rate and period, keeps the
//!   MIDI ports, the settings and the editor.
//! - The menus that follow the plugin (presets, its own items, port layouts and routing,
//!   its editor's context menus) are one model each platform shows natively.
//! - The platform layer makes the window and menus and runs the event loop: AppKit on
//!   macOS, Win32 on Windows, X11 on Linux (menus the app draws itself, and no window
//!   where there is no display).

pub mod app;
pub mod audio_layout;
mod console;
// Linux's menus, drawn by the app; compiled elsewhere for their tests.
#[cfg(any(target_os = "linux", test))]
mod drawn_menu;
pub mod engine;
#[cfg(any(target_os = "linux", all(test, unix)))]
mod file_chooser;
mod host;
mod menu;
#[cfg(any(target_os = "linux", test))]
mod menu_bar;
pub mod midi;
pub mod options;
mod platform;
mod presets;
pub mod routing;
pub mod settings;
// The settings as native menus: without the settings page, and always on Linux, where
// the page's WebView isn't in the app.
#[cfg(any(target_os = "linux", test, not(feature = "webview-settings")))]
mod settings_menu;
#[cfg(all(not(target_os = "linux"), feature = "webview-settings"))]
mod settings_page;
mod settings_view;
pub mod transport;

use std::process::ExitCode;

use nova_plugin_api::PluginEntry;

pub use app::{App, StandaloneConfig};
pub use menu::PopupMenu;

/// Runs the standalone app for `entry` until the user quits.
pub fn run(entry: &'static dyn PluginEntry, config: StandaloneConfig) -> ExitCode {
    platform::init_main_thread();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (options, warnings) = options::parse(&args);
    for warning in &warnings {
        console::error(warning);
    }
    if options.list_devices {
        // Fails only when stdout is closed, with nobody left to tell.
        return match console::list_devices(&mut std::io::stdout().lock()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }
    let app = match App::new(entry, config, options) {
        Ok(app) => app,
        Err(error) => {
            console::error(&error);
            log::error!("standalone didn't start: {error}");
            return ExitCode::FAILURE;
        }
    };
    for warning in &warnings {
        log::warn!("{warning}");
    }
    platform::run(app)
}
