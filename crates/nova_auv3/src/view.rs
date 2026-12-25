//! The extension's principal class: an `AUViewController` subclass that is the
//! `AUAudioUnitFactory` making units and the view controller holding the plugin's editor
//! (`PluginGuiExtension`, `nova_gui_host`: the WebView or its own native view).
//!
//! The system makes the controller first and asks it for units; a host asks for its view
//! whenever it likes, before or after the unit exists (clap-wrapper #553), so the editor is
//! made by whichever comes second. The controller's `preferredContentSize` is the editor's
//! size before the view is shown, so the host's window opens at it (clap-wrapper #519);
//! sizes the host gives the view go to the plugin as the nearest it allows, and sizes the
//! plugin asks for become the preferred size, which hosts observe.
//!
//! Sizes are points: AUv3 editors don't get a scale (the WebView follows its window's).

use std::ffi::{CString, c_void};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Arc, Weak};

use nova_au_common::editor::{self, gui_size};
use nova_au_common::main_thread::{
    MAIN_THREAD_WAIT, MainHop, is_main_thread, run_on_main_async, run_on_main_within,
};
use nova_au_common::quirks::frame_size_from_host;
use nova_format_runtime::{attach_editor, create_editor};
use nova_plugin_api::{GuiSize, HostWindow, PluginResult};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, ClassBuilder, Sel};
use objc2::{msg_send, sel};
use objc2_foundation::{NSError, NSPoint, NSRect, NSSize};
use parking_lot::Mutex;

use crate::sys::*;
use crate::unit::Unit;

/// The size a view starts at before the editor says its own.
const PLACEHOLDER: NSSize = NSSize::new(400.0, 300.0);

const LINK_IVAR: &std::ffi::CStr = c"novaLink";

/// What the controller and its unit share.
pub(crate) struct ViewLink {
    /// The unit the controller made, retained (`AUAudioUnit`), and its Rust side.
    unit: Mutex<Option<(crate::unit::KeepAlive, Arc<Unit>)>>,
    /// The controller's view once loaded, and the controller (unretained: the controller
    /// owns the link).
    view: AtomicPtr<AnyObject>,
    controller: AtomicPtr<AnyObject>,
    /// The editor is in this controller's view.
    attached: AtomicBool,
    /// What `preferredContentSize` answers: the editor's size once there is a unit.
    preferred: Mutex<NSSize>,
}

fn superclass() -> Option<&'static AnyClass> {
    AnyClass::get(c"AUViewController")
}

fn view_class() -> Option<&'static AnyClass> {
    if cfg!(target_os = "ios") {
        AnyClass::get(c"UIView")
    } else {
        AnyClass::get(c"NSView")
    }
}

pub(crate) fn view_controller_class(name: &str) -> Option<&'static AnyClass> {
    let name = CString::new(name).ok()?;
    if let Some(existing) = AnyClass::get(&name) {
        return Some(existing);
    }
    let mut builder = ClassBuilder::new(&name, superclass()?)?;
    builder.add_ivar::<*mut c_void>(LINK_IVAR);
    if let Some(protocol) = crate::classes::factory_protocol() {
        builder.add_protocol(protocol);
    }
    // SAFETY: each function has the signature of the method it implements.
    unsafe {
        builder.add_method(
            sel!(createAudioUnitWithComponentDescription:error:),
            create_audio_unit as unsafe extern "C-unwind" fn(_, _, _, _) -> _,
        );
        builder.add_method(
            sel!(loadView),
            load_view as unsafe extern "C-unwind" fn(_, _),
        );
        builder.add_method(
            sel!(preferredContentSize),
            preferred_content_size as unsafe extern "C-unwind" fn(_, _) -> _,
        );
        let layout = if cfg!(target_os = "ios") {
            sel!(viewDidLayoutSubviews)
        } else {
            sel!(viewDidLayout)
        };
        builder.add_method(layout, view_did_layout as unsafe extern "C-unwind" fn(_, _));
        builder.add_method(sel!(dealloc), dealloc as unsafe extern "C-unwind" fn(_, _));
    }
    Some(builder.register())
}

