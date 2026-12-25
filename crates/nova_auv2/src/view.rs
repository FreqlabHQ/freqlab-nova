//! The editor: `kAudioUnitProperty_CocoaUI` names a view factory class (`AUCocoaUIBase`)
//! whose `uiViewForAudioUnit:withSize:` makes an `NSView` holding the plugin's editor
//! (`PluginGuiExtension`, `nova_gui_host`: the WebView or its own native view).
//!
//! Both classes are registered at run time under names unique to the plugin and its
//! version: two Nova AUs load into one process, and the Objective-C runtime keeps the first
//! class of a name. Their behaviour is clap-wrapper's (`wrappedview.asinclude.mm`), with
//! these differences:
//! - the editor lives as long as its view: a view detached from its window keeps it, and
//!   `Uninitialize` doesn't close it (`quirks`' module notes);
//! - a replacement view reuses the open editor, and a stale view's teardown is ignored;
//! - a size the host sets on the view is the nearest one `adjust_size` allows;
//! - a resize the plugin asks for while it's being created lands on the frame and isn't
//!   echoed back into it.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_void};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use nova_au_common::editor::{self, gui_size};
use nova_au_common::quirks::frame_size_from_host;
use nova_format_runtime::{attach_editor, create_editor};
use nova_plugin_api::{GuiSize, HostWindow, PluginResult};
use objc2::rc::Retained;
use objc2::runtime::{
    AnyClass, AnyObject, AnyProtocol, ClassBuilder, NSObject, ProtocolBuilder, Sel,
};
use objc2::{ClassType, msg_send, sel};
use objc2_app_kit::{NSAutoresizingMaskOptions, NSView};
use objc2_core_foundation::{CFRetained, CFURL};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use parking_lot::Mutex;

use crate::cf::{cf_string, into_owned_ptr};
use crate::instance::Instance;
use crate::sys::*;

/// One view of the editor, shared between the `NSView` (through its ivar) and the instance.
pub(crate) struct ViewLink {
    instance: Weak<Instance>,
    view: AtomicPtr<AnyObject>,
    /// The view holds the editor and answers for it (clap-wrapper's canary). False until the
    /// editor is created, and once torn down.
    live: AtomicBool,
    /// Inside the view's own `setFrame:`, whose `NSView` implementation calls
    /// `setFrameSize:`.
    setting_frame: AtomicBool,
}

const LINK_IVAR: &CStr = c"novaLink";

struct Classes {
    view: &'static AnyClass,
}

/// The classes of each plugin, by name.
static CLASSES: Mutex<Option<HashMap<String, &'static Classes>>> = Mutex::new(None);

fn sanitised(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

/// The factory class name hosts are given.
fn class_name(instance: &Instance) -> String {
    format!(
        "NovaAUView_{}_{}",
        sanitised(instance.plugin_id),
        sanitised(instance.plugin_version)
    )
}

fn classes(instance: &Instance) -> Option<&'static Classes> {
    let name = class_name(instance);
    let mut registry = CLASSES.lock();
    let map = registry.get_or_insert_with(HashMap::new);
    if let Some(classes) = map.get(&name) {
        return Some(classes);
    }
    let classes: &'static Classes = Box::leak(Box::new(register(&name, instance.plugin_name)?));
    map.insert(name, classes);
    Some(classes)
}

fn register(name: &str, plugin_name: &str) -> Option<Classes> {
    if !load_appkit() {
        log::warn!("au: AppKit isn't available, so there is no Cocoa view");
        return None;
    }
    let view_name = CString::new(format!("{name}_NSView")).ok()?;
    let factory_name = CString::new(name).ok()?;
    let view = match AnyClass::get(&view_name) {
        Some(existing) => existing,
        None => {
            let mut builder = ClassBuilder::new(&view_name, NSView::class())?;
            builder.add_ivar::<*mut c_void>(LINK_IVAR);
            // SAFETY: each function has the method's signature.
            unsafe {
                builder.add_method(
                    sel!(setFrame:),
                    set_frame as unsafe extern "C-unwind" fn(_, _, _),
                );
                builder.add_method(
                    sel!(setFrameSize:),
                    set_frame_size as unsafe extern "C-unwind" fn(_, _, _),
                );
                builder.add_method(sel!(dealloc), dealloc as unsafe extern "C-unwind" fn(_, _));
            }
            builder.register()
        }
    };
    let factory = match AnyClass::get(&factory_name) {
        Some(existing) => existing,
        None => register_factory(&factory_name)?,
    };
    VIEW_NAMES.lock().get_or_insert_with(HashMap::new).insert(
        factory as *const AnyClass as usize,
        format!("{plugin_name} View"),
    );
    Some(Classes { view })
}

