//! A plugin's own state beyond its control ports (the LV2 state interface): properties it
//! stores by key when saved and asks back for when restored.
//!
//! Keys and types are kept as URIs (the numbers they map to last one session), values as
//! base64, and a value that is itself a URI's number (`atom:URID`) as the URI's text.
//! Only plain, portable values are kept (no pointers, nothing tied to this machine), as a
//! project needs: a plugin storing anything else is told so, and a saved state claiming
//! otherwise has those values dropped. Files are named through the path features (see
//! `paths`), which make a plugin's paths portable to it.

use std::ffi::c_void;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};

use super::features::{map, unmap};
use super::ffi::{
    Descriptor, Feature, Handle, STATE_INTERFACE, STATE_POD_PORTABLE, StateInterface,
};

const ATOM_URID: &str = "http://lv2plug.in/ns/ext/atom#URID";
const ATOM_PATH: &str = "http://lv2plug.in/ns/ext/atom#Path";
/// The atom types whose values are text a plugin may take as a file's name.
const TEXT_TYPES: [&str; 4] = [
    ATOM_PATH,
    "http://lv2plug.in/ns/ext/atom#String",
    "http://lv2plug.in/ns/ext/atom#URI",
    "http://lv2plug.in/ns/ext/atom#Literal",
];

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
    /// `LV2_STATE_ERR_NO_SPACE`, `LV2_STATE_ERR_BAD_FLAGS`, and `LV2_STATE_ERR_UNKNOWN` for a
    /// bad call.
    const NO_SPACE: u32 = 5;
    const BAD_FLAGS: u32 = 3;
    const UNKNOWN: u32 = 1;
    // SAFETY: the collector `save_properties` passed as the handle, alive for the call.
    let Some(collector) = (unsafe { handle.cast::<Collector>().as_mut() }) else {
        return UNKNOWN;
    };
    if value.is_null() && size > 0 {
        return UNKNOWN;
    }
    if !plain(flags) {
        return BAD_FLAGS;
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
/// `features` is the null-terminated list it is given.
pub(crate) fn save_properties(
    descriptor: &Descriptor,
    handle: Handle,
    features: &[*const Feature],
) -> Vec<Property> {
    let Some(save) = interface(descriptor).and_then(|interface| interface.save) else {
        return Vec::new();
    };
    if !ends_in_null(features) {
        return Vec::new();
    }
    let mut collector = Collector::default();
    // SAFETY: a live instance; the collector and the features outlive the call.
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
    let urid = map(ATOM_URID);
    collector
        .properties
        .into_iter()
        .filter_map(|(key, kind, flags, bytes)| {
            let bytes = if kind == urid {
                let number = u32::from_ne_bytes(bytes.get(..4)?.try_into().ok()?);
                unmap(number)?.into_bytes()
            } else {
                bytes
            };
            Some(Property {
                key: unmap(key)?,
                kind: unmap(kind)?,
                flags,
                value: STANDARD.encode(bytes),
            })
        })
        .collect()
}

/// Whether a feature list ends as a plugin reads it to.
fn ends_in_null(features: &[*const Feature]) -> bool {
    features.last().is_some_and(|last| last.is_null())
}

/// Whether a value is plain data (`LV2_STATE_IS_POD`): bytes to copy, not pointers. One
/// that isn't portable (native byte order, say) is kept too, for this kind of machine.
fn plain(flags: u32) -> bool {
    flags & STATE_IS_POD != 0
}

/// Whether a value of atom type `kind` is text naming another machine or a device
/// ([`names_elsewhere`](super::paths::names_elsewhere)). Values of the plugin's own
/// formats (a chunk, an object) and numbers are its own to read.
fn names_elsewhere(kind: &str, bytes: &[u8]) -> bool {
    TEXT_TYPES.contains(&kind) && super::paths::names_elsewhere(bytes)
}

/// `LV2_STATE_IS_POD`.
const STATE_IS_POD: u32 = 1;

/// A value's bytes, 8-byte aligned (a plugin reads an integer or a double in place) with
/// at least one zeroed word after them, so even an empty value has a valid address.
struct Aligned {
    words: Vec<u64>,
    len: usize,
}

impl Aligned {
    fn new(bytes: &[u8]) -> Self {
        let mut words = vec![0_u64; bytes.len().div_ceil(8) + 1];
        // SAFETY: the words' own memory, at least `bytes.len()` bytes long.
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                words.as_mut_ptr().cast::<u8>(),
                bytes.len(),
            )
        };
        Self {
            words,
            len: bytes.len(),
        }
    }
}

