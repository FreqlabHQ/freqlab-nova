//! A tiny CLAP plugin for the host extensions Nova's own plugins don't offer: a context
//! menu of its own (the host reads it through the plugin's context-menu extension), test
//! hooks that read the host's own menu items and perform one (the host's context-menu
//! extension, as a plugin building its own menu uses it) and file-descriptor callbacks
//! (posix-fd-support). No audio ports; it processes nothing.
//! Compiled by the tests with plain rustc, so it declares the CLAP structs it needs.

#![allow(
    non_upper_case_globals,
    non_camel_case_types,
    dead_code,
    reason = "the CLAP structs keep their C names, and the plugin fills in only the fields it uses"
)]

use std::ffi::{CStr, c_char, c_void};
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

#[repr(C)]
pub struct clap_version {
    major: u32,
    minor: u32,
    revision: u32,
}

const VERSION: clap_version = clap_version {
    major: 1,
    minor: 2,
    revision: 2,
};

#[repr(C)]
pub struct clap_host {
    clap_version: clap_version,
    host_data: *mut c_void,
    name: *const c_char,
    vendor: *const c_char,
    url: *const c_char,
    version: *const c_char,
    get_extension: Option<unsafe extern "C" fn(*const clap_host, *const c_char) -> *const c_void>,
    request_restart: Option<unsafe extern "C" fn(*const clap_host)>,
    request_process: Option<unsafe extern "C" fn(*const clap_host)>,
    request_callback: Option<unsafe extern "C" fn(*const clap_host)>,
}

#[repr(C)]
pub struct clap_plugin_descriptor {
    clap_version: clap_version,
    id: *const c_char,
    name: *const c_char,
    vendor: *const c_char,
    url: *const c_char,
    manual_url: *const c_char,
    support_url: *const c_char,
    version: *const c_char,
    description: *const c_char,
    features: *const *const c_char,
}

unsafe impl Sync for clap_plugin_descriptor {}

#[repr(C)]
pub struct clap_plugin {
    desc: *const clap_plugin_descriptor,
    plugin_data: *mut c_void,
    init: unsafe extern "C" fn(*const clap_plugin) -> bool,
    destroy: unsafe extern "C" fn(*const clap_plugin),
    activate: unsafe extern "C" fn(*const clap_plugin, f64, u32, u32) -> bool,
    deactivate: unsafe extern "C" fn(*const clap_plugin),
    start_processing: unsafe extern "C" fn(*const clap_plugin) -> bool,
    stop_processing: unsafe extern "C" fn(*const clap_plugin),
    reset: unsafe extern "C" fn(*const clap_plugin),
    process: unsafe extern "C" fn(*const clap_plugin, *const c_void) -> i32,
    get_extension: unsafe extern "C" fn(*const clap_plugin, *const c_char) -> *const c_void,
    on_main_thread: unsafe extern "C" fn(*const clap_plugin),
}

unsafe impl Sync for clap_plugin {}

#[repr(C)]
pub struct clap_plugin_factory {
    get_plugin_count: unsafe extern "C" fn(*const clap_plugin_factory) -> u32,
    get_plugin_descriptor:
        unsafe extern "C" fn(*const clap_plugin_factory, u32) -> *const clap_plugin_descriptor,
    create_plugin: unsafe extern "C" fn(
        *const clap_plugin_factory,
        *const clap_host,
        *const c_char,
    ) -> *const clap_plugin,
}

#[repr(C)]
pub struct clap_plugin_entry {
    clap_version: clap_version,
    init: unsafe extern "C" fn(*const c_char) -> bool,
    deinit: unsafe extern "C" fn(),
    get_factory: unsafe extern "C" fn(*const c_char) -> *const c_void,
}

#[repr(C)]
pub struct clap_context_menu_target {
    kind: u32,
    id: u32,
}

#[repr(C)]
pub struct clap_context_menu_builder {
    ctx: *mut c_void,
    add_item: unsafe extern "C" fn(*const clap_context_menu_builder, u32, *const c_void) -> bool,
    supports: unsafe extern "C" fn(*const clap_context_menu_builder, u32) -> bool,
}

#[repr(C)]
pub struct clap_context_menu_entry {
    label: *const c_char,
    is_enabled: bool,
    action_id: u32,
}