/// Storage for the factory classes, inside this binary's image. Hosts find the class with
/// `-[NSBundle classNamed:]` on the bundle `CocoaUI` names, which only answers for classes
/// the bundle's image holds; a class the runtime allocates (`objc_allocateClassPair`, what
/// `ClassBuilder` uses) is in none, so the pair is laid out here and initialised in place
/// with `objc_initializeClassPair`.
///
/// The runtime's header declares that function for the Swift runtime's use: it takes no
/// size, so it trusts the storage to hold two class objects. Each slot reserves
/// [`CLASS_WORDS`] words per class (a class object is five words on current systems), and
/// registration asks the running runtime how large a class object is and gives up, without
/// an editor, rather than hand over a slot that is too small.
///
/// What would remove this: a one-line Objective-C class stub per plugin compiled by
/// `nova_build` (it would need a C compiler when a plugin is built, which is why it isn't
/// done), or hosts finding the class with `NSClassFromString`.
#[repr(C, align(16))]
struct ClassStorage([[usize; CLASS_WORDS]; 2]);

/// Words reserved per class.
const CLASS_WORDS: usize = 32;
/// Factory classes one binary can register (one per plugin it holds).
const MAX_FACTORIES: usize = 32;

struct FactoryStorage(std::cell::UnsafeCell<[ClassStorage; MAX_FACTORIES]>);

// SAFETY: slots are handed out under the `CLASSES` lock, each once (`FACTORIES_USED` only
// grows), and a slot handed out is from then on written only by the Objective-C runtime.
unsafe impl Sync for FactoryStorage {}

static FACTORY_STORAGE: FactoryStorage = FactoryStorage(std::cell::UnsafeCell::new(
    [const { ClassStorage([[0; CLASS_WORDS]; 2]) }; MAX_FACTORIES],
));
static FACTORIES_USED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_initializeClassPair(
        superclass: *const AnyClass,
        name: *const std::ffi::c_char,
        class: *mut c_void,
        metaclass: *mut c_void,
    ) -> *mut AnyClass;
    fn objc_registerClassPair(class: *mut AnyClass);
    fn class_addMethod(
        class: *mut AnyClass,
        name: Sel,
        imp: *const c_void,
        types: *const std::ffi::c_char,
    ) -> bool;
    fn class_addProtocol(class: *mut AnyClass, protocol: *const AnyProtocol) -> bool;
    fn class_getInstanceSize(class: *const AnyClass) -> usize;
}

/// The view factory: `AUCocoaUIBase`, with `description`. `[CLASSES lock]`
fn register_factory(name: &CStr) -> Option<&'static AnyClass> {
    // Under the `CLASSES` lock: read here, advanced only once the class is registered, so
    // a failed registration doesn't use a slot up.
    let slot = FACTORIES_USED.load(Ordering::Acquire);
    if slot >= MAX_FACTORIES {
        log::warn!("au: no room for another editor class");
        return None;
    }
    // A class object is an instance of its metaclass: the runtime says how large one is.
    // SAFETY: `class_getInstanceSize` reads a registered class's (NSObject's metaclass's)
    // size.
    let class_bytes = unsafe { class_getInstanceSize(NSObject::class().metaclass()) };
    if class_bytes > CLASS_WORDS * size_of::<usize>() {
        log::warn!("au: this system's classes are larger than the editor class's storage");
        return None;
    }
    // SAFETY: slot `slot` has not been handed out (see `FactoryStorage`), so nothing else
    // refers to it; it is zeroed, as the runtime requires, and static, so never moved.
    let storage = unsafe { &mut (*FACTORY_STORAGE.0.get())[slot] };
    // SAFETY: the class pair is initialised in storage large enough for it (checked
    // above) that lives for the process; each method is added with the type encoding of
    // its Rust signature before the class is registered, and a registered class lives for
    // the process, so the reference is `'static`.
    unsafe {
        let class = objc_initializeClassPair(
            NSObject::class(),
            name.as_ptr(),
            storage.0[0].as_mut_ptr().cast(),
            storage.0[1].as_mut_ptr().cast(),
        );
        if class.is_null() {
            // The runtime may have written to the slot: it isn't used again.
            FACTORIES_USED.store(slot + 1, Ordering::Release);
            return None;
        }
        class_addMethod(
            class,
            sel!(interfaceVersion),
            interface_version as *const c_void,
            c"I@:".as_ptr(),
        );
        class_addMethod(
            class,
            sel!(uiViewForAudioUnit:withSize:),
            view_for_unit as *const c_void,
            c"@@:^{ComponentInstanceRecord=}{CGSize=dd}".as_ptr(),
        );
        class_addMethod(
            class,
            sel!(description),
            description as *const c_void,
            c"@@:".as_ptr(),
        );
        // Without the protocol (it could be neither found nor registered) the class still
        // answers its two methods, which is what hosts call.
        if let Some(protocol) = cocoa_ui_protocol() {
            class_addProtocol(class, protocol);
        }
        objc_registerClassPair(class);
        FACTORIES_USED.store(slot + 1, Ordering::Release);
        Some(&*class)
    }
}

