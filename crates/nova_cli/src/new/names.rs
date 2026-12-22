//! The names and IDs a new project gets from its directory name, its plugin name and its
//! vendor.

use crate::errors::{CliError, CliResult, ErrorCode};

/// Rust's keywords (2024 edition, strict and reserved): none can name a crate.
const KEYWORDS: [&str; 51] = [
    "abstract", "as", "async", "await", "become", "box", "break", "const", "continue", "crate",
    "do", "dyn", "else", "enum", "extern", "false", "final", "fn", "for", "gen", "if", "impl",
    "in", "let", "loop", "macro", "match", "mod", "move", "mut", "override", "priv", "pub", "ref",
    "return", "self", "static", "struct", "super", "trait", "true", "try", "type", "typeof",
    "unsafe", "unsized", "use", "virtual", "where", "while", "yield",
];

/// Why a crate can't be called `name`, or `None` when it can. Such a project would be
/// written whole and then fail to build with an error that never mentions its name.
pub(super) fn crate_name_problem(name: &str) -> Option<&'static str> {
    if KEYWORDS.contains(&name) {
        Some("is a Rust keyword")
    } else if ["alloc", "core", "proc_macro", "std", "test"].contains(&name) {
        Some("is a crate of Rust's own")
    } else if name == "nova" {
        Some("is the crate every plugin depends on")
    } else {
        None
    }
}

/// `My Delay 2` → `my-delay-2`.
pub(super) fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

pub(super) fn slug_of(text: &str) -> String {
    slug(text).replace('-', "")
}

/// `space-delay` → `Space Delay`.
pub(super) fn title(slug: &str) -> String {
    slug.split('-')
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_ascii_uppercase().to_string() + chars.as_str()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A four-character AU code from `text`: its letters and digits, padded from `fallback`,
/// with the first letter uppercase and the rest lowercase. Apple requires at least one
/// uppercase letter in a manufacturer code, so a code with no letter ends with
/// `fallback`'s first letter, uppercase.
pub(super) fn four_char_code(text: &str, fallback: &str) -> String {
    let mut code: Vec<char> = text
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .chain(fallback.chars())
        .take(4)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    match code.iter_mut().find(|c| c.is_ascii_alphabetic()) {
        Some(letter) => letter.make_ascii_uppercase(),
        None => {
            let letter = fallback
                .chars()
                .find(char::is_ascii_alphabetic)
                .unwrap_or('N');
            code.truncate(3);
            code.push(letter.to_ascii_uppercase());
        }
    }
    code.into_iter().collect()
}

/// The default AU subtype: two letters of the name and two characters from a hash of
/// the plugin ID, so "Space Delay" and "Space Reverb" don't both get `Spac`.
pub(super) fn au_subtype(name: &str, id: &str) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut letters: Vec<char> = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(2)
        .collect();
    for c in "Pl".chars() {
        if letters.len() < 2 {
            letters.push(c);
        }
    }
    let hash = nova_manifest::nova_schema::fnv1a_32(id);
    let first = ALPHABET[(hash % 36) as usize] as char;
    let second = ALPHABET[((hash / 36) % 36) as usize] as char;
    format!(
        "{}{}{first}{second}",
        letters[0].to_ascii_uppercase(),
        letters[1].to_ascii_lowercase()
    )
}

/// A version 4 UUID from the operating system's random generator: the plugin's permanent
/// VST3 class ID.
pub(super) fn random_uuid() -> CliResult<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| {
        CliError::new(
            ErrorCode::Io,
            format!("the system's random generator failed, so there is no VST3 class ID: {error}"),
        )
    })?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_cannot_be_a_crate_are_refused() {
        assert_eq!(crate_name_problem("test"), Some("is a crate of Rust's own"));
        assert_eq!(
            crate_name_problem("proc_macro"),
            Some("is a crate of Rust's own")
        );
        assert_eq!(crate_name_problem("loop"), Some("is a Rust keyword"));
        assert_eq!(
            crate_name_problem("nova"),
            Some("is the crate every plugin depends on")
        );
        assert_eq!(crate_name_problem("my_delay"), None);
        assert_eq!(crate_name_problem("tester"), None);
    }

    #[test]
    fn a_directory_name_becomes_the_slug_and_the_title() {
        assert_eq!(slug("My Delay 2"), "my-delay-2");
        assert_eq!(title("space-delay"), "Space Delay");
    }

    #[test]
    fn a_short_vendor_name_is_padded_to_four_characters() {
        assert_eq!(four_char_code("Freqlab", "Nova"), "Freq");
        assert_eq!(four_char_code("Yo", "Nova"), "Yono");
        // A leading digit: the first letter is the uppercase one.
        assert_eq!(four_char_code("42 Audio", "Nova"), "42Au");
        // No letter at all: one from the fallback.
        assert_eq!(four_char_code("1234 5", "Nova"), "123N");
        assert_eq!(four_char_code("", "Nova"), "Nova");
    }

    #[test]
    fn similar_names_get_different_au_subtypes() {
        let delay = au_subtype("Space Delay", "com.you.space-delay");
        let reverb = au_subtype("Space Reverb", "com.you.space-reverb");
        assert!(delay.starts_with("Sp") && reverb.starts_with("Sp"));
        assert_ne!(delay, reverb);
        assert_eq!(delay.len(), 4);
        assert!(delay.is_ascii());
        assert_eq!(delay, au_subtype("Space Delay", "com.you.space-delay"));
        assert_eq!(au_subtype("X", "com.a.b").len(), 4);
    }

    #[test]
    fn each_class_id_is_a_new_version_4_uuid() {
        let uuid = random_uuid().unwrap();
        let groups: Vec<usize> = uuid.split('-').map(str::len).collect();
        assert_eq!(groups, [8, 4, 4, 4, 12]);
        assert!(uuid.chars().all(|c| c == '-' || c.is_ascii_hexdigit()));
        assert_eq!(&uuid[14..15], "4", "version");
        assert!(matches!(&uuid[19..20], "8" | "9" | "a" | "b"), "variant");
        let ids: std::collections::HashSet<String> =
            (0..64).map(|_| random_uuid().unwrap()).collect();
        assert_eq!(ids.len(), 64);
    }
}
