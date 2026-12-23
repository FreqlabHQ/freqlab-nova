//! What the fixture plugins share: a CLAP entry whose factory offers one plugin, and
//! callbacks that accept everything for the parts of a plugin a fixture has no use for.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "fixture helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests)"
)]

use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::OnceLock;

use clap_sys::entry::clap_plugin_entry;
use clap_sys::factory::plugin_factory::{CLAP_PLUGIN_FACTORY_ID, clap_plugin_factory};
use clap_sys::host::clap_host;
use clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use clap_sys::process::{CLAP_PROCESS_CONTINUE, clap_process, clap_process_status};
use clap_sys::version::CLAP_VERSION;
use nova_clap_host::ClapTestHost;

/// Lets the descriptor and plugin structs (raw pointers to 'static data) be statics.
pub(crate) struct Static<T>(pub(crate) T);
// SAFETY: only ever read, and every pointer inside points at 'static immutable data.
unsafe impl<T> Sync for Static<T> {}

static FEATURES: Static<[*const c_char; 2]> = Static([c"audio-effect".as_ptr(), ptr::null()]);

/// An audio effect's descriptor with `id` and `name`, and nothing else filled in.
pub(crate) const fn descriptor(id: &'static CStr, name: &'static CStr) -> clap_plugin_descriptor {
    clap_plugin_descriptor {
        clap_version: CLAP_VERSION,
        id: id.as_ptr(),
        name: name.as_ptr(),
        vendor: c"".as_ptr(),
        url: c"".as_ptr(),
        manual_url: c"".as_ptr(),
        support_url: c"".as_ptr(),
        version: c"1".as_ptr(),
        description: c"".as_ptr(),
        features: &FEATURES.0 as *const [*const c_char; 2] as *const *const c_char,
    }
}

/// A plugin that accepts every call and does nothing: the callbacks a fixture doesn't set
/// itself (`clap_plugin { init: Some(init), ..common::ACCEPTING }`). Its `desc` must be set.
pub(crate) const ACCEPTING: clap_plugin = clap_plugin {
    desc: ptr::null(),
    plugin_data: ptr::null_mut(),
    init: Some(init),
    destroy: Some(destroy),
    activate: Some(activate),
    deactivate: Some(deactivate),
    start_processing: Some(start_processing),
    stop_processing: Some(stop_processing),
    reset: Some(reset),
    process: Some(process),
    get_extension: Some(get_extension),
    on_main_thread: Some(on_main_thread),
};

unsafe extern "C" fn init(_plugin: *const clap_plugin) -> bool {
    true
}

unsafe extern "C" fn destroy(_plugin: *const clap_plugin) {}

unsafe extern "C" fn activate(
    _plugin: *const clap_plugin,
    _rate: f64,
    _min: u32,
    _max: u32,
) -> bool {
    true
}

unsafe extern "C" fn deactivate(_plugin: *const clap_plugin) {}

unsafe extern "C" fn start_processing(_plugin: *const clap_plugin) -> bool {
    true
}

unsafe extern "C" fn stop_processing(_plugin: *const clap_plugin) {}

unsafe extern "C" fn reset(_plugin: *const clap_plugin) {}

unsafe extern "C" fn process(
    _plugin: *const clap_plugin,
    _process: *const clap_process,
) -> clap_process_status {
    CLAP_PROCESS_CONTINUE
}

unsafe extern "C" fn get_extension(
    _plugin: *const clap_plugin,
    _id: *const c_char,
) -> *const c_void {
    ptr::null()
}

unsafe extern "C" fn on_main_thread(_plugin: *const clap_plugin) {}

/// The test binary's one plugin, and what to tell it of the host that creates it.
struct Fixture {
    plugin: &'static clap_plugin,
    created: fn(*const clap_host),
}

static FIXTURE: OnceLock<Fixture> = OnceLock::new();

fn fixture() -> &'static Fixture {
    FIXTURE.get().expect("common::host sets the fixture first")
}

static FACTORY: clap_plugin_factory = clap_plugin_factory {
    get_plugin_count: Some(plugin_count),
    get_plugin_descriptor: Some(plugin_descriptor),
    create_plugin: Some(create_plugin),
};

static ENTRY: clap_plugin_entry = clap_plugin_entry {
    clap_version: CLAP_VERSION,
    init: Some(entry_init),
    deinit: Some(entry_deinit),
    get_factory: Some(get_factory),
};

unsafe extern "C" fn entry_init(_path: *const c_char) -> bool {
    true
}

unsafe extern "C" fn entry_deinit() {}

unsafe extern "C" fn get_factory(id: *const c_char) -> *const c_void {
    // SAFETY: the host passes a NUL-terminated factory ID.
    if unsafe { CStr::from_ptr(id) } == CLAP_PLUGIN_FACTORY_ID {
        &FACTORY as *const clap_plugin_factory as *const c_void
    } else {
        ptr::null()
    }
}

unsafe extern "C" fn plugin_count(_factory: *const clap_plugin_factory) -> u32 {
    1
}

unsafe extern "C" fn plugin_descriptor(
    _factory: *const clap_plugin_factory,
    index: u32,
) -> *const clap_plugin_descriptor {
    if index == 0 {
        fixture().plugin.desc
    } else {
        ptr::null()
    }
}

unsafe extern "C" fn create_plugin(
    _factory: *const clap_plugin_factory,
    host: *const clap_host,
    id: *const c_char,
) -> *const clap_plugin {
    let fixture = fixture();
    // SAFETY: the host passes a NUL-terminated plugin ID; the descriptor is 'static.
    if unsafe { CStr::from_ptr(id) != CStr::from_ptr((*fixture.plugin.desc).id) } {
        return ptr::null();
    }
    (fixture.created)(host);
    fixture.plugin
}

/// A test host for `plugin`, the one plugin of this test binary, through the shared entry;
/// `created` is given the host's `clap_host` as the plugin is created.
///
/// # Panics
///
/// When an earlier call named another plugin.
pub(crate) fn host(plugin: &'static clap_plugin, created: fn(*const clap_host)) -> ClapTestHost {
    let fixture = FIXTURE.get_or_init(|| Fixture { plugin, created });
    assert!(
        ptr::eq(fixture.plugin, plugin),
        "one plugin per test binary"
    );
    // SAFETY: the descriptor is 'static, with a NUL-terminated ID.
    let id = unsafe { CStr::from_ptr((*plugin.desc).id) };
    // SAFETY: ENTRY is a valid 'static clap_plugin_entry.
    unsafe {
        ClapTestHost::new(
            &ENTRY as *const clap_plugin_entry as usize,
            id.to_str().unwrap(),
        )
    }
}