/// The views' names (`description`), by factory class.
static VIEW_NAMES: Mutex<Option<HashMap<usize, String>>> = Mutex::new(None);

/// `AUCocoaUIBase`, as AudioToolbox declares it; registered here when nothing in the
/// process has used it yet.
fn cocoa_ui_protocol() -> Option<&'static AnyProtocol> {
    static PROTOCOL: OnceLock<Option<&'static AnyProtocol>> = OnceLock::new();
    *PROTOCOL.get_or_init(|| {
        if let Some(protocol) = AnyProtocol::get(c"AUCocoaUIBase") {
            return Some(protocol);
        }
        match ProtocolBuilder::new(c"AUCocoaUIBase") {
            Some(mut builder) => {
                builder.add_method_description::<(), u32>(sel!(interfaceVersion), true);
                builder.add_method_description::<(AudioUnit, NSSize), *mut AnyObject>(
                    sel!(uiViewForAudioUnit:withSize:),
                    true,
                );
                Some(builder.register())
            }
            // The name was taken between the two looks: by whoever registered it.
            None => AnyProtocol::get(c"AUCocoaUIBase"),
        }
    })
}

/// Makes sure AppKit is in the process, for the view classes' superclass (`NSView`). A host
/// with a UI has loaded it, but a command-line host (auval) asks for the Cocoa view without
/// it, and the plugin's own code needn't link it: the WebView brings it in through WebKit,
/// while a native editor may look its classes up at run time. Loading it here is what
/// linking the framework would do, only once a host asks for the editor.
fn load_appkit() -> bool {
    const APPKIT: &CStr = c"/System/Library/Frameworks/AppKit.framework/AppKit";
    if AnyClass::get(c"NSView").is_some() {
        return true;
    }
    // SAFETY: loading a system framework; the handle is kept for the process's life.
    let handle =
        unsafe { libc_dl::dlopen(APPKIT.as_ptr(), libc_dl::RTLD_LAZY | libc_dl::RTLD_GLOBAL) };
    !handle.is_null() && AnyClass::get(c"NSView").is_some()
}

/// The directory of the bundle this binary is in (`…/Name.component`).
fn bundle_url() -> Option<CFRetained<CFURL>> {
    let mut info = std::mem::MaybeUninit::<libc_dl::DlInfo>::zeroed();
    // SAFETY: an address inside this binary; dladdr fills the info.
    let found = unsafe { libc_dl::dladdr(bundle_url as *const c_void, info.as_mut_ptr()) };
    if found == 0 {
        return None;
    }
    // SAFETY: dladdr succeeded.
    let info = unsafe { info.assume_init() };
    if info.dli_fname.is_null() {
        return None;
    }
    // SAFETY: the loader's NUL-terminated path.
    let path = unsafe { CStr::from_ptr(info.dli_fname) }.to_str().ok()?;
    let bundle = std::path::Path::new(path).parent()?.parent()?.parent()?;
    CFURL::from_directory_path(bundle)
}

mod libc_dl {
    use std::ffi::{c_char, c_int, c_void};

