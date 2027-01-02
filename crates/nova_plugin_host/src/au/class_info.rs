//! Checking a property list before it becomes an Audio Unit's class info (a saved state or
//! an `.aupreset` file). A unit trusts what it is given there, so it gets a dictionary, and
//! one that names another unit is refused: a preset file must name this one.

use super::*;

/// The class info keys that name a unit, with the code each must hold.
fn identity(unit: &AuDescription) -> [(&'static str, u32); 3] {
    [
        ("type", unit.kind),
        ("subtype", unit.subtype),
        ("manufacturer", unit.manufacturer),
    ]
}

/// Why `list` can't be `unit`'s class info, if it can't: it isn't a dictionary, or it
/// names another unit. Without `named`, a list that leaves the keys out is let through (a
/// saved state this unit wrote); with it, they must be there (a preset file).
///
/// # Safety
///
/// `list` is a live CoreFoundation object.
pub(super) unsafe fn check_class_info(
    list: CFTypeRef,
    unit: &AuDescription,
    named: bool,
) -> Result<(), HostError> {
    // SAFETY: a live object, as the caller promises; type IDs take any.
    if unsafe { CFGetTypeID(list) != CFDictionaryGetTypeID() } {
        return Err(HostError::State(
            "not an Audio Unit preset (no dictionary)".into(),
        ));
    }
    for (key, expected) in identity(unit) {
        // SAFETY: the key's bytes outlive the call; the string is released below.
        let name = unsafe {
            CFStringCreateWithBytes(
                ptr::null(),
                key.as_ptr(),
                key.len() as CFIndex,
                kCFStringEncodingUTF8,
                0,
            )
        };
        if name.is_null() {
            return Err(HostError::State("out of memory".into()));
        }
        // SAFETY: a live dictionary (checked above) and key; the value isn't owned.
        let value = unsafe { CFDictionaryGetValue(list, name) };
        // SAFETY: created above.
        unsafe { CFRelease(name) };
        if value.is_null() {
            if named {
                return Err(HostError::State(format!(
                    "the preset names no unit ({key})"
                )));
            }
            continue;
        }
        let mut code = 0_i64;
        // SAFETY: a live value from the dictionary; the number is read into a local i64.
        let read = unsafe {
            CFGetTypeID(value) == CFNumberGetTypeID()
                && CFNumberGetValue(value, kCFNumberSInt64Type, (&raw mut code).cast()) != 0
        };
        // Codes are four characters, stored signed or unsigned as 32 bits.
        if !read || code as u32 != expected {
            return Err(HostError::State(format!(
                "the preset is for another unit ({key})"
            )));
        }
    }
    Ok(())
}
