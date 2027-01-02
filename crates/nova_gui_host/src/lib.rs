//! The editor host for Nova plugins, whatever draws the editor: the format-neutral half of
//! running a plugin GUI inside a host's window.
//!
//! [`GuiController`] is the plugin's [`PluginGuiExtension`](nova_plugin_api::PluginGuiExtension)
//! for every format backend (CLAP, VST3, AU, AAX, the standalone). It answers the host's
//! size and resize queries without the GUI thread ([`GuiResizeHandle`]: plugin.toml's
//! limits, aspect ratio and the user's zoom, in the host's pixel units), holds the GUI
//! thread lease and Nova's run loop, defers making the editor until the host has given a
//! parent, recreates it on reparenting, and works around hosts' GUI quirks (`quirks.rs`).
//! The editor itself is a [`GuiRuntime`] a [`GuiFactory`] makes on the GUI thread: the
//! WebView session (`nova_webview_editor`) or a plugin's own native view (`nova_plugin`'s
//! `native-editor` feature).
//!
//! No toolkit is linked here: no wry, WebKit or AppKit views of its own.

mod controller;
#[cfg(unix)]
pub mod helper;
pub mod notice;
mod quirks;
mod runtime;
mod units;
mod window;
#[cfg(target_os = "linux")]
pub mod x11_trap;

pub use controller::{GuiController, GuiResizeHandle, GuiSizeLimits};
pub use dpi::{LogicalSize, PhysicalSize, Size};
pub use runtime::{GuiFactory, GuiRuntime, GuiRuntimeRequest, GuiWindow};
pub use units::DpiConverter;
pub use window::ParentWindowHandle;

/// An editor's colour where the plugin sets none (`ui.background`): the WebView editor's
/// fallback and dev-server pages', and the Linux notice's.
pub const DEFAULT_BACKGROUND: (u8, u8, u8) = (0x15, 0x16, 0x1c);

/// The last sentence of every text shown in an editor's place.
pub const AUDIO_UNAFFECTED: &str = "Audio, automation and the saved session are unaffected.";
