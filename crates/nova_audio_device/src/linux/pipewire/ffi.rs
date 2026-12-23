//! The hand-written part of PipeWire's ABI: the exported functions, the method and event
//! tables called through each proxy's `spa_interface`, and the structs they pass, with
//! their sizes and offsets checked against the headers at compile time.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::NonNull;

use nova_format_runtime::system_library;

use crate::linux::c_string;

macro_rules! opaque {
    ($($name:ident),*) => {$(
        #[repr(C)]
        pub(super) struct $name {
            _opaque: [u8; 0],
        }
    )*};
}

opaque!(
    ThreadLoop, Loop, Context, Core, Registry, Properties, Proxy, Filter
);

/// `struct spa_dict_item`.
#[repr(C)]
pub(super) struct DictItem {
    key: *const c_char,
    value: *const c_char,
}

/// `struct spa_dict`.
#[repr(C)]
pub(super) struct Dict {
    flags: u32,
    n_items: u32,
    items: *const DictItem,
}

/// `struct spa_callbacks`.
#[repr(C)]
pub(super) struct Callbacks {
    funcs: *const c_void,
    data: *mut c_void,
}

/// `struct spa_interface`: the head of every proxy (core, registry, metadata), through
/// which its methods are called.
#[repr(C)]
struct Interface {
    type_: *const c_char,
    version: u32,
    cb: Callbacks,
}

/// `struct spa_hook`: a listener's place in an object's list. Zeroed, then filled in by
/// `add_listener`; it must stay put until the object is destroyed.
#[repr(C)]
pub(super) struct Hook {
    link: [*mut c_void; 2],
    cb: Callbacks,
    removed: Option<unsafe extern "C" fn(*mut Hook)>,
    priv_: *mut c_void,
}

/// A [`Hook`] on the heap for an object's `add_listener`. PipeWire writes it while it is
/// on the object's list (when it is added, and when its neighbours come and go), so this
/// side holds only a raw pointer to it, never a reference or a `Box`, whose claims those
/// writes would break. Drop it after the object is destroyed.
pub(super) struct OwnedHook(NonNull<Hook>);

impl OwnedHook {
    pub(super) fn new() -> Self {
        let hook = Box::new(Hook {
            link: [std::ptr::null_mut(); 2],
            cb: Callbacks {
                funcs: std::ptr::null(),
                data: std::ptr::null_mut(),
            },
            removed: None,
            priv_: std::ptr::null_mut(),
        });
        Self(NonNull::from(Box::leak(hook)))
    }

    /// The hook's address, for `add_listener` to fill in.
    pub(super) fn as_ptr(&self) -> *mut Hook {
        self.0.as_ptr()
    }
}

impl Drop for OwnedHook {
    fn drop(&mut self) {
        // SAFETY: the `Box` `new` leaked, freed once. Its object was destroyed first, so
        // PipeWire no longer reaches it.
        drop(unsafe { Box::from_raw(self.0.as_ptr()) });
    }
}

type Unused = Option<unsafe extern "C" fn()>;

/// `struct pw_core_info`.
#[repr(C)]
pub(super) struct CoreInfo {
    id: u32,
    cookie: u32,
    pub(super) user_name: *const c_char,
    host_name: *const c_char,
    version: *const c_char,
    name: *const c_char,
    change_mask: u64,
    pub(super) props: *const Dict,
}

/// `struct pw_core_events`, version 0.
#[repr(C)]
pub(super) struct CoreEvents {
    pub(super) version: u32,
    pub(super) info: Option<unsafe extern "C" fn(*mut c_void, *const CoreInfo)>,
    pub(super) done: Option<unsafe extern "C" fn(*mut c_void, u32, c_int)>,
    pub(super) ping: Unused,
    pub(super) error: Option<unsafe extern "C" fn(*mut c_void, u32, c_int, c_int, *const c_char)>,
    pub(super) remove_id: Unused,
    pub(super) bound_id: Unused,
    pub(super) add_mem: Unused,
    pub(super) remove_mem: Unused,
}