#[repr(C)]
pub struct clap_context_menu_check_entry {
    label: *const c_char,
    is_enabled: bool,
    is_checked: bool,
    action_id: u32,
}

#[repr(C)]
pub struct clap_context_menu_item_title {
    title: *const c_char,
    is_enabled: bool,
}

#[repr(C)]
pub struct clap_context_menu_submenu {
    label: *const c_char,
    is_enabled: bool,
}

#[repr(C)]
pub struct clap_plugin_context_menu {
    populate: unsafe extern "C" fn(
        *const clap_plugin,
        *const clap_context_menu_target,
        *const clap_context_menu_builder,
    ) -> bool,
    perform: unsafe extern "C" fn(*const clap_plugin, *const clap_context_menu_target, u32) -> bool,
}

#[repr(C)]
pub struct clap_plugin_posix_fd_support {
    on_fd: unsafe extern "C" fn(*const clap_plugin, i32, u32),
}

#[repr(C)]
pub struct clap_host_posix_fd_support {
    register_fd: unsafe extern "C" fn(*const clap_host, i32, u32) -> bool,
    modify_fd: unsafe extern "C" fn(*const clap_host, i32, u32) -> bool,
    unregister_fd: unsafe extern "C" fn(*const clap_host, i32) -> bool,
}

#[repr(C)]
pub struct clap_host_context_menu {
    populate: unsafe extern "C" fn(
        *const clap_host,
        *const clap_context_menu_target,
        *const clap_context_menu_builder,
    ) -> bool,
    perform: unsafe extern "C" fn(*const clap_host, *const clap_context_menu_target, u32) -> bool,
    can_popup: unsafe extern "C" fn(*const clap_host) -> bool,
    popup: unsafe extern "C" fn(*const clap_host, *const clap_context_menu_target, i32, f64, f64) -> bool,
}

static HOST: AtomicPtr<clap_host> = AtomicPtr::new(std::ptr::null_mut());
/// The host's menu items as the fixture's builder received them, one line each.
static HOST_ITEMS: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
static FD_EVENTS: AtomicU32 = AtomicU32::new(0);
static LAST_FD_FLAGS: AtomicU32 = AtomicU32::new(0);
static LAST_ACTION: AtomicU32 = AtomicU32::new(0);

const FEATURES: [*const c_char; 2] = [c"utility".as_ptr(), std::ptr::null()];

struct Features([*const c_char; 2]);
unsafe impl Sync for Features {}
static FEATURE_LIST: Features = Features(FEATURES);

static DESCRIPTOR: clap_plugin_descriptor = clap_plugin_descriptor {
    clap_version: VERSION,
    id: c"com.nova.test.menu".as_ptr(),
    name: c"Menu Fixture".as_ptr(),
    vendor: c"Nova Tests".as_ptr(),
    url: c"".as_ptr(),
    manual_url: c"".as_ptr(),
    support_url: c"".as_ptr(),
    version: c"1.0".as_ptr(),
    description: c"Context menu and fd callbacks".as_ptr(),
    features: FEATURE_LIST.0.as_ptr(),
};

unsafe extern "C" fn yes(_: *const clap_plugin) -> bool {
    true
}
unsafe extern "C" fn nothing(_: *const clap_plugin) {}
unsafe extern "C" fn destroy(plugin: *const clap_plugin) {
    drop(unsafe { Box::from_raw(plugin as *mut clap_plugin) });
}
unsafe extern "C" fn activate(_: *const clap_plugin, _: f64, _: u32, _: u32) -> bool {
    true
}
unsafe extern "C" fn process(_: *const clap_plugin, _: *const c_void) -> i32 {
    1 // CLAP_PROCESS_CONTINUE
}

unsafe extern "C" fn add(builder: *const clap_context_menu_builder, kind: u32, data: *const c_void) -> bool {
    unsafe { ((*builder).add_item)(builder, kind, data) }
}

