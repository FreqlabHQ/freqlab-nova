//! Strings across the COM boundary: the SDK's fixed UTF-16 and C fields, written and read.

use std::ffi::c_char;

use vst3::Steinberg::Vst::TChar;

/// Copies `text` into a NUL-terminated UTF-16 field as clap-wrapper does (at most `len - 2`
/// code units, never splitting a surrogate pair), so titles and names match its builds unit
/// for unit.
pub(crate) fn copy_utf16(text: &str, field: &mut [TChar]) {
    let Some(limit) = field.len().checked_sub(2) else {
        if let Some(first) = field.first_mut() {
            *first = 0;
        }
        return;
    };
    let mut at = 0;
    for unit in text.chars() {
        let mut units = [0_u16; 2];
        let encoded = unit.encode_utf16(&mut units);
        if at + encoded.len() > limit {
            break;
        }
        for &unit in encoded.iter() {
            field[at] = unit as TChar;
            at += 1;
        }
    }
    field[at] = 0;
}

/// Copies `text` into a NUL-terminated 8-bit field (factory and class info), truncated on a
/// character boundary.
pub(crate) fn copy_c(text: &str, field: &mut [c_char]) {
    let Some(limit) = field.len().checked_sub(1) else {
        return;
    };
    let text = nova_format_runtime::utf8_prefix(text, limit).as_bytes();
    for (slot, &byte) in field.iter_mut().zip(text) {
        *slot = byte as c_char;
    }
    field[text.len()] = 0;
}

/// A NUL-terminated UTF-16 string from the host, `None` for null; read to at most `max`
/// units.
///
/// # Safety
///
/// `text` must be null or point at a NUL-terminated string or at least `max` units.
pub(crate) unsafe fn read_utf16(text: *const TChar, max: usize) -> Option<String> {
    if text.is_null() {
        return None;
    }
    let mut len = 0;
    // SAFETY: the caller guarantees a terminator or `max` readable units.
    while len < max && unsafe { *text.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` units were just read.
    let units = unsafe { std::slice::from_raw_parts(text.cast::<u16>(), len) };
    Some(String::from_utf16_lossy(units))
}

/// A NUL-terminated 8-bit string from the host, `None` for null.
///
/// # Safety
///
/// `text` must be null or point at a NUL-terminated string.
pub(crate) unsafe fn read_c<'a>(text: *const c_char) -> Option<&'a str> {
    if text.is_null() {
        return None;
    }
    // SAFETY: guaranteed by the caller.
    unsafe { std::ffi::CStr::from_ptr(text) }.to_str().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_fields_hold_two_units_less_than_their_size_and_keep_pairs_whole() {
        let mut field = [0x55 as TChar; 6];
        copy_utf16("abcdefgh", &mut field);
        assert_eq!(&field[..5], &[97, 98, 99, 100, 0]);
        // An emoji needs two units: it fits only when both do.
        let mut field = [0x55 as TChar; 5];
        copy_utf16("ab\u{1F600}", &mut field);
        assert_eq!(&field[..3], &[97, 98, 0]);
        let mut field = [0x55 as TChar; 6];
        copy_utf16("ab\u{1F600}", &mut field);
        assert_eq!(field[4], 0);
        // SAFETY: the field is NUL-terminated and `len` units long.
        let read = unsafe { read_utf16(field.as_ptr(), field.len()) };
        assert_eq!(read.as_deref(), Some("ab\u{1F600}"));
    }

    #[test]
    fn c_fields_truncate_on_a_character_boundary() {
        let mut field = [1 as c_char; 4];
        copy_c("aé!", &mut field);
        assert_eq!(field.map(|c| c as u8), [b'a', 0xc3, 0xa9, 0]);
        let mut field = [1 as c_char; 3];
        copy_c("aé!", &mut field);
        assert_eq!(field.map(|c| c as u8), [b'a', 0, 1]);
    }
}
