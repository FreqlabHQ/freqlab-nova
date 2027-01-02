//! Turtle files: prefixes, then statements separated by blank lines.

use std::fmt::Write as _;

pub(crate) use nova_lv2_sys::turtle::{iri_text, number, string};

/// The prefixes a file may use, in the order they are declared.
const PREFIXES: &[(&str, &str)] = &[
    ("atom", "http://lv2plug.in/ns/ext/atom#"),
    ("bufsz", "http://lv2plug.in/ns/ext/buf-size#"),
    ("doap", "http://usefulinc.com/ns/doap#"),
    ("foaf", "http://xmlns.com/foaf/0.1/"),
    ("lv2", "http://lv2plug.in/ns/lv2core#"),
    ("midi", "http://lv2plug.in/ns/ext/midi#"),
    ("midnam", "http://ardour.org/lv2/midnam#"),
    ("opts", "http://lv2plug.in/ns/ext/options#"),
    ("param", "http://lv2plug.in/ns/ext/parameters#"),
    ("pg", "http://lv2plug.in/ns/ext/port-groups#"),
    ("pprops", "http://lv2plug.in/ns/ext/port-props#"),
    ("pset", "http://lv2plug.in/ns/ext/presets#"),
    ("rdf", "http://www.w3.org/1999/02/22-rdf-syntax-ns#"),
    ("rdfs", "http://www.w3.org/2000/01/rdf-schema#"),
    ("rsz", "http://lv2plug.in/ns/ext/resize-port#"),
    ("state", "http://lv2plug.in/ns/ext/state#"),
    ("time", "http://lv2plug.in/ns/ext/time#"),
    ("units", "http://lv2plug.in/ns/extensions/units#"),
    ("urid", "http://lv2plug.in/ns/ext/urid#"),
    ("xsd", "http://www.w3.org/2001/XMLSchema#"),
];

/// The user-interface vocabulary: declared only by the files that describe a UI.
const UI_PREFIX: (&str, &str) = ("ui", "http://lv2plug.in/ns/extensions/ui#");

/// A Turtle file being written.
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
