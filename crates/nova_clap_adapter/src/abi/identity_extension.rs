use std::ffi::{CStr, c_char, c_void};

use clap_sys::plugin::clap_plugin;

use super::PluginInstanceState;
use super::ffi::ffi_bool;
use crate::clap_wrapper_h::AuHostIdentifier;

pub(super) static AU_HOST_IDENTIFIER_EXTENSION: AuHostIdentifier = AuHostIdentifier {
    set: set_identifier,
};

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringGetLength(string: *const c_void) -> isize;
    fn CFStringGetMaximumSizeForEncoding(length: isize, encoding: u32) -> isize;
    fn CFStringGetCString(
        string: *const c_void,
        buffer: *mut c_char,
        size: isize,
        encoding: u32,
    ) -> bool;
}

unsafe extern "C" fn set_identifier(plugin: *const clap_plugin, string: *const c_void) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(instance) = (unsafe { PluginInstanceState::from_plugin(plugin) }) else {
            log::warn!("au_host_identifier.set: missing plugin instance");
            return false;
        };
        let identifier = if string.is_null() {
            None
        } else {
            const UTF8: u32 = 0x0800_0100;
            // SAFETY: the wrapper lends a live CFString for the call (checked non-null).
            let length = unsafe { CFStringGetLength(string) };
            // SAFETY: a pure computation on two integers.
            let maximum = unsafe { CFStringGetMaximumSizeForEncoding(length, UTF8) };
            let Some(capacity) = maximum.checked_add(1).filter(|size| *size > 0) else {
                return false;
            };
            let mut buffer = vec![0_u8; capacity as usize];
            // SAFETY: the same live CFString, and `buffer` is writable for `capacity` bytes.
            if !unsafe { CFStringGetCString(string, buffer.as_mut_ptr().cast(), capacity, UTF8) } {
                return false;
            }
            let Ok(identifier) = CStr::from_bytes_until_nul(&buffer) else {
                return false;
            };
            let Ok(identifier) = identifier.to_str() else {
                return false;
            };
            Some(identifier.to_owned())
        };
        instance.au_host_identifier.set(identifier);
        true
    })
}
