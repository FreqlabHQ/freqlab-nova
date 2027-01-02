//! A window of the host's own for an in-process plugin's editor to float in, so a floating
//! editor is a choice of view, not of isolation: on macOS and Windows the window the
//! out-of-process helper shows editors in, on Linux (with the rack's X11 support) a
//! top-level X11 window. Elsewhere nothing floats.

#[cfg(any(target_os = "macos", windows))]
pub(super) use nova_plugin_host::editor_window::EditorWindow as FloatingWindow;

#[cfg(all(target_os = "linux", feature = "rack"))]
#[path = "window_x11.rs"]
mod x11;
#[cfg(all(target_os = "linux", feature = "rack"))]
pub(super) use x11::FloatingWindow;

/// Whether an in-process editor can float here.
pub(super) const SUPPORTED: bool = cfg!(any(
    target_os = "macos",
    windows,
    all(target_os = "linux", feature = "rack")
));

#[cfg(not(any(
    target_os = "macos",
    windows,
    all(target_os = "linux", feature = "rack")
)))]
pub(super) use unsupported::FloatingWindow;

/// No window to float in: none is ever made.
#[cfg(not(any(
    target_os = "macos",
    windows,
    all(target_os = "linux", feature = "rack")
)))]
mod unsupported {
    use nova_plugin_host::HostError;
    use raw_window_handle::RawWindowHandle;

    #[derive(Debug)]
    pub(crate) enum FloatingWindow {}

    #[allow(
        clippy::unused_self,
        reason = "the same calls as the platforms' windows, none of which is ever made"
    )]
    impl FloatingWindow {
        pub(crate) fn new(_title: &str) -> Result<Self, HostError> {
            Err(HostError::Unsupported(
                "a floating editor for an in-process plugin on this platform",
            ))
        }
        pub(crate) fn parent(&self) -> RawWindowHandle {
            match *self {}
        }
        pub(crate) fn show(&self, _width: u32, _height: u32) {
            match *self {}
        }
        pub(crate) fn resize(&self, _width: u32, _height: u32) {
            match *self {}
        }
        pub(crate) fn place(&self, _x: f64, _y: f64, _focus: bool) {
            match *self {}
        }
        pub(crate) fn top_left(&self) -> (f64, f64) {
            match *self {}
        }
        pub(crate) fn set_floating(&self, _floating: bool) {
            match *self {}
        }
        pub(crate) fn is_open(&self) -> bool {
            match *self {}
        }
        pub(crate) fn close(self) {
            match self {}
        }
    }
}