unsafe extern "C" fn populate(
    _: *const clap_plugin,
    target: *const clap_context_menu_target,
    builder: *const clap_context_menu_builder,
) -> bool {
    let target = unsafe { &*target };
    let title = clap_context_menu_item_title {
        title: if target.kind == 1 { c"Parameter".as_ptr() } else { c"Fixture".as_ptr() },
        is_enabled: true,
    };
    let reset = clap_context_menu_entry {
        label: c"Reset".as_ptr(),
        is_enabled: true,
        action_id: 1,
    };
    let lock = clap_context_menu_check_entry {
        label: c"Lock".as_ptr(),
        is_enabled: true,
        is_checked: true,
        action_id: 2,
    };
    let more = clap_context_menu_submenu {
        label: c"More".as_ptr(),
        is_enabled: true,
    };
    let about = clap_context_menu_entry {
        label: c"About".as_ptr(),
        is_enabled: false,
        action_id: 3,
    };
    unsafe {
        add(builder, 5, &title as *const _ as *const c_void)
            && add(builder, 0, &reset as *const _ as *const c_void)
            && add(builder, 1, &lock as *const _ as *const c_void)
            && add(builder, 2, std::ptr::null())
            && add(builder, 3, &more as *const _ as *const c_void)
            && add(builder, 0, &about as *const _ as *const c_void)
            && add(builder, 4, std::ptr::null())
    }
}

unsafe extern "C" fn perform(_: *const clap_plugin, _: *const clap_context_menu_target, action: u32) -> bool {
    LAST_ACTION.store(action, Ordering::SeqCst);
    (1..=3).contains(&action)
}

static CONTEXT_MENU: clap_plugin_context_menu = clap_plugin_context_menu { populate, perform };

unsafe extern "C" fn on_fd(_: *const clap_plugin, _fd: i32, flags: u32) {
    FD_EVENTS.fetch_add(1, Ordering::SeqCst);
    LAST_FD_FLAGS.store(flags, Ordering::SeqCst);
}

static POSIX_FD: clap_plugin_posix_fd_support = clap_plugin_posix_fd_support { on_fd };

unsafe extern "C" fn get_extension(_: *const clap_plugin, id: *const c_char) -> *const c_void {
    let id = unsafe { CStr::from_ptr(id) };
    if id == c"clap.context-menu/1" || id == c"clap.context-menu.draft/0" {
        &CONTEXT_MENU as *const _ as *const c_void
    } else if id == c"clap.posix-fd-support" {
        &POSIX_FD as *const _ as *const c_void
    } else {
        std::ptr::null()
    }
}

unsafe extern "C" fn count(_: *const clap_plugin_factory) -> u32 {
    1
}

unsafe extern "C" fn descriptor(_: *const clap_plugin_factory, index: u32) -> *const clap_plugin_descriptor {
    if index == 0 { &DESCRIPTOR } else { std::ptr::null() }
}

unsafe extern "C" fn create(
    _: *const clap_plugin_factory,
    host: *const clap_host,
    id: *const c_char,
) -> *const clap_plugin {
    if unsafe { CStr::from_ptr(id) } != c"com.nova.test.menu" {
        return std::ptr::null();
    }
    HOST.store(host as *mut clap_host, Ordering::SeqCst);
    Box::into_raw(Box::new(clap_plugin {
        desc: &DESCRIPTOR,
        plugin_data: std::ptr::null_mut(),
        init: yes,
        destroy,
        activate,
        deactivate: nothing,
        start_processing: yes,
        stop_processing: nothing,
        reset: nothing,
        process,
        get_extension,
        on_main_thread: nothing,
    }))
}

static FACTORY: clap_plugin_factory = clap_plugin_factory {
    get_plugin_count: count,
    get_plugin_descriptor: descriptor,
    create_plugin: create,
};

unsafe extern "C" fn entry_init(_: *const c_char) -> bool {
    true
}
unsafe extern "C" fn entry_deinit() {}
unsafe extern "C" fn get_factory(id: *const c_char) -> *const c_void {
    if unsafe { CStr::from_ptr(id) } == c"clap.plugin-factory" {
        &FACTORY as *const _ as *const c_void
    } else {
        std::ptr::null()
    }
}

#[no_mangle]
pub static clap_entry: clap_plugin_entry = clap_plugin_entry {
    clap_version: VERSION,
    init: entry_init,
    deinit: entry_deinit,
    get_factory,
};

/// Test hook: asks the host to watch `fd` (read, error) through posix-fd-support.
#[no_mangle]
pub extern "C" fn nova_fixture_register_fd(fd: i32) -> bool {
    let host = HOST.load(Ordering::SeqCst);
    if host.is_null() {
        return false;
    }
    let extension = unsafe { ((*host).get_extension.unwrap())(host, c"clap.posix-fd-support".as_ptr()) }
        as *const clap_host_posix_fd_support;
    match unsafe { extension.as_ref() } {
        Some(support) => unsafe { (support.register_fd)(host, fd, 1 | 4) },
        None => false,
    }
}

