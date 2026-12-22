//! The rules for plugin.toml text a host or the operating system reads: display text
//! (names, units, labels, URLs) and reverse-DNS identifiers.

use std::fmt::Display;

use crate::{Result, invalid};

/// Text a host shows. Control characters (a newline, a tab, NUL) end or break the
/// fixed-size C strings, property lists and generated source the text is written into.
///
/// # Errors
///
/// [`Error::Invalid`](crate::Error::Invalid) at `key` when `text` holds a control character.
pub(crate) fn check_text(key: impl Display, text: &str) -> Result<()> {
    if text.chars().any(char::is_control) {
        return Err(invalid(
            key,
            format_args!("{text:?} must not contain control characters"),
        ));
    }
    Ok(())
}

/// [`check_text`] for text that must also say something: a name shown on its own.
///
/// # Errors
///
/// [`Error::Invalid`](crate::Error::Invalid) at `key` when `text` is empty, only whitespace or
/// holds a control character.
pub(crate) fn check_name(key: impl Display, text: &str) -> Result<()> {
    if text.trim().is_empty() {
        return Err(invalid(key, "must not be empty"));
    }
    check_text(key, text)
}

/// A reverse-DNS identifier (`com.you.delay`): the CLAP plugin ID and the macOS bundle
/// identifier, which code signing accepts only as ASCII letters, digits, `-` and `.`.
///
/// # Errors
///
/// [`Error::Invalid`](crate::Error::Invalid) at `key` when `id` isn't two or more non-empty,
/// dot-separated parts of ASCII letters, digits and `-`.
pub(crate) fn check_reverse_dns(key: impl Display, id: &str) -> Result<()> {
    let reverse_dns = id.contains('.')
        && id.split('.').all(|part| !part.is_empty())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
    if reverse_dns {
        return Ok(());
    }
    Err(invalid(
        key,
        format_args!(
            "{id:?} must be reverse-DNS: ASCII letters, digits and '-' in dot-separated parts (com.you.delay)"
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_may_hold_anything_but_control_characters() {
        for good in [
            "",
            "Cutoff",
            "Dave \"Wave\" Audio",
            "Größe (µs)",
            "a/b",
            "  ",
        ] {
            assert!(check_text("k", good).is_ok(), "{good:?}");
        }
        for bad in ["a\nb", "a\tb", "a\0", "\u{7f}", "a\u{85}b"] {
            let error = check_text("param \"cutoff\" name", bad)
                .unwrap_err()
                .to_string();
            assert!(
                error.starts_with("param \"cutoff\" name: ")
                    && error.ends_with("must not contain control characters"),
                "{bad:?}: {error}"
            );
        }
    }

    #[test]
    fn a_name_is_text_that_is_not_blank() {
        assert!(check_name("k", "Lead").is_ok());
        for bad in ["", "   "] {
            assert_eq!(
                check_name("k", bad).unwrap_err().to_string(),
                "k: must not be empty"
            );
        }
        assert!(check_name("k", "a\nb").is_err());
    }

    #[test]
    fn an_identifier_is_dot_separated_ascii() {
        for good in ["com.you.delay", "com.p", "io.my-co.Delay2"] {
            assert!(check_reverse_dns("k", good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "delay",
            "com..delay",
            ".com.delay",
            "com.delay.",
            "com.you.my delay",
            "com.you.d\"x",
            "com.you.délai",
            "com.you.a_b",
            "com.you/delay",
        ] {
            let error = check_reverse_dns("[bundle] id", bad)
                .unwrap_err()
                .to_string();
            assert!(
                error.starts_with("[bundle] id: ") && error.contains("reverse-DNS"),
                "{bad:?}: {error}"
            );
        }
    }
}