/// The controller's link, made on first use.
///
/// # Safety
///
/// `controller` must be an instance of the controller class.
unsafe fn link(controller: &AnyObject) -> Option<Arc<ViewLink>> {
    let ivar = controller.class().instance_variable(LINK_IVAR)?;
    // SAFETY: the ivar was added as a pointer, which an `AtomicPtr` has the layout of,
    // and lives as long as the controller; every use of it goes through the atomic.
    let slot = unsafe {
        &*ivar
            .load_ptr::<*mut c_void>(controller)
            .cast::<AtomicPtr<ViewLink>>()
    };
    Some(link_in(slot, || ViewLink {
        unit: Mutex::new(None),
        view: AtomicPtr::new(std::ptr::null_mut()),
        controller: AtomicPtr::new((controller as *const AnyObject).cast_mut()),
        attached: AtomicBool::new(false),
        preferred: Mutex::new(PLACEHOLDER),
    }))
}

/// The link `slot` holds, made by `make` when there is none yet. The first uses come from
/// two threads at once (the system asks for the unit on its XPC queue while the main
/// thread loads the view): both get the same link.
fn link_in(slot: &AtomicPtr<ViewLink>, make: impl FnOnce() -> ViewLink) -> Arc<ViewLink> {
    let mut held = slot.load(Ordering::Acquire);
    if held.is_null() {
        let made = Arc::into_raw(Arc::new(make())).cast_mut();
        held = match slot.compare_exchange(
            std::ptr::null_mut(),
            made,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => made,
            Err(first) => {
                // SAFETY: the link made above, which no one else has seen.
                drop(unsafe { Arc::from_raw(made) });
                first
            }
        };
    }
    // SAFETY: the slot holds a leaked `Arc` until the controller's dealloc, which no
    // other use of the controller overlaps; the caller gets a reference of its own.
    unsafe {
        Arc::increment_strong_count(held);
        Arc::from_raw(held)
    }
}

unsafe extern "C-unwind" fn create_audio_unit(
    this: *mut AnyObject,
    _sel: Sel,
    description: AudioComponentDescription,
    error: *mut *mut NSError,
) -> *mut AnyObject {
    nova_au_common::guard("auv3 createAudioUnit", std::ptr::null_mut(), || {
        let Some(classes) = crate::classes::classes() else {
            return std::ptr::null_mut();
        };
        // SAFETY: a new object of our unit class through its designated initialiser.
        let object: Option<Retained<AnyObject>> = unsafe {
            let allocated: *mut AnyObject = msg_send![classes.unit, alloc];
            let object: *mut AnyObject = msg_send![
                allocated,
                initWithComponentDescription: description,
                options: 0u32,
                error: error
            ];
            Retained::from_raw(object)
        };
        let Some(object) = object else {
            return std::ptr::null_mut();
        };
        // SAFETY: the system calls our controller.
        let controller = unsafe { &*this };
        // SAFETY: our unit object.
        if let (Some(link), Some(unit)) = (unsafe { link(controller) }, unsafe {
            crate::classes::unit_of(&object)
        }) {
            *unit.view.lock() = Some(Arc::downgrade(&link));
            *link.unit.lock() = Some((crate::unit::KeepAlive::new(object.clone()), unit));
            // The system asks for units on its XPC queue, and views belong to the main
            // thread. The host asks for the view, and reads its size, once the unit is
            // back, so the editor is put in place first (other AUv3 plugins also make
            // their editor in a synchronous main-thread call here). The wait is bounded: a
            // host whose main thread waits for this unit gets it without the editor, which
            // opens once the main thread runs again.
            let on_main = link.clone();
            let attached =
                run_on_main_within(MAIN_THREAD_WAIT, move || attach_when_ready(&on_main));
            // An attach that panicked on the main thread is not queued again.
            if attached == MainHop::NotTakenUp {
                log::warn!(
                    "auv3: the main thread didn't open the editor within {} ms; it opens \
                     when the main thread is free",
                    MAIN_THREAD_WAIT.as_millis()
                );
                run_on_main_async(move || attach_when_ready(&link));
            }
        }
        Retained::autorelease_return(object)
    })
}

