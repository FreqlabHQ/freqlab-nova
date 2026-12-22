//! The little JSON property exchange needs: reading a string or number out of a flat
//! header, and writing headers without allocating.

/// The string value of `"key"` in a flat JSON object (property-exchange headers are
/// small and flat). Escapes inside the value aren't decoded; resource names have none.
pub(crate) fn string<'a>(json: &'a [u8], key: &str) -> Option<&'a str> {
    let value = value(json, key)?.strip_prefix('"')?;
    Some(&value[..value.find('"')?])
}

/// The non-negative integer value of `"key"` in a flat JSON object.
pub(crate) fn number(json: &[u8], key: &str) -> Option<u32> {
    let value = value(json, key)?;
    let end = value
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(value.len());
    value[..end].parse().ok()
}

/// The text after `"key":` (leading space trimmed).
fn value<'a>(json: &'a [u8], key: &str) -> Option<&'a str> {
    let text = std::str::from_utf8(json).ok()?;
    let mut rest = text;
    while let Some(at) = rest.find('"') {
        let after = &rest[at + 1..];
        let end = after.find('"')?;
        let name = &after[..end];
        let tail = after[end + 1..].trim_start();
        if name == key
            && let Some(value) = tail.strip_prefix(':')
        {
            return Some(value.trim_start());
        }
        rest = &after[end + 1..];
    }
    None
}

/// Appends a flat JSON object of string fields to `out`, e.g.
/// `{"resource":"X","command":"start"}`. Values are written as they are (7-bit, no quotes
/// or backslashes in them).
pub(crate) fn object(out: &mut Vec<u8>, fields: &[(&str, &str)]) {
    out.push(b'{');
    for (index, (key, value)) in fields.iter().enumerate() {
        if index > 0 {
            out.push(b',');
        }
        out.push(b'"');
        out.extend_from_slice(key.as_bytes());
        out.extend_from_slice(b"\":\"");
        out.extend(value.bytes().map(|byte| byte & 0x7f));
        out.push(b'"');
    }
    out.push(b'}');
}

/// Appends `text` to `out` as the inside of a JSON string in 7-bit ASCII, as property
/// exchange carries it: quotes, backslashes, control characters and everything outside
/// ASCII escaped (`\uXXXX`, by UTF-16 code unit).
pub(crate) fn escape(out: &mut Vec<u8>, text: &str) {
    for character in text.chars() {
        match character {
            '"' | '\\' => out.extend([b'\\', character as u8]),
            ' '..='~' => out.push(character as u8),
            _ => {
                for unit in character.encode_utf16(&mut [0; 2]) {
                    out.extend_from_slice(b"\\u");
                    out.extend((0..4).rev().map(|digit| {
                        b"0123456789abcdef"[usize::from((*unit >> (digit * 4)) & 0xf)]
                    }));
                }
            }
        }
    }
}
