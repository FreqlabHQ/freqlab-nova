//! CoreFoundation objects across the AU boundary: strings, and who holds which reference.

use std::ptr::NonNull;

use objc2_core_foundation::{CFRetained, CFString};

/// A retained CoreFoundation string for `text`.
pub fn cf_string(text: &str) -> CFRetained<CFString> {
    CFString::from_str(text)
}

/// Reads a host's CFString, `None` for null.
///
/// # Safety
///
/// `text` must be null or a live `CFStringRef` for the call.
pub unsafe fn read_cf_string(text: *const CFString) -> Option<String> {
    // SAFETY: guaranteed by the caller.
    unsafe { text.as_ref() }.map(|text| text.to_string())
}

/// Hands the caller a +1 reference, as AU properties that return CF objects do.
pub fn into_owned_ptr<T: objc2_core_foundation::Type>(object: CFRetained<T>) -> *const T {
    CFRetained::into_raw(object).as_ptr().cast_const()
}

/// A +1 reference to a CF object we keep, for a property that returns it.
pub fn retained_ptr<T: objc2_core_foundation::Type>(object: &CFRetained<T>) -> *const T {
    into_owned_ptr(object.clone())
}

/// Retains an object the host lends for the call, or `None` for null.
///
/// # Safety
///
/// `object` must be null or a live object of type `T`.
pub unsafe fn retain<T: objc2_core_foundation::Type>(object: *const T) -> Option<CFRetained<T>> {
    // SAFETY: guaranteed by the caller.
    NonNull::new(object.cast_mut()).map(|object| unsafe { CFRetained::retain(object) })
}