/// Test hook: stops watching `fd`.
#[no_mangle]
pub extern "C" fn nova_fixture_unregister_fd(fd: i32) -> bool {
    let host = HOST.load(Ordering::SeqCst);
    let extension = unsafe { ((*host).get_extension.unwrap())(host, c"clap.posix-fd-support".as_ptr()) }
        as *const clap_host_posix_fd_support;
    unsafe { extension.as_ref() }.is_some_and(|support| unsafe { (support.unregister_fd)(host, fd) })
}

/// Test hook: `on_fd` calls so far, and the flags of the last.
#[no_mangle]
pub extern "C" fn nova_fixture_fd_events() -> u64 {
    (u64::from(FD_EVENTS.load(Ordering::SeqCst)) << 32) | u64::from(LAST_FD_FLAGS.load(Ordering::SeqCst))
}

/// Test hook: the last context-menu action performed.
#[no_mangle]
pub extern "C" fn nova_fixture_last_action() -> u32 {
    LAST_ACTION.load(Ordering::SeqCst)
}

fn host_menu() -> Option<(*const clap_host, &'static clap_host_context_menu)> {
    let host = HOST.load(Ordering::SeqCst);
    if host.is_null() {
        return None;
    }
    let extension = unsafe { ((*host).get_extension.unwrap())(host, c"clap.context-menu/1".as_ptr()) }
        as *const clap_host_context_menu;
    unsafe { extension.as_ref() }.map(|menu| (host as *const clap_host, menu))
}

unsafe fn label(text: *const c_char) -> String {
    if text.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned()
    }
}

unsafe extern "C" fn record_item(_builder: *const clap_context_menu_builder, kind: u32, data: *const c_void) -> bool {
    let line = unsafe {
        match kind {
            0 => {
                let entry = &*(data as *const clap_context_menu_entry);
                format!("entry {} {} {}", label(entry.label), entry.is_enabled, entry.action_id)
            }
            1 => {
                let entry = &*(data as *const clap_context_menu_check_entry);
                format!("check {} {} {}", label(entry.label), entry.is_checked, entry.action_id)
            }
            2 => "separator".to_string(),
            3 => format!("begin {}", label((*(data as *const clap_context_menu_submenu)).label)),
            4 => "end".to_string(),
            5 => format!("title {}", label((*(data as *const clap_context_menu_item_title)).title)),
            _ => return false,
        }
    };
    let mut items = HOST_ITEMS.lock().unwrap();
    items.push_str(&line);
    items.push('\n');
    true
}

unsafe extern "C" fn supports_all(_builder: *const clap_context_menu_builder, kind: u32) -> bool {
    kind <= 5
}

/// Test hook: asks the host for its menu items for parameter `param` (as a plugin building
/// its own menu does) and writes them, one line each, into `out`. Returns the bytes
/// written, or -1 without the host extension.
#[no_mangle]
pub extern "C" fn nova_fixture_host_menu(param: u32, out: *mut u8, capacity: usize) -> isize {
    let Some((host, menu)) = host_menu() else {
        return -1;
    };
    HOST_ITEMS.lock().unwrap().clear();
    let builder = clap_context_menu_builder {
        ctx: std::ptr::null_mut(),
        add_item: record_item,
        supports: supports_all,
    };
    let target = clap_context_menu_target { kind: 1, id: param };
    if !unsafe { (menu.populate)(host, &target, &builder) } {
        return -1;
    }
    let items = HOST_ITEMS.lock().unwrap();
    let length = items.len().min(capacity);
    unsafe { std::ptr::copy_nonoverlapping(items.as_ptr(), out, length) };
    length as isize
}

/// Test hook: asks the host to perform one of its items for parameter `param`.
#[no_mangle]
pub extern "C" fn nova_fixture_host_perform(param: u32, action: u32) -> bool {
    let Some((host, menu)) = host_menu() else {
        return false;
    };
    let target = clap_context_menu_target { kind: 1, id: param };
    unsafe { (menu.perform)(host, &target, action) }
}
