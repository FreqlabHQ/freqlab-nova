//! The window a UI hands its host at `instantiate`: a plain child of the host's window,
//! made at once, which the editor then goes in.
//!
//! Hosts size the window the UI returns, forward keys to it, and on some platforms move it
//! into a window of their own (the common UI wrapper library does all three), so it must
//! exist when `instantiate` returns, not once the editor has opened (on Linux that is
//! when its helper process has started). It also gives a bridged UI's editor, opened in
//! another process, a window to go in.
//!
//! Each platform's has the same calls: `new(parent, size)`, `window()` for the editor,
//! `raw()` for the bridge, `widget()` for the host, `resize(size)`, and `host_size()`, a
//! size the host gave it since the last look.
//!
//! The backend's own tests use a fake that records what it is asked (`fake`); the real
//! windows are tested through Nova's LV2 host.

#[cfg(all(target_os = "macos", not(test)))]
mod cocoa;
#[cfg(test)]
pub(crate) mod fake;
#[cfg(all(windows, not(test)))]
mod win32;
#[cfg(all(unix, not(target_os = "macos"), not(test)))]
mod x11;

#[cfg(all(target_os = "macos", not(test)))]
pub(crate) use cocoa::{Container, is_live};
#[cfg(test)]
pub(crate) use fake::Container;
#[cfg(all(target_os = "macos", test))]
pub(crate) use fake::is_live;
#[cfg(all(unix, not(target_os = "macos"), test))]
pub(crate) use fake::{any_open, tick};
#[cfg(all(windows, not(test)))]
pub(crate) use win32::Container;
#[cfg(all(unix, not(target_os = "macos"), not(test)))]
pub(crate) use x11::{Container, any_open, tick};