unsafe extern "C-unwind" fn load_view(this: *mut AnyObject, _sel: Sel) {
    nova_au_common::guard("auv3 loadView", (), || {
        // SAFETY: the system calls our controller.
        let controller = unsafe { &*this };
        let Some(class) = view_class() else {
            return;
        };
        // The system loads the view as the extension starts, before it asks for a unit,
        // and hosts take the size it has then: the editor's default size, while there is
        // no unit to ask (other AUv3 plugins make their editor here for the same reason).
        let size = crate::classes::default_editor_size().map_or(PLACEHOLDER, ns_size);
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), size);
        // SAFETY: a plain view as the controller's, on the main thread.
        unsafe {
            let view: *mut AnyObject = msg_send![class, alloc];
            let view: *mut AnyObject = msg_send![view, initWithFrame: frame];
            let Some(view) = Retained::from_raw(view) else {
                return;
            };
            let _: () = msg_send![controller, setView: &*view];
            if let Some(link) = link(controller) {
                link.view
                    .store(Retained::as_ptr(&view).cast_mut(), Ordering::Release);
                {
                    let mut preferred = link.preferred.lock();
                    if *preferred == PLACEHOLDER {
                        *preferred = size;
                    }
                }
                attach_when_ready(&link);
            }
        }
    });
}

unsafe extern "C-unwind" fn preferred_content_size(this: *mut AnyObject, _sel: Sel) -> NSSize {
    nova_au_common::guard("auv3 preferredContentSize", PLACEHOLDER, || {
        // SAFETY: the system calls our controller.
        unsafe { link(&*this) }.map_or(PLACEHOLDER, |link| *link.preferred.lock())
    })
}

unsafe extern "C-unwind" fn view_did_layout(this: *mut AnyObject, _sel: Sel) {
    // The superclass's own layout first (the class was built on it, so it is there).
    if let Some(superclass) = superclass() {
        // SAFETY: the system calls this method on one of our controllers, whose
        // superclass implements the layout method of its platform.
        unsafe {
            #[cfg(target_os = "ios")]
            let _: () = msg_send![super(&*this, superclass), viewDidLayoutSubviews];
            #[cfg(not(target_os = "ios"))]
            let _: () = msg_send![super(&*this, superclass), viewDidLayout];
        }
    }
    nova_au_common::guard("auv3 viewDidLayout", (), || {
        // SAFETY: the system calls our controller.
        let Some(link) = (unsafe { link(&*this) }) else {
            return;
        };
        if !link.attached.load(Ordering::Acquire) {
            return;
        }
        let Some(unit) = link.unit.lock().as_ref().map(|(_, unit)| unit.clone()) else {
            return;
        };
        let view = link.view.load(Ordering::Acquire);
        // SAFETY: the controller's live view.
        let Some(bounds) =
            (unsafe { view.as_ref() }).map(|view| unsafe { msg_send![view, bounds] })
        else {
            return;
        };
        let bounds: NSRect = bounds;
        let Some(gui) = unit.engine.caps.gui.as_ref() else {
            return;
        };
        // The controller lays a fixed editor's view out too: only one that resizes is told.
        if !gui.query().can_resize() {
            return;
        }
        let size = frame_size_from_host(
            gui_size(bounds.size.width, bounds.size.height),
            true,
            |size| gui.query().adjust_size(size).ok(),
        );
        let _host = unit.enter();
        let _ = gui.main_thread().set_size(size);
    });
}

unsafe extern "C-unwind" fn dealloc(this: *mut AnyObject, _sel: Sel) {
    nova_au_common::guard("auv3 dealloc", (), || {
        // SAFETY: the runtime releases our controller.
        let controller = unsafe { &*this };
        let Some(ivar) = controller.class().instance_variable(LINK_IVAR) else {
            return;
        };
        // SAFETY: the ivar holds the leaked link or null, behind an atomic as in `link`.
        let slot = unsafe {
            &*ivar
                .load_ptr::<*mut c_void>(controller)
                .cast::<AtomicPtr<ViewLink>>()
        };
        let pointer = slot.swap(std::ptr::null_mut(), Ordering::AcqRel);
        if pointer.is_null() {
            return;
        }
        // SAFETY: the reference the ivar held.
        let link = unsafe { Arc::from_raw(pointer) };
        link.controller
            .store(std::ptr::null_mut(), Ordering::Release);
        let unit = link.unit.lock().take();
        if let Some((_, unit)) = unit {
            detach(&unit, &link);
        }
    });
    // The superclass's dealloc, last.
    if let Some(superclass) = superclass() {
        // SAFETY: the runtime deallocates one of our controllers; nothing touches it
        // after this message.
        unsafe {
            let _: () = msg_send![super(&*this, superclass), dealloc];
        }
    }
}