/// `struct pw_core_methods`, version 0.
#[repr(C)]
pub(super) struct CoreMethods {
    version: u32,
    pub(super) add_listener:
        unsafe extern "C" fn(*mut c_void, *mut Hook, *const CoreEvents, *mut c_void) -> c_int,
    hello: Unused,
    pub(super) sync: unsafe extern "C" fn(*mut c_void, u32, c_int) -> c_int,
    pong: Unused,
    error: Unused,
    pub(super) get_registry: unsafe extern "C" fn(*mut c_void, u32, usize) -> *mut Registry,
    pub(super) create_object: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        *const c_char,
        u32,
        *const Dict,
        usize,
    ) -> *mut Proxy,
    destroy: Unused,
}

/// `struct pw_registry_events`, version 0.
#[repr(C)]
pub(super) struct RegistryEvents {
    pub(super) version: u32,
    pub(super) global:
        Option<unsafe extern "C" fn(*mut c_void, u32, u32, *const c_char, u32, *const Dict)>,
    pub(super) global_remove: Option<unsafe extern "C" fn(*mut c_void, u32)>,
}

/// `struct pw_registry_methods`, version 0.
#[repr(C)]
pub(super) struct RegistryMethods {
    version: u32,
    pub(super) add_listener:
        unsafe extern "C" fn(*mut c_void, *mut Hook, *const RegistryEvents, *mut c_void) -> c_int,
    pub(super) bind:
        unsafe extern "C" fn(*mut c_void, u32, *const c_char, u32, usize) -> *mut Proxy,
    destroy: Unused,
}

/// `struct pw_metadata_events`, version 0.
#[repr(C)]
pub(super) struct MetadataEvents {
    pub(super) version: u32,
    pub(super) property: Option<
        unsafe extern "C" fn(
            *mut c_void,
            u32,
            *const c_char,
            *const c_char,
            *const c_char,
        ) -> c_int,
    >,
}

/// `struct pw_metadata_methods`, version 0.
#[repr(C)]
pub(super) struct MetadataMethods {
    version: u32,
    pub(super) add_listener:
        unsafe extern "C" fn(*mut c_void, *mut Hook, *const MetadataEvents, *mut c_void) -> c_int,
    set_property: Unused,
    clear: Unused,
}

/// `struct pw_filter_events`, version 1.
#[repr(C)]
pub(super) struct FilterEvents {
    pub(super) version: u32,
    pub(super) destroy: Unused,
    pub(super) state_changed:
        Option<unsafe extern "C" fn(*mut c_void, c_int, c_int, *const c_char)>,
    pub(super) io_changed: Unused,
    pub(super) param_changed: Unused,
    pub(super) add_buffer: Unused,
    pub(super) remove_buffer: Unused,
    pub(super) process: Option<unsafe extern "C" fn(*mut c_void, *const IoClock)>,
    pub(super) drained: Unused,
    pub(super) command: Unused,
}

/// The head of `struct spa_io_clock`, which starts `struct spa_io_position`: the fields
/// read in the process callback.
#[repr(C)]
pub(super) struct IoClock {
    flags: u32,
    id: u32,
    name: [c_char; 64],
    /// The cycle's start, on `CLOCK_MONOTONIC`.
    pub(super) nsec: u64,
    rate_num: u32,
    pub(super) rate_denom: u32,
    pub(super) position: u64,
    pub(super) duration: u64,
}

