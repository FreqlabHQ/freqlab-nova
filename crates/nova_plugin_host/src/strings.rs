//! C strings across the CLAP boundary and UTF-16 fields across the VST3 one, in both
//! directions.
//!
//! A C string ends at its first NUL, so text Nova hands a plugin is cut there: the plugin
//! sees exactly what it would read from the bytes anyway, and a stray NUL in a display
//! string (a host name, a menu label, a track name) never turns the whole string into an
//! empty one. Identifiers, paths and text to parse are different: cutting them would
//! change what they name or mean, so callers refuse those with an error instead.

use std::ffi::{CStr, CString, c_char};

/// `text` up to (not including) its first NUL.
fn until_nul(text: &str) -> &str {
    text.split('\0').next().unwrap_or_default()
}

/// A display string for the plugin, cut at its first NUL.
#[expect(
    clippy::expect_used,
    reason = "`until_nul` leaves no NUL for `CString::new` to refuse"
)]
pub(crate) fn c_string(text: &str) -> CString {
    CString::new(until_nul(text)).expect("no NUL before the cut")
}

/// Copies a display string into a fixed-size C string field: cut at its first NUL, then at
/// the last character boundary that leaves room for the terminator.
pub(crate) fn fill_text(field: &mut [c_char], text: &str) {
    let text = until_nul(text);
    let mut end = text.len().min(field.len().saturating_sub(1));
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    for (to, from) in field.iter_mut().zip(text[..end].bytes()) {
        *to = from as c_char;
    }
    if let Some(last) = field.get_mut(end) {
        *last = 0;
    }
}

/// A C string the plugin gave, or empty for null; invalid UTF-8 is replaced.
pub(crate) fn text(value: *const c_char) -> String {
    if value.is_null() {
        String::new()
    } else {
        // SAFETY: plugins pass NUL-terminated strings.
        unsafe { CStr::from_ptr(value) }
            .to_string_lossy()
            .into_owned()
    }
}

/// A fixed-size C string field the plugin filled (NUL-terminated within the array, or the
/// whole array); invalid UTF-8 is replaced.
pub(crate) fn fixed_text(chars: &[c_char]) -> String {
    let bytes: Vec<u8> = chars
        .iter()
        .take_while(|c| **c != 0)
        // c_char is i8 or u8 depending on the target.
        .map(|c| c.to_ne_bytes()[0])
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// A fixed-size UTF-16 field the plugin filled (NUL-terminated within the array, or the
/// whole array); unpaired surrogates are replaced.
#[cfg(any(feature = "vst3", test))]
pub(crate) fn fixed_utf16(units: &[u16]) -> String {
    let end = units
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

/// A display string as a fixed-size UTF-16 field for the plugin: cut at its first NUL,
/// then at the last character that leaves room for the terminator.
#[cfg(any(feature = "vst3", test))]
pub(crate) fn utf16_field<const N: usize>(text: &str) -> [u16; N] {
    let mut field = [0; N];
    let mut end = 0;
    for character in until_nul(text).chars() {
        let next = end + character.len_utf16();
        if next >= N {
            break;
        }
        character.encode_utf16(&mut field[end..next]);
        end = next;
    }
    field
}

/// Text for the plugin to parse as a UTF-16 field, or `None` when it has a NUL or
/// doesn't fit: cut, it would mean something else.
#[cfg(any(feature = "vst3", test))]
pub(crate) fn exact_utf16_field<const N: usize>(text: &str) -> Option<[u16; N]> {
    let fits = !text.contains('\0') && text.encode_utf16().count() < N;
    fits.then(|| utf16_field(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_bound_strings_are_cut_at_the_first_nul() {
        assert_eq!(c_string("Reverb").as_c_str(), c"Reverb");
        assert_eq!(c_string("Re\0verb").as_c_str(), c"Re");
        assert_eq!(c_string("\0Reverb").as_c_str(), c"");
        assert_eq!(c_string("").as_c_str(), c"");
    }

    #[test]
    fn fixed_fields_are_cut_at_nul_and_at_a_character_boundary() {
        let mut field = [1 as c_char; 8];
        fill_text(&mut field, "Dr\0ums");
        assert_eq!(fixed_text(&field), "Dr");

        // "Bass é": 'é' is two bytes and would straddle the 7-byte limit.
        let mut field = [1 as c_char; 8];
        fill_text(&mut field, "Bass ée");
        assert_eq!(fixed_text(&field), "Bass é");
        let mut field = [1 as c_char; 7];
        fill_text(&mut field, "Bass ée");
        assert_eq!(fixed_text(&field), "Bass ", "never half a character");

        let mut empty: [c_char; 0] = [];
        fill_text(&mut empty, "anything");
    }

    #[test]
    fn a_utf16_field_is_read_to_its_terminator_or_its_end_and_no_further() {
        let mut field = [0_u16; 128];
        for (to, from) in field.iter_mut().zip("Größe 🎚".encode_utf16()) {
            *to = from;
        }
        assert_eq!(fixed_utf16(&field), "Größe 🎚");
        // A plugin that filled the field left no terminator.
        assert_eq!(fixed_utf16(&[u16::from(b'x'); 128]), "x".repeat(128));
        // A lone surrogate, and one cut from its pair by the field's end, are replaced.
        assert_eq!(fixed_utf16(&[0x41, 0xDC00, 0x42, 0]), "A\u{FFFD}B");
        let mut cut = [u16::from(b'y'); 128];
        cut[127] = 0xD83C;
        assert_eq!(fixed_utf16(&cut), "y".repeat(127) + "\u{FFFD}");
    }

    #[test]
    fn a_utf16_field_for_a_plugin_ends_in_a_terminator_on_a_character_boundary() {
        let field: [u16; 128] = utf16_field("Gain\0hidden");
        assert_eq!(fixed_utf16(&field), "Gain");
        let long: [u16; 128] = utf16_field(&"é".repeat(200));
        assert_eq!(long[127], 0);
        assert_eq!(fixed_utf16(&long), "é".repeat(127));
        // 🎚 is two units: at the last free unit it is left out rather than split.
        let pair: [u16; 8] = utf16_field("abcdef🎚");
        assert_eq!(fixed_utf16(&pair), "abcdef");
        assert_eq!(pair[6..], [0, 0]);
        let fits: [u16; 8] = utf16_field("abcde🎚");
        assert_eq!(fixed_utf16(&fits), "abcde🎚");
    }

    #[test]
    fn text_to_parse_is_refused_rather_than_cut() {
        assert_eq!(
            exact_utf16_field::<8>("-6 dB").map(|f| fixed_utf16(&f)),
            Some("-6 dB".into())
        );
        assert_eq!(
            exact_utf16_field::<8>("1234567"),
            Some(utf16_field("1234567"))
        );
        assert_eq!(exact_utf16_field::<8>("12345678"), None);
        assert_eq!(exact_utf16_field::<8>("1\x002"), None);
    }

    #[test]
    fn plugin_strings_read_back_lossily() {
        assert_eq!(text(std::ptr::null()), "");
        assert_eq!(text(c"Gain".as_ptr()), "Gain");
        let field = [b'O' as c_char, b'K' as c_char];
        assert_eq!(
            fixed_text(&field),
            "OK",
            "an unterminated field is read whole"
        );
    }
}