    #[repr(C)]
    pub(super) struct DlInfo {
        pub(super) dli_fname: *const c_char,
        pub(super) dli_fbase: *mut c_void,
        pub(super) dli_sname: *const c_char,
        pub(super) dli_saddr: *mut c_void,
    }

    pub(super) const RTLD_LAZY: c_int = 0x1;
    pub(super) const RTLD_GLOBAL: c_int = 0x8;

    unsafe extern "C" {
        pub(super) fn dladdr(address: *const c_void, info: *mut DlInfo) -> c_int;
        pub(super) fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
    }
}

/// `kAudioUnitProperty_CocoaUI`: the bundle and the factory class; +1 references.
pub(crate) fn cocoa_view_info(instance: &Instance) -> Option<AudioUnitCocoaViewInfo> {
    classes(instance)?;
    let url = bundle_url()?;
    let name = cf_string(&class_name(instance));
    Some(AudioUnitCocoaViewInfo {
        mCocoaAUViewBundleLocation: NonNull::new(into_owned_ptr(url).cast_mut())?,
        mCocoaAUViewClass: [NonNull::new(into_owned_ptr(name).cast_mut())?],
    })
}

// The factory's methods.

unsafe extern "C-unwind" fn interface_version(_this: *mut AnyObject, _sel: Sel) -> u32 {
    0
}

unsafe extern "C-unwind" fn description(this: *mut AnyObject, _sel: Sel) -> *mut NSString {
    crate::guard("au description", std::ptr::null_mut(), || {
        let name = VIEW_NAMES
            .lock()
            .as_ref()
            .and_then(|names| {
                // SAFETY: the runtime calls the method with a live instance of a factory
                // class.
                let class = unsafe { (*this).class() };
                names.get(&(class as *const AnyClass as usize)).cloned()
            })
            .unwrap_or_else(|| "Nova View".to_owned());
        Retained::autorelease_return(NSString::from_str(&name))
    })
}

unsafe extern "C-unwind" fn view_for_unit(
    _this: *mut AnyObject,
    _sel: Sel,
    unit: AudioUnit,
    size: NSSize,
) -> *mut AnyObject {
    crate::guard("au uiViewForAudioUnit", std::ptr::null_mut(), || {
        let mut pointer: *const Instance = std::ptr::null();
        let mut length = std::mem::size_of::<*const c_void>() as u32;
        // SAFETY: the host's unit, asked for our own private property.
        let status = unsafe {
            AudioUnitGetProperty(
                unit,
                PROPERTY_VIEW_CONNECTION,
                kAudioUnitScope_Global,
                0,
                NonNull::from(&mut pointer).cast(),
                NonNull::from(&mut length),
            )
        };
        if status != NO_ERR || pointer.is_null() {
            return std::ptr::null_mut();
        }
        // SAFETY: the unit is open, so its instance is alive; a new strong reference.
        let instance = unsafe {
            Arc::increment_strong_count(pointer);
            Arc::from_raw(pointer)
        };
        match open_view(&instance, size) {
            Some(view) => Retained::autorelease_return(view).cast(),
            None => std::ptr::null_mut(),
        }
    })
}

