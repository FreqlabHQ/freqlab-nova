//! `AAX_IString`, the string container that crosses the boundary in both directions. It
//! is a plain C++ class, not an ACF interface: its virtual destructor takes ABI-specific
//! slots (the generated vtable has the target's layout), so Nova's own strings fill the
//! destructor slots per target. The host must never delete a string the plug-in owns, so
//! they do nothing.
//!
//! The host calls a Nova string through its vtable, so the slots that do more than read a
//! field (`Set` and the assignments, which allocate) run inside the panic guard.

use std::ffi::{CStr, CString, c_char, c_void};

use crate::com::guard;
use crate::sys::{AAX_IString, AAX_IStringVtbl};

/// The longest string Nova's strings report they take. AAX names and IDs are short; the
/// host only uses it to bound what it writes.
const MAX_LENGTH: u32 = 1024;

/// A string Nova owns and lends to the host (to fill, like the effect ID, or to read).
#[repr(C)]
pub(crate) struct NovaString {
    vtbl: *const AAX_IStringVtbl,
    /// Always NUL-terminated.
    text: Vec<u8>,
}

impl NovaString {
    pub(crate) fn new() -> Self {
        Self::from_str("")
    }

    pub(crate) fn from_str(text: &str) -> Self {
        let mut string = Self {
            vtbl: &VTBL,
            text: Vec::new(),
        };
        string.set_bytes(text.as_bytes());
        string
    }

    fn set_bytes(&mut self, bytes: &[u8]) {
        let end = bytes
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(bytes.len());
        let end = end.min(MAX_LENGTH as usize);
        self.text.clear();
        self.text.extend_from_slice(&bytes[..end]);
        self.text.push(0);
    }

    /// The pointer the host takes: an `AAX_IString *` to this string.
    pub(crate) fn as_raw(&mut self) -> *mut AAX_IString {
        (self as *mut Self).cast()
    }

    pub(crate) fn to_string_lossy(&self) -> String {
        String::from_utf8_lossy(&self.text[..self.text.len() - 1]).into_owned()
    }

    /// # Safety
    ///
    /// `this` is a `NovaString`.
    unsafe fn from_this<'a>(this: *mut c_void) -> &'a mut Self {
        // SAFETY: only NovaStrings carry this vtable.
        unsafe { &mut *this.cast::<Self>() }
    }
}

unsafe extern "system" fn length(this: *mut c_void) -> u32 {
    // SAFETY: called through this string's own vtable.
    (unsafe { NovaString::from_this(this) }.text.len() - 1) as u32
}

unsafe extern "system" fn max_length(_this: *mut c_void) -> u32 {
    MAX_LENGTH
}

unsafe extern "system" fn get(this: *mut c_void) -> *const c_char {
    // SAFETY: called through this string's own vtable.
    unsafe { NovaString::from_this(this) }.text.as_ptr().cast()
}

unsafe extern "system" fn set(this: *mut c_void, text: *const c_char) {
    guard("aax string Set", (), || {
        // SAFETY: called through this string's own vtable.
        let string = unsafe { NovaString::from_this(this) };
        if text.is_null() {
            string.set_bytes(&[]);
        } else {
            // SAFETY: the host passes a NUL-terminated string.
            string.set_bytes(unsafe { CStr::from_ptr(text) }.to_bytes());
        }
    });
}

unsafe extern "system" fn assign_string(
    this: *mut c_void,
    other: *const AAX_IString,
) -> *mut AAX_IString {
    guard("aax string assignment", (), || {
        // SAFETY: `other` is a live AAX_IString; reading it goes through its own vtable.
        let text = unsafe { read(other) }.unwrap_or_default();
        // SAFETY: called through this string's own vtable.
        unsafe { NovaString::from_this(this) }.set_bytes(text.as_bytes());
    });
    this.cast()
}

unsafe extern "system" fn assign_c_string(
    this: *mut c_void,
    text: *const c_char,
) -> *mut AAX_IString {
    // SAFETY: the same `this` and text this slot was called with, which `set` takes on
    // the same terms.
    unsafe { set(this, text) };
    this.cast()
}

#[cfg(not(target_env = "msvc"))]
unsafe extern "system" fn destroy(_this: *mut c_void) {}

#[cfg(target_env = "msvc")]
unsafe extern "system" fn destroy(this: *mut c_void, _flags: std::ffi::c_uint) -> *mut c_void {
    this
}

// The overload numbers follow declaration order: 0 takes another string, 1 a C string
// (the generator places them where the target's ABI puts them).
static VTBL: AAX_IStringVtbl = AAX_IStringVtbl {
    #[cfg(not(target_env = "msvc"))]
    destructor_complete: destroy,
    #[cfg(not(target_env = "msvc"))]
    destructor_deleting: destroy,
    #[cfg(target_env = "msvc")]
    destructor_scalar_deleting: destroy,
    Get: get,
    Length: length,
    MaxLength: max_length,
    operator_assign_0: assign_string,
    operator_assign_1: assign_c_string,
    Set: set,
};

/// `text` as a C string, without the interior NULs a C string can't carry.
pub(crate) fn c_string(text: &str) -> CString {
    // Without its NULs the text always converts.
    CString::new(text.replace('\0', "")).unwrap_or_default()
}

/// Reads a host's (or Nova's) string.
///
/// # Safety
///
/// `string` is null or a live `AAX_IString`.
pub(crate) unsafe fn read(string: *const AAX_IString) -> Option<String> {
    if string.is_null() {
        return None;
    }
    // SAFETY: a live AAX_IString starts with its vtable pointer.
    let text = unsafe { ((*(*string).vtbl).Get)(string.cast_mut().cast()) };
    if text.is_null() {
        return None;
    }
    // SAFETY: Get returns the string's NUL-terminated text.
    Some(
        unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned(),
    )
}

/// Writes `text` into a string the host lent. False for a null string.
///
/// # Safety
///
/// `string` is null or a live `AAX_IString`.
pub(crate) unsafe fn write(string: *mut AAX_IString, text: &str) -> bool {
    if string.is_null() {
        return false;
    }
    let text = c_string(text);
    // SAFETY: a live AAX_IString (the caller's guarantee), so it starts with its vtable
    // pointer; `Set` copies the NUL-terminated text during the call.
    unsafe { ((*(*string).vtbl).Set)(string.cast(), text.as_ptr()) };
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nova_string_reads_and_writes_through_its_vtable() {
        let mut string = NovaString::from_str("Gain");
        let raw = string.as_raw();
        // SAFETY: `raw` is this test's live string.
        unsafe {
            assert_eq!(read(raw).as_deref(), Some("Gain"));
            assert!(write(raw, "Nova Gain"));
            assert_eq!(((*(*raw).vtbl).Length)(raw.cast()), 9);
        }
        assert_eq!(string.to_string_lossy(), "Nova Gain");
    }

    #[test]
    fn assignment_copies_from_another_string() {
        let mut source = NovaString::from_str("from");
        let mut target = NovaString::new();
        let (source, target_raw) = (source.as_raw(), target.as_raw());
        // SAFETY: both are this test's live strings.
        unsafe {
            ((*(*target_raw).vtbl).operator_assign_0)(target_raw.cast(), source);
        }
        assert_eq!(target.to_string_lossy(), "from");
    }
}