fn ns_size(size: GuiSize) -> NSSize {
    NSSize::new(f64::from(size.width), f64::from(size.height))
}

/// Puts the editor in the controller's view once both the view and the unit exist.
/// `[main-thread]`
fn attach_when_ready(link: &Arc<ViewLink>) {
    let view = link.view.load(Ordering::Acquire);
    let controller = link.controller.load(Ordering::Acquire);
    let unit = link.unit.lock().as_ref().map(|(_, unit)| unit.clone());
    let (Some(unit), false, false) = (unit, view.is_null(), controller.is_null()) else {
        return;
    };
    if link.attached.load(Ordering::Acquire) {
        return;
    }
    let Some(gui) = unit.engine.caps.gui.clone() else {
        return;
    };
    let Some(window) = HostWindow::cocoa(view.cast()) else {
        return;
    };
    let _host = unit.enter();
    if !unit.editor_open.load(Ordering::Acquire) {
        if create_editor("auv3", gui.as_ref()).is_err() {
            return;
        }
        unit.editor_open.store(true, Ordering::Release);
    }
    let size = gui.query().get_size().map_or(PLACEHOLDER, ns_size);
    *link.preferred.lock() = size;
    // SAFETY: the controller and its view, on the main thread; the setter tells the
    // host's observers, who read the size back from `preferredContentSize`.
    unsafe {
        let _: () = msg_send![controller, setPreferredContentSize: size];
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), size);
        let _: () = msg_send![view, setFrame: frame];
    }
    let attached = gui_size(size.width, size.height);
    if attach_editor("auv3", gui.as_ref(), window, |_| Some(attached)).is_err() {
        // In no view, the editor is of no use: the controller's view stays empty.
        editor::destroy_if_open(&unit.editor_open, Some(&gui));
        return;
    }
    link.attached.store(true, Ordering::Release);
}

/// Takes the editor down if `link`'s controller holds it. `[main-thread]`
fn detach(unit: &Unit, link: &ViewLink) {
    if !link.attached.swap(false, Ordering::AcqRel) {
        return;
    }
    let _host = unit.enter();
    *unit.view.lock() = None;
    editor::destroy_if_open(&unit.editor_open, unit.engine.caps.gui.as_ref());
}

/// The unit closes: an open editor is destroyed, on the main thread when that takes the
/// close up in time ([`editor::close_with_unit`]).
pub(crate) fn close_editor(unit: &Arc<Unit>) {
    if unit.editor_open.load(Ordering::Acquire) {
        editor::close_with_unit("auv3", unit, close_editor_now);
    }
}

fn close_editor_now(unit: &Unit) {
    let link = unit.view.lock().as_ref().and_then(Weak::upgrade);
    match link {
        Some(link) => detach(unit, &link),
        None => {
            let _host = unit.enter();
            editor::destroy_if_open(&unit.editor_open, unit.engine.caps.gui.as_ref());
        }
    }
}

/// The plugin asks for a new editor size: at once on the main thread, else from the next
/// tick.
pub(crate) fn request_resize(unit: &Unit, size: GuiSize) -> PluginResult<()> {
    editor::request_resize(
        &unit.engine.requests.resize,
        &unit.editor_open,
        size,
        |size| resize_now(unit, size),
    )
}