fn open_view(instance: &Arc<Instance>, size: NSSize) -> Option<Retained<AnyObject>> {
    let gui = instance.engine.caps.gui.clone()?;
    let classes = classes(instance)?;
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), size);
    // SAFETY: a new view of our NSView subclass; AppKit is done with it before the editor
    // exists, so a resize asked for during create can land on its frame.
    let view: Retained<AnyObject> = unsafe {
        let allocated: *mut AnyObject = msg_send![classes.view, alloc];
        let view: *mut AnyObject = msg_send![allocated, initWithFrame: frame];
        Retained::from_raw(view)?
    };
    let link = Arc::new(ViewLink {
        instance: Arc::downgrade(instance),
        view: AtomicPtr::new(Retained::as_ptr(&view).cast_mut()),
        live: AtomicBool::new(false),
        setting_frame: AtomicBool::new(false),
    });
    // SAFETY: the ivar the class was built with, holding a leaked Arc until dealloc.
    unsafe { set_link(&view, Some(link.clone())) };
    let _host = instance.enter();
    let reuse = instance.editor_open.load(Ordering::Acquire);
    *instance.view.lock() = Some(link.clone());
    if !reuse {
        if create_editor("au", gui.as_ref()).is_err() {
            *instance.view.lock() = None;
            return None;
        }
        instance.editor_open.store(true, Ordering::Release);
    }
    // Only now may the view hand sizes to the plugin: a resize from inside create() is
    // on the frame already, and echoing it would re-enter create().
    link.live.store(true, Ordering::Release);
    // SAFETY: our view, on the main thread.
    let current: NSRect = unsafe { msg_send![&*view, frame] };
    let mut size = current.size;
    if current.size == frame.size
        && let Ok(preferred) = gui.query().get_size()
    {
        size = NSSize::new(f64::from(preferred.width), f64::from(preferred.height));
        // SAFETY: as above.
        unsafe {
            let _: () = msg_send![&*view, setFrameSize: size];
        }
    }
    let query = gui.query();
    if query.can_resize() {
        let mut mask = NSAutoresizingMaskOptions::empty();
        if let Some(hints) = query.resize_hints() {
            if hints.can_resize_horizontally {
                mask |= NSAutoresizingMaskOptions::ViewWidthSizable;
            }
            if hints.can_resize_vertically {
                mask |= NSAutoresizingMaskOptions::ViewHeightSizable;
            }
        }
        // SAFETY: as above.
        unsafe {
            let _: () = msg_send![&*view, setAutoresizingMask: mask];
        }
    }
    // A retained view's address is never null. Sizes are points: AU editors don't get a
    // scale.
    let window = HostWindow::cocoa(Retained::as_ptr(&view).cast_mut().cast())?;
    let size = gui_size(size.width, size.height);
    if attach_editor("au", gui.as_ref(), window, |_| Some(size)).is_err() {
        // The host gets no view rather than an empty one.
        destroy_editor(instance, &link);
        return None;
    }
    Some(view)
}

/// # Safety
///
/// `view` must be an instance of one of our view classes.
unsafe fn set_link(view: &AnyObject, link: Option<Arc<ViewLink>>) {
    let class = view.class();
    let Some(ivar) = class.instance_variable(LINK_IVAR) else {
        return;
    };
    // SAFETY: the ivar was added as a pointer.
    unsafe {
        let slot = ivar.load_ptr::<*mut c_void>(view);
        let old = std::mem::replace(
            &mut *slot,
            link.map_or(std::ptr::null_mut(), |link| {
                Arc::into_raw(link).cast_mut().cast()
            }),
        );
        if !old.is_null() {
            drop(Arc::from_raw(old.cast::<ViewLink>()));
        }
    }
}

/// # Safety
///
/// As [`set_link`].
unsafe fn link(view: &AnyObject) -> Option<Arc<ViewLink>> {
    let ivar = view.class().instance_variable(LINK_IVAR)?;
    // SAFETY: as in `set_link`.
    unsafe {
        let pointer = *ivar.load::<*mut c_void>(view);
        if pointer.is_null() {
            return None;
        }
        Arc::increment_strong_count(pointer.cast::<ViewLink>());
        Some(Arc::from_raw(pointer.cast::<ViewLink>()))
    }
}

// The view's methods.

unsafe extern "C-unwind" fn set_frame(this: *mut AnyObject, _sel: Sel, mut frame: NSRect) {
    crate::guard("au setFrame", (), || {
        // SAFETY: AppKit calls with one of our views.
        let view = unsafe { &*this };
        // SAFETY: as above.
        let link = unsafe { link(view) };
        let live = link
            .as_ref()
            .filter(|link| link.live.load(Ordering::Acquire));
        let instance = live.and_then(|link| link.instance.upgrade());
        let gui = instance
            .as_ref()
            .and_then(|instance| instance.engine.caps.gui.clone());
        let (Some(link), Some(instance), Some(gui)) = (live, instance, gui) else {
            // SAFETY: NSView's own implementation.
            unsafe {
                let _: () = msg_send![super(view, NSView::class()), setFrame: frame];
            }
            return;
        };
        let _host = instance.enter();
        let size = frame_size_from_host(
            gui_size(frame.size.width, frame.size.height),
            gui.query().can_resize(),
            |size| gui.query().adjust_size(size).ok(),
        );
        frame.size = NSSize::new(f64::from(size.width), f64::from(size.height));
        link.setting_frame.store(true, Ordering::Release);
        // SAFETY: as above.
        unsafe {
            let _: () = msg_send![super(view, NSView::class()), setFrame: frame];
        }
        link.setting_frame.store(false, Ordering::Release);
        let _ = gui.main_thread().set_size(size);
    });
}