// The layouts above, as PipeWire 0.3 and 1.x headers define them on 64-bit Linux.
#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<Hook>() == 48);
    assert!(size_of::<Interface>() == 32);
    assert!(std::mem::offset_of!(Interface, cb) == 16);
    assert!(size_of::<Dict>() == 16 && size_of::<DictItem>() == 16);
    assert!(size_of::<CoreInfo>() == 56 && std::mem::offset_of!(CoreInfo, props) == 48);
    assert!(size_of::<CoreEvents>() == 72);
    assert!(std::mem::offset_of!(CoreEvents, done) == 16);
    assert!(std::mem::offset_of!(CoreEvents, error) == 32);
    assert!(size_of::<CoreMethods>() == 72);
    assert!(std::mem::offset_of!(CoreMethods, sync) == 24);
    assert!(std::mem::offset_of!(CoreMethods, get_registry) == 48);
    assert!(std::mem::offset_of!(CoreMethods, create_object) == 56);
    assert!(size_of::<RegistryEvents>() == 24);
    assert!(
        size_of::<RegistryMethods>() == 32 && std::mem::offset_of!(RegistryMethods, bind) == 16
    );
    assert!(size_of::<MetadataEvents>() == 16 && size_of::<MetadataMethods>() == 32);
    assert!(size_of::<FilterEvents>() == 80);
    assert!(std::mem::offset_of!(FilterEvents, state_changed) == 16);
    assert!(std::mem::offset_of!(FilterEvents, process) == 56);
    assert!(std::mem::offset_of!(IoClock, nsec) == 72);
    assert!(std::mem::offset_of!(IoClock, rate_num) == 80);
    assert!(std::mem::offset_of!(IoClock, position) == 88);
    assert!(std::mem::offset_of!(IoClock, duration) == 96);
};

system_library! {
    /// `libpipewire`'s exported functions. The core, registry and metadata methods are
    /// inline in its headers: they're called through each proxy's [`Interface`].
    pub(super) struct PipeWire = "libpipewire-0.3.so.0" {
        pw_init: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char),
        pw_thread_loop_new: unsafe extern "C" fn(*const c_char, *const Dict) -> *mut ThreadLoop,
        pw_thread_loop_destroy: unsafe extern "C" fn(*mut ThreadLoop),
        pw_thread_loop_start: unsafe extern "C" fn(*mut ThreadLoop) -> c_int,
        pw_thread_loop_stop: unsafe extern "C" fn(*mut ThreadLoop),
        pw_thread_loop_lock: unsafe extern "C" fn(*mut ThreadLoop),
        pw_thread_loop_unlock: unsafe extern "C" fn(*mut ThreadLoop),
        pw_thread_loop_get_loop: unsafe extern "C" fn(*mut ThreadLoop) -> *mut Loop,
        pw_context_new: unsafe extern "C" fn(*mut Loop, *mut Properties, usize) -> *mut Context,
        pw_context_destroy: unsafe extern "C" fn(*mut Context),
        pw_context_connect: unsafe extern "C" fn(*mut Context, *mut Properties, usize) -> *mut Core,
        pw_core_disconnect: unsafe extern "C" fn(*mut Core) -> c_int,
        pw_properties_new_dict: unsafe extern "C" fn(*const Dict) -> *mut Properties,
        pw_proxy_destroy: unsafe extern "C" fn(*mut Proxy),
        pw_proxy_get_id: unsafe extern "C" fn(*mut Proxy) -> u32,
        pw_filter_new: unsafe extern "C" fn(*mut Core, *const c_char, *mut Properties) -> *mut Filter,
        pw_filter_destroy: unsafe extern "C" fn(*mut Filter),
        pw_filter_add_listener: unsafe extern "C" fn(*mut Filter, *mut Hook, *const FilterEvents, *mut c_void),
        pw_filter_connect: unsafe extern "C" fn(*mut Filter, u32, *mut *const c_void, u32) -> c_int,
        pw_filter_get_node_id: unsafe extern "C" fn(*mut Filter) -> u32,
        pw_filter_add_port: unsafe extern "C" fn(*mut Filter, c_int, u32, usize, *mut Properties, *mut *const c_void, u32) -> *mut c_void,
        pw_filter_get_dsp_buffer: unsafe extern "C" fn(*mut c_void, u32) -> *mut c_void,
    }
}