/// The controller's preferred size (hosts observe it and resize their window) and its
/// view's frame. `[main-thread]`
pub(crate) fn resize_now(unit: &Unit, size: GuiSize) -> bool {
    let Some(link) = unit.view.lock().as_ref().and_then(Weak::upgrade) else {
        return false;
    };
    let (controller, view) = (
        link.controller.load(Ordering::Acquire),
        link.view.load(Ordering::Acquire),
    );
    if controller.is_null() || view.is_null() {
        return false;
    }
    let points = ns_size(size);
    *link.preferred.lock() = points;
    // SAFETY: the live controller and view the link names, on the main thread.
    unsafe {
        let _: () = msg_send![controller, setPreferredContentSize: points];
        let _: () = msg_send![view, setFrame: NSRect::new(NSPoint::new(0.0, 0.0), points)];
    }
    if let Some(gui) = &unit.engine.caps.gui {
        let _ = gui.main_thread().set_size(size);
    }
    true
}

/// The sizes of a host's `AUAudioUnitViewConfiguration`s.
///
/// # Safety
///
/// `configurations` must be null or an `NSArray` of `AUAudioUnitViewConfiguration`s.
pub(crate) unsafe fn configuration_sizes(configurations: *mut AnyObject) -> Vec<(f64, f64)> {
    // SAFETY: guaranteed by the caller.
    let Some(array) = (unsafe { configurations.as_ref() }) else {
        return Vec::new();
    };
    // SAFETY: as above.
    unsafe {
        let count: usize = msg_send![array, count];
        (0..count)
            .map(|index| {
                let configuration: *mut AnyObject = msg_send![array, objectAtIndex: index];
                let width: f64 = msg_send![configuration, width];
                let height: f64 = msg_send![configuration, height];
                (width, height)
            })
            .collect()
    }
}

impl Unit {
    /// `supportedViewConfigurations:`: every size for a resizable editor, else those that
    /// fit it whole.
    pub(crate) fn supported_view_configurations(&self, sizes: &[(f64, f64)]) -> Vec<usize> {
        let Some(gui) = self.engine.caps.gui.as_ref() else {
            return Vec::new();
        };
        if gui.query().can_resize() {
            return (0..sizes.len()).collect();
        }
        let Ok(own) = gui.query().get_size() else {
            return Vec::new();
        };
        sizes
            .iter()
            .enumerate()
            .filter(|(_, (width, height))| {
                // A zero size is the host's "as large as you like".
                (*width == 0.0 && *height == 0.0)
                    || (*width >= f64::from(own.width) && *height >= f64::from(own.height))
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// `selectViewConfiguration:`: the editor takes the nearest size it allows.
    pub(crate) fn select_view_configuration(&self, width: f64, height: f64) {
        let Some(gui) = self.engine.caps.gui.as_ref() else {
            return;
        };
        if width <= 0.0 || height <= 0.0 || !gui.query().can_resize() {
            return;
        }
        let size = gui_size(width, height);
        let size = gui.query().adjust_size(size).unwrap_or(size);
        if is_main_thread() {
            resize_now(self, size);
        } else if self.engine.requests.resize.set(size).is_err() {
            log::info!(
                "auv3: a view configuration of {width} by {height} is no size an editor takes"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_that_first_use_a_controller_together_share_one_link() {
        for _ in 0..200 {
            let slot = AtomicPtr::new(std::ptr::null_mut());
            let made = std::sync::atomic::AtomicU32::new(0);
            let make = || {
                made.fetch_add(1, Ordering::Relaxed);
                ViewLink {
                    unit: Mutex::new(None),
                    view: AtomicPtr::new(std::ptr::null_mut()),
                    controller: AtomicPtr::new(std::ptr::null_mut()),
                    attached: AtomicBool::new(false),
                    preferred: Mutex::new(PLACEHOLDER),
                }
            };
            let start = std::sync::Barrier::new(2);
            let (first, second) = std::thread::scope(|scope| {
                let racer = || {
                    start.wait();
                    link_in(&slot, make)
                };
                let (first, second) = (scope.spawn(racer), scope.spawn(racer));
                (first.join().unwrap(), second.join().unwrap())
            });
            assert!(Arc::ptr_eq(&first, &second));
            // The slot's reference and the two handed out: a link made by the thread that
            // lost was dropped.
            assert_eq!(Arc::strong_count(&first), 3);
            assert!(made.load(Ordering::Relaxed) >= 1);
            // SAFETY: the reference the slot holds, taken back as dealloc does.
            drop(unsafe { Arc::from_raw(slot.load(Ordering::Acquire)) });
        }
    }
}
