//! A plugin's own state beyond its control ports (the LV2 state interface): properties it
//! stores by key when saved and asks back for when restored.
//!
//! Keys and types are kept as URIs (the numbers they map to last one session), values as
//! base64. Only plain, portable values are asked for, as a project needs.

use std::ffi::c_void;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};

use super::features::{map, unmap};
use super::ffi::{
    Descriptor, Feature, Handle, STATE_INTERFACE, STATE_POD_PORTABLE, StateInterface,
};

/// The most properties and bytes a state keeps (a plugin that stores more loses the rest).
const MAX_PROPERTIES: usize = 4096;
const MAX_BYTES: usize = 64 * 1024 * 1024;

/// One stored property.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Property {
    pub(crate) key: String,
    #[serde(rename = "type")]
    pub(crate) kind: String,
    pub(crate) flags: u32,
    /// The bytes, base64.
    pub(crate) value: String,
}

/// The plugin's state interface, if it has one.
fn interface(descriptor: &Descriptor) -> Option<&'static StateInterface> {
    let extension_data = descriptor.extension_data?;
    // SAFETY: the plugin's own function with a NUL-terminated URI; what it returns is static
    // data of the loaded library, of the type the URI names, or null.
    unsafe {
        extension_data(STATE_INTERFACE.as_ptr().cast())
            .cast::<StateInterface>()
            .as_ref()
    }
}

/// What `save` is given to store into.
#[derive(Default)]
struct Collector {
    properties: Vec<(u32, u32, u32, Vec<u8>)>,
    bytes: usize,
}

unsafe extern "C" fn store(
    handle: *mut c_void,
    key: u32,
    value: *const c_void,
    size: usize,
    value_type: u32,
    flags: u32,
) -> u32 {
    /// `LV2_STATE_ERR_NO_SPACE`, and `LV2_STATE_ERR_UNKNOWN` for a bad call.
    const NO_SPACE: u32 = 5;
    const UNKNOWN: u32 = 1;
    // SAFETY: the collector `save_properties` passed as the handle, alive for the call.
    let Some(collector) = (unsafe { handle.cast::<Collector>().as_mut() }) else {
        return UNKNOWN;
    };
    if value.is_null() && size > 0 {
        return UNKNOWN;
    }
    if collector.properties.len() >= MAX_PROPERTIES || collector.bytes + size > MAX_BYTES {
        return NO_SPACE;
    }
    let bytes = if size == 0 {
        Vec::new()
    } else {
        // SAFETY: `size` bytes the plugin keeps valid for the call.
        unsafe { std::slice::from_raw_parts(value.cast::<u8>(), size) }.to_vec()
    };
    collector.bytes += size;
    collector.properties.push((key, value_type, flags, bytes));
    0
}

/// The plugin's properties, or none when it has no state interface or the save fails.
pub(crate) fn save_properties(descriptor: &Descriptor, handle: Handle) -> Vec<Property> {
    let Some(save) = interface(descriptor).and_then(|interface| interface.save) else {
        return Vec::new();
    };
    let mut collector = Collector::default();
    let features: [*const Feature; 1] = [std::ptr::null()];
    // SAFETY: a live instance; the collector and the (empty) features outlive the call.
    // Saving may run beside the plugin's processing (LV2's state threading rules).
    let status = unsafe {
        save(
            handle,
            store,
            (&mut collector as *mut Collector).cast(),
            STATE_POD_PORTABLE,
            features.as_ptr(),
        )
    };
    if status != 0 {
        log::warn!(target: "nova_plugin_host::lv2", "the plugin's state didn't save ({status})");
        return Vec::new();
    }
    collector
        .properties
        .into_iter()
        .filter_map(|(key, kind, flags, bytes)| {
            Some(Property {
                key: unmap(key)?,
                kind: unmap(kind)?,
                flags,
                value: STANDARD.encode(bytes),
            })
        })
        .collect()
}

/// What `restore` asks: each property by its key's number now.
struct Table {
    entries: Vec<(u32, u32, u32, Vec<u8>)>,
}

unsafe extern "C" fn retrieve(
    handle: *mut c_void,
    key: u32,
    size: *mut usize,
    value_type: *mut u32,
    flags: *mut u32,
) -> *const c_void {
    // SAFETY: the table `restore_properties` passed as the handle, alive for the call.
    let Some(table) = (unsafe { handle.cast::<Table>().as_ref() }) else {
        return std::ptr::null();
    };
    let Some((_, kind, property_flags, bytes)) = table.entries.iter().find(|entry| entry.0 == key)
    else {
        return std::ptr::null();
    };
    // SAFETY: out-values the plugin passes (each may be null).
    unsafe {
        if !size.is_null() {
            *size = bytes.len();
        }
        if !value_type.is_null() {
            *value_type = *kind;
        }
        if !flags.is_null() {
            *flags = *property_flags;
        }
    }
    bytes.as_ptr().cast()
}

/// Gives the plugin its properties back. The caller keeps the plugin from processing
/// meanwhile (restoring is in LV2's instantiation threading class).
pub(crate) fn restore_properties(descriptor: &Descriptor, handle: Handle, properties: &[Property]) {
    let Some(restore) = interface(descriptor).and_then(|interface| interface.restore) else {
        return;
    };
    let table = Table {
        entries: properties
            .iter()
            .filter_map(|property| {
                Some((
                    map(&property.key),
                    map(&property.kind),
                    property.flags,
                    STANDARD.decode(&property.value).ok()?,
                ))
            })
            .collect(),
    };
    let features: [*const Feature; 1] = [std::ptr::null()];
    // SAFETY: a live instance not processing; the table and the features outlive the call.
    let status = unsafe {
        restore(
            handle,
            retrieve,
            (&table as *const Table).cast_mut().cast(),
            STATE_POD_PORTABLE,
            features.as_ptr(),
        )
    };
    if status != 0 {
        log::warn!(target: "nova_plugin_host::lv2", "the plugin's state didn't restore ({status})");
    }
}