unsafe extern "C-unwind" fn set_frame_size(this: *mut AnyObject, _sel: Sel, size: NSSize) {
    crate::guard("au setFrameSize", (), || {
        // SAFETY: AppKit calls with one of our views.
        let view = unsafe { &*this };
        // SAFETY: as above.
        let link = unsafe { link(view) };
        let through = link.as_ref().is_none_or(|link| {
            !link.live.load(Ordering::Acquire) || link.setting_frame.load(Ordering::Acquire)
        });
        // SAFETY: as above.
        unsafe {
            if through {
                let _: () = msg_send![super(view, NSView::class()), setFrameSize: size];
            } else {
                let mut frame: NSRect = msg_send![view, frame];
                frame.size = size;
                let _: () = msg_send![view, setFrame: frame];
            }
        }
    });
}

unsafe extern "C-unwind" fn dealloc(this: *mut AnyObject, _sel: Sel) {
    crate::guard("au dealloc", (), || {
        // SAFETY: AppKit releases one of our views.
        let view = unsafe { &*this };
        // SAFETY: as above.
        if let Some(link) = unsafe { link(view) } {
            // The view is going away for good: the editor goes with it, unless a newer view
            // has taken it over.
            if let Some(instance) = link.instance.upgrade() {
                let _host = instance.enter();
                destroy_editor(&instance, &link);
            }
            // SAFETY: as above.
            unsafe { set_link(view, None) };
        }
    });
    // SAFETY: NSView's own dealloc, last.
    unsafe {
        let _: () = msg_send![super(&*this, NSView::class()), dealloc];
    }
}

/// Destroys the editor if `link`'s view holds it. `[main-thread]`
fn destroy_editor(instance: &Instance, link: &Arc<ViewLink>) {
    if !link.live.swap(false, Ordering::AcqRel) {
        return;
    }
    let mut current = instance.view.lock();
    if !current
        .as_ref()
        .is_some_and(|known| Arc::ptr_eq(known, link))
    {
        log::info!("au: ignoring a stale editor view's teardown");
        return;
    }
    *current = None;
    drop(current);
    link.view.store(std::ptr::null_mut(), Ordering::Release);
    editor::destroy_if_open(&instance.editor_open, instance.engine.caps.gui.as_ref());
}

/// The unit closes: an open editor is destroyed, on the main thread when that takes the
/// close up in time ([`editor::close_with_unit`]).
pub(crate) fn close_editor(instance: &Arc<Instance>) {
    if instance.editor_open.load(Ordering::Acquire) {
        editor::close_with_unit("au", instance, close_editor_now);
    }
}

fn close_editor_now(instance: &Instance) {
    let _host = instance.enter();
    let link = instance.view.lock().clone();
    match link {
        Some(link) => destroy_editor(instance, &link),
        None => editor::destroy_if_open(&instance.editor_open, instance.engine.caps.gui.as_ref()),
    }
}

/// The plugin asks for a new editor size: at once on the main thread (the view's
/// `setFrame:` hands the size back to the plugin before this returns, which Logic relies
/// on), else from the next tick.
pub(crate) fn request_resize(instance: &Instance, size: GuiSize) -> PluginResult<()> {
    editor::request_resize(
        &instance.engine.requests.resize,
        &instance.editor_open,
        size,
        |size| resize_now(instance, size),
    )
}

/// Sets the open view's frame, at origin (0, 0) as Logic places it. `[main-thread]`
pub(crate) fn resize_now(instance: &Instance, size: GuiSize) -> bool {
    let Some(link) = instance.view.lock().clone() else {
        return false;
    };
    let view = link.view.load(Ordering::Acquire);
    if view.is_null() {
        return false;
    }
    let frame = NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(f64::from(size.width), f64::from(size.height)),
    );
    // SAFETY: the live view the link names, on the main thread.
    unsafe {
        let _: () = msg_send![&*view, setFrame: frame];
    }
    true
}

#[cfg(test)]
mod tests {
    use objc2::runtime::AnyClass;

    #[test]
    fn appkit_is_there_for_the_view_classes() {
        assert!(super::load_appkit());
        assert!(AnyClass::get(c"NSView").is_some());
    }
}
