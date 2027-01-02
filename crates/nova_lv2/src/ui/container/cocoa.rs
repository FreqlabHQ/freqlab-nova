//! The container on macOS: a plain `NSView` in the host's, on the main thread (where hosts
//! make and call Cocoa UIs). Sizes are points.

use std::cell::Cell;
use std::ffi::c_void;

use nova_plugin_api::{GuiSize, HostWindow};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::NSView;
use objc2_foundation::{NSPoint, NSRect, NSSize};
use parking_lot::Mutex;

/// The addresses of the views the UIs in this process made and still hold: a view a
/// bridge message names is only used as one when it is among them.
static LIVE: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Whether `raw` is a view a UI in this process made and still holds. `[main-thread]`:
/// views are made and dropped there too, so the answer holds for the caller's turn.
pub(crate) fn is_live(raw: u64) -> bool {
    LIVE.lock().contains(&(raw as usize))
}

pub(crate) struct Container {
    view: Retained<NSView>,
    /// The size this side last gave the view.
    size: Cell<GuiSize>,
}

fn frame(size: GuiSize) -> NSRect {
    NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(f64::from(size.width), f64::from(size.height)),
    )
}

impl Container {
    /// A view of `size` in the host's `parent` (an `NSView *`). `None` off the main thread.
    pub(crate) fn new(parent: *mut c_void, size: GuiSize) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        // SAFETY: the host's `ui:parent` on macOS is an `NSView *`, alive while the UI is.
        let parent = unsafe { parent.cast::<NSView>().as_ref() }?;
        let view = NSView::initWithFrame(NSView::alloc(mtm), frame(size));
        parent.addSubview(&view);
        LIVE.lock().push(Retained::as_ptr(&view) as usize);
        Some(Self {
            view,
            size: Cell::new(size),
        })
    }

    /// The view the editor goes in.
    pub(crate) fn window(&self) -> Option<HostWindow> {
        HostWindow::cocoa(self.widget())
    }

    /// The view as the bridge names it: its address.
    pub(crate) fn raw(&self) -> u64 {
        self.widget() as usize as u64
    }

    /// What the UI hands the host as its widget: the `NSView *`.
    pub(crate) fn widget(&self) -> *mut c_void {
        Retained::as_ptr(&self.view).cast_mut().cast()
    }

    /// Gives the view `size`.
    pub(crate) fn resize(&self, size: GuiSize) {
        self.size.set(size);
        self.view.setFrameSize(frame(size).size);
    }

    /// A size the host gave the view since the last look.
    pub(crate) fn host_size(&self) -> Option<GuiSize> {
        let frame = self.view.frame().size;
        let size = GuiSize {
            width: frame.width.round().max(1.0) as u32,
            height: frame.height.round().max(1.0) as u32,
        };
        (size != self.size.get()).then(|| {
            self.size.set(size);
            size
        })
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        let address = Retained::as_ptr(&self.view) as usize;
        LIVE.lock().retain(|live| *live != address);
        self.view.removeFromSuperview();
    }
}
