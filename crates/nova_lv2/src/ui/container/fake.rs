//! The container in the backend's own tests: no window, only what was asked of it, for
//! the test that made it (on its own thread) to read.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::Arc;

use nova_plugin_api::{GuiSize, HostWindow};
use parking_lot::Mutex;

/// What a test sees of a container.
#[derive(Debug, Default)]
pub(crate) struct Window {
    /// Every size it was given, the first at its making.
    pub(crate) sizes: Mutex<Vec<GuiSize>>,
    /// A size "the host" gives it, for the UI's next look.
    pub(crate) host_size: Mutex<Option<GuiSize>>,
    pub(crate) closed: Mutex<bool>,
}

thread_local! {
    static LAST: RefCell<Option<Arc<Window>>> = const { RefCell::new(None) };
}

/// The container the calling thread made last.
pub(crate) fn last() -> Option<Arc<Window>> {
    LAST.with(|last| last.borrow().clone())
}

/// The windows made and not yet dropped, by address.
static LIVE: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Whether `raw` is a window a UI made and still holds.
#[cfg(target_os = "macos")]
pub(crate) fn is_live(raw: u64) -> bool {
    LIVE.lock().contains(&(raw as usize))
}

pub(crate) struct Container(Arc<Window>);

impl Container {
    pub(crate) fn new(_parent: *mut c_void, size: GuiSize) -> Option<Self> {
        let window = Arc::new(Window::default());
        window.sizes.lock().push(size);
        LAST.with(|last| *last.borrow_mut() = Some(window.clone()));
        LIVE.lock().push(Arc::as_ptr(&window) as usize);
        Some(Self(window))
    }

    pub(crate) fn window(&self) -> Option<HostWindow> {
        match nova_format_runtime::PLATFORM_GUI_API {
            nova_plugin_api::GuiApi::X11 => HostWindow::x11(self.raw()),
            nova_plugin_api::GuiApi::Win32 => HostWindow::win32(self.widget()),
            _ => HostWindow::cocoa(self.widget()),
        }
    }

    pub(crate) fn raw(&self) -> u64 {
        Arc::as_ptr(&self.0) as usize as u64
    }

    pub(crate) fn widget(&self) -> *mut c_void {
        Arc::as_ptr(&self.0).cast_mut().cast()
    }

    pub(crate) fn resize(&self, size: GuiSize) {
        self.0.sizes.lock().push(size);
    }

    pub(crate) fn host_size(&self) -> Option<GuiSize> {
        self.0.host_size.lock().take()
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        *self.0.closed.lock() = true;
        let address = Arc::as_ptr(&self.0) as usize;
        LIVE.lock().retain(|live| *live != address);
    }
}

/// No window is open for the main thread to read.
#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) fn any_open() -> bool {
    false
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) fn tick() {}
