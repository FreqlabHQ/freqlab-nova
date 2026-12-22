//! An `NSView` subclass that draws the panel with AppKit and passes it mouse events.
//! Classes and methods are looked up at run time.

use std::ffi::{CString, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::OnceLock;

use nova::plugin::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use nova::prelude::{EditorWindow, LogicalSize, ParentWindow};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{ClassType, msg_send, sel};
use objc2_app_kit::{
    NSBezierPath, NSColor, NSEvent, NSFont, NSFontAttributeName, NSForegroundColorAttributeName,
    NSStringDrawing, NSView,
};
use objc2_foundation::{NSDictionary, NSInteger, NSPoint, NSRect, NSSize, NSString};

use super::panel::{Color, Label, Panel, Rect};

// The text attributes' keys (`NSFontAttributeName`, ...) are AppKit's exported constants.
#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

const PANEL_IVAR: &std::ffi::CStr = c"novaPanel";

/// The open editor: the view in the host's parent, and the panel it draws.
pub(crate) struct View {
    view: Retained<NSView>,
    panel: Rc<Panel>,
}

impl View {
    pub(crate) fn open(
        parent: &ParentWindow,
        size: LogicalSize<f64>,
        _scale: f64,
        panel: Panel,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let RawWindowHandle::AppKit(handle) = parent
            .window_handle()
            .map_err(|error| error.to_string())?
            .as_raw()
        else {
            return Err("the host's parent isn't an NSView".into());
        };
        // SAFETY: the host's parent view, alive while the editor is open.
        let parent: &NSView = unsafe { handle.ns_view.cast().as_ref() };
        let class = view_class().ok_or("the editor's view class couldn't be registered")?;
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(size.width, size.height));
        // SAFETY: `class` is an NSView subclass; `initWithFrame:` is its initialiser.
        let view = unsafe {
            let allocated: Allocated<NSView> = msg_send![class, alloc];
            NSView::initWithFrame(allocated, frame)
        };
        let panel = Rc::new(panel);
        // SAFETY: a view of our class; the ivar holds one strong count until `drop`.
        unsafe { set_panel(&view, Some(panel.clone())) };
        parent.addSubview(&view);
        Ok(Self { view, panel })
    }
}

impl EditorWindow for View {
    fn resized(&mut self, size: LogicalSize<f64>, _scale: f64) {
        self.view.setFrame(NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(size.width, size.height),
        ));
    }

    fn idle(&mut self) {
        if self.panel.idle() {
            self.view.setNeedsDisplay(true);
        }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        self.view.removeFromSuperview();
        // SAFETY: as in `open`. A host that still holds the view gets a view that draws
        // nothing and ignores clicks.
        unsafe { set_panel(&self.view, None) };
    }
}

/// The view class, registered once per loaded copy of the plugin: its name carries this
/// image's address, since the VST3 and AU builds of one plugin can share a process and
/// the Objective-C runtime keeps the first class of a name.
fn view_class() -> Option<&'static AnyClass> {
    static CLASS: OnceLock<Option<&'static AnyClass>> = OnceLock::new();
    *CLASS.get_or_init(|| {
        static MARKER: u8 = 0;
        let name = CString::new(format!(
            "{}_EditorView_{:x}",
            env!("CARGO_PKG_NAME"),
            &MARKER as *const u8 as usize
        ))
        .ok()?;
        let mut builder = ClassBuilder::new(&name, NSView::class())?;
        builder.add_ivar::<*mut c_void>(PANEL_IVAR);
        // SAFETY: each function has its method's signature.
        unsafe {
            builder.add_method(sel!(isFlipped), yes as extern "C-unwind" fn(_, _) -> _);
            builder.add_method(
                sel!(acceptsFirstMouse:),
                accepts_first_mouse as extern "C-unwind" fn(_, _, _) -> _,
            );
            builder.add_method(
                sel!(drawRect:),
                draw_rect as unsafe extern "C-unwind" fn(_, _, _),
            );
            builder.add_method(
                sel!(mouseDown:),
                mouse_down as unsafe extern "C-unwind" fn(_, _, _),
            );
            builder.add_method(
                sel!(mouseDragged:),
                mouse_dragged as unsafe extern "C-unwind" fn(_, _, _),
            );
            builder.add_method(
                sel!(mouseUp:),
                mouse_up as unsafe extern "C-unwind" fn(_, _, _),
            );
            builder.add_method(
                sel!(rightMouseDown:),
                right_mouse_down as unsafe extern "C-unwind" fn(_, _, _),
            );
        }
        Some(builder.register())
    })
}

/// # Safety
///
/// `view` must be an instance of [`view_class`].
unsafe fn set_panel(view: &NSView, panel: Option<Rc<Panel>>) {
    let Some(ivar) = view.class().instance_variable(PANEL_IVAR) else {
        return;
    };
    // SAFETY: the ivar was added as a pointer; it holds `Rc::into_raw` or null.
    unsafe {
        let slot = ivar.load_ptr::<*mut c_void>(view);
        let new = panel.map_or(std::ptr::null_mut(), |panel| {
            Rc::into_raw(panel).cast_mut().cast()
        });
        let old = std::mem::replace(&mut *slot, new);
        if !old.is_null() {
            drop(Rc::from_raw(old.cast::<Panel>()));
        }
    }
}