pub(super) const ID_CORE: u32 = 0;
pub(super) const ID_INVALID: u32 = u32::MAX;
pub(super) const VERSION_REGISTRY: u32 = 3;
pub(super) const VERSION_METADATA: u32 = 3;
pub(super) const VERSION_LINK: u32 = 3;
pub(super) const DIRECTION_INPUT: c_int = 0;
pub(super) const DIRECTION_OUTPUT: c_int = 1;
pub(super) const FILTER_FLAG_RT_PROCESS: u32 = 1 << 2;
pub(super) const FILTER_PORT_FLAG_MAP_BUFFERS: u32 = 1 << 0;
pub(super) const FILTER_STATE_ERROR: c_int = -1;
pub(super) const TYPE_NODE: &CStr = c"PipeWire:Interface:Node";
pub(super) const TYPE_PORT: &CStr = c"PipeWire:Interface:Port";
pub(super) const TYPE_METADATA: &CStr = c"PipeWire:Interface:Metadata";
pub(super) const TYPE_LINK: &CStr = c"PipeWire:Interface:Link";

/// Calls `f` with a `spa_dict` of `pairs`.
pub(super) fn with_dict<R>(pairs: &[(&str, &str)], f: impl FnOnce(*const Dict) -> R) -> R {
    let strings: Vec<(CString, CString)> = pairs
        .iter()
        .map(|(key, value)| (c_string(key), c_string(value)))
        .collect();
    let items: Vec<DictItem> = strings
        .iter()
        .map(|(key, value)| DictItem {
            key: key.as_ptr(),
            value: value.as_ptr(),
        })
        .collect();
    let dict = Dict {
        flags: 0,
        n_items: items.len() as u32,
        items: items.as_ptr(),
    };
    f(&dict)
}

/// The value of `key` in `dict`.
///
/// # Safety
/// `dict` is null or a valid `spa_dict` for the call.
pub(super) unsafe fn lookup(dict: *const Dict, key: &str) -> Option<String> {
    // SAFETY: the caller's.
    let dict = unsafe { dict.as_ref()? };
    if dict.items.is_null() {
        return None;
    }
    // SAFETY: a valid dict has `n_items` items of NUL-terminated strings (values may be
    // null).
    unsafe {
        std::slice::from_raw_parts(dict.items, dict.n_items as usize)
            .iter()
            .find(|item| {
                !item.key.is_null() && CStr::from_ptr(item.key).to_bytes() == key.as_bytes()
            })
            .filter(|item| !item.value.is_null())
            .map(|item| CStr::from_ptr(item.value).to_string_lossy().into_owned())
    }
}

/// A string PipeWire passed in, or empty.
///
/// # Safety
/// `text` is null or NUL-terminated.
pub(super) unsafe fn text(text: *const c_char) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: the caller's.
    unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned()
}

/// The proxy's method table and the object to call it with.
///
/// # Safety
/// `object` is a live proxy whose interface's methods are an `M`.
pub(super) unsafe fn methods<'a, M>(object: *mut c_void) -> (&'a M, *mut c_void) {
    // SAFETY: the caller's; a proxy starts with its `spa_interface`.
    unsafe {
        let interface = &*(object as *const Interface);
        (&*(interface.cb.funcs as *const M), interface.cb.data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dict_lookups_find_keys_and_skip_null_values() {
        with_dict(
            &[("node.name", "speakers"), ("media.class", "Audio/Sink")],
            |dict| {
                // SAFETY: the dict is valid inside `with_dict`.
                unsafe {
                    assert_eq!(lookup(dict, "media.class").as_deref(), Some("Audio/Sink"));
                    assert_eq!(lookup(dict, "node.nick"), None);
                    assert_eq!(lookup(std::ptr::null(), "node.name"), None);
                }
            },
        );
    }
}
