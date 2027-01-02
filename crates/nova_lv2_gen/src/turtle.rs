//! Turtle text: prefixes, literals and relative IRIs.

use std::fmt::Write as _;

/// The prefixes a description may use, in the order they are declared.
const PREFIXES: &[(&str, &str)] = &[
    ("atom", "http://lv2plug.in/ns/ext/atom#"),
    ("bufsz", "http://lv2plug.in/ns/ext/buf-size#"),
    ("doap", "http://usefulinc.com/ns/doap#"),
    ("foaf", "http://xmlns.com/foaf/0.1/"),
    ("lv2", "http://lv2plug.in/ns/lv2core#"),
    ("midi", "http://lv2plug.in/ns/ext/midi#"),
    ("opts", "http://lv2plug.in/ns/ext/options#"),
    ("param", "http://lv2plug.in/ns/ext/parameters#"),
    ("pg", "http://lv2plug.in/ns/ext/port-groups#"),
    ("pprops", "http://lv2plug.in/ns/ext/port-props#"),
    ("rdf", "http://www.w3.org/1999/02/22-rdf-syntax-ns#"),
    ("rdfs", "http://www.w3.org/2000/01/rdf-schema#"),
    ("rsz", "http://lv2plug.in/ns/ext/resize-port#"),
    ("state", "http://lv2plug.in/ns/ext/state#"),
    ("time", "http://lv2plug.in/ns/ext/time#"),
    ("units", "http://lv2plug.in/ns/extensions/units#"),
    ("urid", "http://lv2plug.in/ns/ext/urid#"),
];

/// The user-interface vocabulary: declared only by the files that describe a UI.
const UI_PREFIX: (&str, &str) = ("ui", "http://lv2plug.in/ns/extensions/ui#");

/// A Turtle file being written: its prefixes, then statements separated by blank lines.
pub(crate) struct Document {
    text: String,
}

impl Document {
    /// A file declaring the prefixes named in `used`.
    pub(crate) fn new(used: &[&str]) -> Self {
        let mut text = String::new();
        let known = PREFIXES.iter().chain(std::iter::once(&UI_PREFIX));
        for (name, iri) in known.filter(|(name, _)| used.contains(name)) {
            let _ = writeln!(text, "@prefix {name}: <{iri}> .");
        }
        Self { text }
    }

    /// Adds a statement (or several lines of them) after a blank line.
    pub(crate) fn line(&mut self, statement: &str) {
        self.text.push('\n');
        self.text.push_str(statement);
        self.text.push('\n');
    }

    pub(crate) fn finish(self) -> String {
        self.text
    }
}

/// Every prefix, for a description.
pub(crate) fn all_prefixes() -> Vec<&'static str> {
    PREFIXES.iter().map(|(name, _)| *name).collect()
}

/// `text` as a Turtle string literal.
pub(crate) fn string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `value` as a Turtle decimal or double literal (never an integer one, which some hosts
/// read as a different type).
pub(crate) fn number(value: f64) -> String {
    if !value.is_finite() {
        return "0.0".to_string();
    }
    let text = format!("{value:?}");
    if text.contains(['.', 'e', 'E']) {
        text
    } else {
        format!("{text}.0")
    }
}

/// A file name in the bundle as a relative IRI, spaces and other characters IRIs can't
/// hold percent-encoded.
pub(crate) fn relative_iri(name: &str) -> String {
    let mut out = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literals_are_escaped_and_numbers_always_have_a_point() {
        assert_eq!(string("a \"b\"\\\n"), r#""a \"b\"\\\n""#);
        assert_eq!(number(0.0), "0.0");
        assert_eq!(number(-60.0), "-60.0");
        assert_eq!(number(0.25), "0.25");
        assert_eq!(number(f64::NAN), "0.0");
        assert_eq!(relative_iri("Nova Gain.so"), "Nova%20Gain.so");
    }
}