/// Runs `f` with the view's panel, if it still has one. Panics stay on this side of the
/// Objective-C call.
///
/// # Safety
///
/// `this` must be an instance of [`view_class`].
unsafe fn with_panel(this: *mut AnyObject, f: impl FnOnce(&NSView, &Panel)) {
    // SAFETY: AppKit calls the method on one of our views.
    let view: &NSView = unsafe { &*this.cast::<NSView>() };
    let Some(ivar) = view.class().instance_variable(PANEL_IVAR) else {
        return;
    };
    // SAFETY: as in `set_panel`; the count taken here is given back below.
    let panel = unsafe {
        let pointer = *ivar.load::<*mut c_void>(view);
        if pointer.is_null() {
            return;
        }
        Rc::increment_strong_count(pointer.cast::<Panel>());
        Rc::from_raw(pointer.cast::<Panel>())
    };
    if catch_unwind(AssertUnwindSafe(|| f(view, &panel))).is_err() {
        nova::nova_error!("the editor's view panicked");
    }
}

/// Where `event` happened in the view, from its top left.
fn location(view: &NSView, event: &NSEvent) -> NSPoint {
    view.convertPoint_fromView(event.locationInWindow(), None)
}

extern "C-unwind" fn yes(_this: &AnyObject, _sel: Sel) -> Bool {
    Bool::YES
}

extern "C-unwind" fn accepts_first_mouse(
    _this: &AnyObject,
    _sel: Sel,
    _event: *mut AnyObject,
) -> Bool {
    Bool::YES
}

unsafe extern "C-unwind" fn draw_rect(this: *mut AnyObject, _sel: Sel, _dirty: NSRect) {
    // SAFETY: AppKit draws one of our views.
    unsafe {
        with_panel(this, |view, panel| {
            let bounds = view.bounds();
            let scene = panel.paint(bounds.size.width, bounds.size.height);
            for (rect, color) in scene.fills {
                ns_color(color).setFill();
                NSBezierPath::fillRect(ns_rect(rect));
            }
            for label in &scene.labels {
                draw_label(label);
            }
        });
    }
}

unsafe extern "C-unwind" fn mouse_down(this: *mut AnyObject, _sel: Sel, event: &NSEvent) {
    // SAFETY: AppKit sends events to one of our views.
    unsafe {
        with_panel(this, |view, panel| {
            let clicks: NSInteger = event.clickCount();
            if clicks == 2 {
                let at = location(view, event);
                panel.reset(at.x, at.y, view.bounds().size.width);
            } else {
                let at = location(view, event);
                panel.press(at.x, at.y, view.bounds().size.width);
            }
            view.setNeedsDisplay(true);
        });
    }
}

unsafe extern "C-unwind" fn mouse_dragged(this: *mut AnyObject, _sel: Sel, event: &NSEvent) {
    // SAFETY: as in `mouse_down`.
    unsafe {
        with_panel(this, |view, panel| {
            if panel.drag_to(location(view, event).y, view.bounds().size.height) {
                view.setNeedsDisplay(true);
            }
        });
    }
}

unsafe extern "C-unwind" fn mouse_up(this: *mut AnyObject, _sel: Sel, _event: &NSEvent) {
    // SAFETY: as in `mouse_down`.
    unsafe { with_panel(this, |_, panel| panel.release()) };
}

unsafe extern "C-unwind" fn right_mouse_down(this: *mut AnyObject, _sel: Sel, event: &NSEvent) {
    // SAFETY: as in `mouse_down`.
    unsafe {
        with_panel(this, |view, panel| {
            let at = location(view, event);
            panel.context_menu(at.x, at.y, view.bounds().size.width);
        });
    }
}

fn ns_rect(rect: Rect) -> NSRect {
    NSRect::new(
        NSPoint::new(rect.x, rect.y),
        NSSize::new(rect.width, rect.height),
    )
}

fn ns_color(Color(red, green, blue): Color) -> objc2::rc::Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(red, green, blue, 1.0)
}

/// Draws `label` in the system font: AppKit wraps it in its rectangle (the view is
/// flipped, so from the top) and clips it there, or it is centred on one line.
fn draw_label(label: &Label) {
    let font = NSFont::systemFontOfSize(label.size);
    let color = ns_color(label.color);
    // SAFETY: AppKit's constant keys, read once linked.
    let keys = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
    let attributes = NSDictionary::from_slices(&keys, &[font.as_ref(), color.as_ref()]);
    let text = NSString::from_str(&label.text);
    let rect = label.rect;
    // SAFETY: the attributes are a font and a colour under the keys AppKit reads them by.
    unsafe {
        if label.centered {
            let size = text.sizeWithAttributes(Some(&attributes));
            let at = NSPoint::new(
                rect.x + (rect.width - size.width) / 2.0,
                rect.y + (rect.height - size.height) / 2.0,
            );
            text.drawAtPoint_withAttributes(at, Some(&attributes));
        } else {
            text.drawInRect_withAttributes(ns_rect(rect), Some(&attributes));
        }
    }
}
