//! The rack's native views on macOS: in the host's `NSView`, a scroll view holding the
//! hosted editor's view and, above it, the strip's view the WebView fills.

use std::ptr::NonNull;

use nova_plugin_api::HostWindow;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSScreen, NSScrollView, NSView};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use raw_window_handle::{AppKitWindowHandle, RawWindowHandle};

use super::gui::CHROME;
use crate::sizing::{self, Size};

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

/// The native views, in the host's view: the area holding the hosted editor (a scroll
/// view whose document holds the editor's own view) and, above it, the strip.
pub(super) struct Views {
    /// The host's view, kept alive while the rack's views are in it.
    parent: Retained<NSView>,
    chrome: Retained<NSView>,
    area: Retained<NSScrollView>,
    document: Retained<NSView>,
    holder: Retained<NSView>,
}

impl Views {
    /// The views, in the host's `NSView`; `None` for another kind of parent or off the
    /// main thread.
    pub(super) fn new(parent: HostWindow) -> Option<Self> {
        let HostWindow::Cocoa { ns_view } = parent else {
            return None;
        };
        let mtm = MainThreadMarker::new()?;
        // SAFETY: the host's NSView, alive while the editor is (CLAP's gui contract).
        let parent = unsafe { Retained::retain(ns_view.get() as *mut NSView) }?;
        let zero = rect(0.0, 0.0, 10.0, 10.0);
        let area = NSScrollView::initWithFrame(mtm.alloc(), zero);
        area.setHasVerticalScroller(true);
        area.setHasHorizontalScroller(true);
        area.setAutohidesScrollers(true);
        area.setDrawsBackground(false);
        let document = NSView::initWithFrame(mtm.alloc(), zero);
        area.setDocumentView(Some(&document));
        let holder = NSView::initWithFrame(mtm.alloc(), zero);
        document.addSubview(&holder);
        let chrome = NSView::initWithFrame(mtm.alloc(), zero);
        parent.addSubview(&area);
        // Added last: above the hosted editor, so an open drawer covers it.
        parent.addSubview(&chrome);
        Some(Self {
            parent,
            chrome,
            area,
            document,
            holder,
        })
    }

    /// The strip's view, which the WebView fills.
    pub(super) fn strip(&self) -> Option<HostWindow> {
        let chrome = NonNull::new(Retained::as_ptr(&self.chrome) as *mut std::ffi::c_void)?;
        HostWindow::cocoa(chrome.as_ptr())
    }

    /// The view the hosted editor embeds in.
    pub(super) fn holder_handle(&self) -> RawWindowHandle {
        RawWindowHandle::AppKit(AppKitWindowHandle::new(NonNull::from(&*self.holder).cast()))
    }

    /// Lays the views out for a window of `window`'s size: the strip on top (the whole
    /// window while `full`), the hosted editor placed in the area below.
    pub(super) fn layout(&self, window: Size, full: bool, child: Option<Size>) {
        let (w, h) = (f64::from(window.width), f64::from(window.height));
        let strip = f64::from(CHROME.height).min(h);
        if full {
            self.chrome.setFrame(rect(0.0, 0.0, w, h));
        } else {
            self.chrome.setFrame(rect(0.0, h - strip, w, strip));
        }
        self.area.setHidden(full || child.is_none());
        let area = sizing::area_in(window, CHROME);
        self.area
            .setFrame(rect(0.0, 0.0, w, f64::from(area.height)));
        let child = child.unwrap_or_default();
        let placement = sizing::place(area, child);
        let doc = Size::new(area.width.max(child.width), area.height.max(child.height));
        self.document
            .setFrameSize(NSSize::new(f64::from(doc.width), f64::from(doc.height)));
        // The document isn't flipped: y counts up from its bottom.
        let y = doc.height - placement.y - child.height;
        self.holder.setFrame(rect(
            f64::from(placement.x),
            f64::from(y),
            f64::from(child.width),
            f64::from(child.height),
        ));
    }

    /// The area's top-left corner in screen points (AppKit's: y up).
    pub(super) fn area_top_left(&self) -> Option<(f64, f64)> {
        let window = self.area.window()?;
        let in_window = self.area.convertRect_toView(self.area.bounds(), None);
        let on_screen = window.convertRectToScreen(in_window);
        Some((
            on_screen.origin.x,
            on_screen.origin.y + on_screen.size.height,
        ))
    }

    /// Where a window of `size` goes beside the rack's window (its top-left corner, as
    /// [`area_top_left`](Self::area_top_left) gives it): right of it, else left of it,
    /// else a step in from its corner, on the rack's screen.
    pub(super) fn beside(&self, size: Size) -> Option<(f64, f64)> {
        const GAP: f64 = 8.0;
        const STEP: f64 = 40.0;
        let window = self.parent.window()?;
        let rack = window.frame();
        let screen = window.screen().map_or(rack, |screen| screen.visibleFrame());
        let width = f64::from(size.width);
        let top = rack.origin.y + rack.size.height;
        let right = rack.origin.x + rack.size.width + GAP;
        let left = rack.origin.x - GAP - width;
        Some(if right + width <= screen.origin.x + screen.size.width {
            (right, top)
        } else if left >= screen.origin.x {
            (left, top)
        } else {
            (rack.origin.x + STEP, top - STEP)
        })
    }

    /// The screen area a window may take, without menu bar and Dock: the screen the
    /// editor's window is on, or the main screen before it is in one.
    pub(super) fn screen(views: Option<&Self>) -> Option<Size> {
        let mtm = MainThreadMarker::new()?;
        let screen = views
            .and_then(|views| views.parent.window())
            .and_then(|window| window.screen())
            .or_else(|| NSScreen::mainScreen(mtm))?;
        let frame = screen.visibleFrame();
        Some(Size::new(frame.size.width as u32, frame.size.height as u32))
    }

    /// The backing scale of the display the rack's window is on.
    pub(super) fn scale(&self) -> Option<f64> {
        self.parent
            .window()
            .map(|window| window.backingScaleFactor())
    }

    /// Takes the views out of the host's view.
    pub(super) fn remove(&self) {
        self.chrome.removeFromSuperview();
        self.area.removeFromSuperview();
    }
}