/// What `restore` asks: each property by its key's number now.
struct Table {
    entries: Vec<(u32, u32, u32, Aligned)>,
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
    let Some((_, kind, property_flags, value)) = table.entries.iter().find(|entry| entry.0 == key)
    else {
        return std::ptr::null();
    };
    // SAFETY: out-values the plugin passes (each may be null).
    unsafe {
        if !size.is_null() {
            *size = value.len;
        }
        if !value_type.is_null() {
            *value_type = *kind;
        }
        if !flags.is_null() {
            *flags = *property_flags;
        }
    }
    value.words.as_ptr().cast()
}

/// Gives the plugin its properties back, with the null-terminated `features`. The caller
/// keeps the plugin from processing meanwhile (restoring is in LV2's instantiation
/// threading class).
pub(crate) fn restore_properties(
    descriptor: &Descriptor,
    handle: Handle,
    properties: &[Property],
    features: &[*const Feature],
) {
    let Some(restore) = interface(descriptor).and_then(|interface| interface.restore) else {
        return;
    };
    if !ends_in_null(features) {
        return;
    }
    let table = Table {
        entries: properties
            .iter()
            .filter(|property| plain(property.flags))
            .filter_map(|property| {
                let mut bytes = STANDARD.decode(&property.value).ok()?;
                // No text naming another machine or a device is handed over; a path must
                // name a file here.
                if names_elsewhere(&property.kind, &bytes) {
                    return None;
                }
                if property.kind == ATOM_PATH {
                    let text = std::str::from_utf8(&bytes).ok()?;
                    if !super::paths::is_local(text.trim_end_matches('\0')) {
                        return None;
                    }
                }
                if property.kind == ATOM_URID {
                    bytes = map(std::str::from_utf8(&bytes).ok()?)
                        .to_ne_bytes()
                        .to_vec();
                }
                Some((
                    map(&property.key),
                    map(&property.kind),
                    property.flags,
                    Aligned::new(&bytes),
                ))
            })
            .collect(),
    };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_that_isnt_plain_data_isnt_kept() {
        let mut collector = Collector::default();
        let handle = (&mut collector as *mut Collector).cast::<c_void>();
        let value = 7_i32;
        let data = (&value as *const i32).cast();
        // SAFETY: the collector and four readable bytes, as a plugin would store them.
        unsafe {
            assert_eq!(store(handle, 1, data, 4, 2, STATE_POD_PORTABLE), 0);
            assert_eq!(store(handle, 2, data, 4, 2, 1), 0, "plain, not portable");
            assert_eq!(store(handle, 3, data, 4, 2, 0), 3, "a pointer, say");
        }
        assert_eq!(collector.properties.len(), 2);
    }

    #[test]
    fn only_text_is_checked_for_naming_another_machine() {
        let share = b"//server/share";
        assert!(names_elsewhere(ATOM_PATH, share));
        assert!(names_elsewhere(TEXT_TYPES[1], share), "a string");
        assert!(
            !names_elsewhere("http://lv2plug.in/ns/ext/atom#Chunk", share),
            "the plugin's own bytes"
        );
    }

    #[test]
    fn restored_values_are_aligned_and_an_empty_one_has_an_address() {
        let mut table = Table {
            entries: vec![
                (1, 2, STATE_POD_PORTABLE, Aligned::new(&[1, 2, 3])),
                (4, 2, STATE_POD_PORTABLE, Aligned::new(&[])),
            ],
        };
        let handle = (&mut table as *mut Table).cast::<c_void>();
        for (key, length) in [(1, 3), (4, 0)] {
            let (mut size, mut kind, mut flags) = (usize::MAX, 0, 0);
            // SAFETY: the table and out-values, as a plugin would ask.
            let value = unsafe { retrieve(handle, key, &mut size, &mut kind, &mut flags) };
            assert!(!value.is_null());
            assert_eq!(value as usize % 8, 0, "aligned for any number");
            assert_eq!(size, length);
        }
        // SAFETY: as above; a key the state hasn't.
        let missing = unsafe {
            retrieve(
                handle,
                9,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert!(missing.is_null());
    }
}
