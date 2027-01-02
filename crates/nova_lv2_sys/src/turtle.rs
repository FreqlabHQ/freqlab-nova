//! Turtle text: literals, relative IRIs and `pset:Preset` descriptions, written one way
//! for the build's bundle, `nova export lv2` and the user presets a plugin mirrors.

use std::fmt::Write as _;

/// `text` as a Turtle string literal.
pub fn string(text: &str) -> String {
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
pub fn number(value: f64) -> String {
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

/// `text` with every byte an IRI can't hold as it is percent-encoded: a file name as a
/// relative IRI, or a name as an IRI fragment.
pub fn iri_text(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// `bytes` in base64 (`xsd:base64Binary`), padded.
pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let word = chunk.iter().enumerate().fold(0u32, |word, (index, byte)| {
            word | u32::from(*byte) << (16 - 8 * index)
        });
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(ALPHABET[(word >> (18 - 6 * index) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The prefixes a preset file declares.
pub const PRESET_PREFIXES: &str = "@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n\
     @prefix pset: <http://lv2plug.in/ns/ext/presets#> .\n\
     @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .\n\
     @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
     @prefix state: <http://lv2plug.in/ns/ext/state#> .\n\
     @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n";

/// A value a preset's state holds under a property of the plugin's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateValue<'a> {
    /// Bytes, as an `atom:Chunk`.
    Chunk(&'a [u8]),
    /// Text, as an `atom:String`.
    Text(&'a str),
}

/// A `pset:Preset`: which plugins it applies to, its name, its port values by symbol and
/// the plugin's state. IRIs are written as given, between `<` and `>`.
#[derive(Debug, Clone, Copy)]
pub struct Preset<'a> {
    /// The preset's IRI.
    pub uri: &'a str,
    /// Every plugin it applies to (a plugin's layouts are plugins of their own).
    pub plugins: &'a [String],
    /// The name hosts show.
    pub label: &'a str,
    /// The bank (`pset:Bank`) it is filed under.
    pub bank: Option<&'a str>,
    /// What it is; empty for nothing.
    pub comment: &'a str,
    /// Control port values by port symbol.
    pub ports: &'a [(String, f64)],
    /// The plugin's state: each property's IRI and value.
    pub state: &'a [(String, StateValue<'a>)],
}

impl Preset<'_> {
    /// What a bundle's `manifest.ttl` says of the preset: its type, whose it is, and the
    /// file (`file`, relative to the bundle) describing it. Uses the `lv2`, `pset` and
    /// `rdfs` prefixes.
    pub fn manifest_entry(&self, file: &str) -> String {
        format!(
            "<{}>\n    a pset:Preset ;\n    lv2:appliesTo {} ;\n    rdfs:label {} ;\n    \
             rdfs:seeAlso <{}> .",
            self.uri,
            iri_list(self.plugins),
            string(self.label),
            iri_text(file)
        )
    }

    /// The preset's description, for a file declaring [`PRESET_PREFIXES`].
    pub fn description(&self) -> String {
        let mut lines = vec![
            "a pset:Preset".to_string(),
            format!("lv2:appliesTo {}", iri_list(self.plugins)),
            format!("rdfs:label {}", string(self.label)),
        ];
        if let Some(bank) = self.bank {
            lines.push(format!("pset:bank <{bank}>"));
        }
        if !self.comment.is_empty() {
            lines.push(format!("rdfs:comment {}", string(self.comment)));
        }
        if !self.ports.is_empty() {
            let ports: Vec<String> = self
                .ports
                .iter()
                .map(|(symbol, value)| {
                    format!(
                        "[\n        lv2:symbol {} ;\n        pset:value {}\n    ]",
                        string(symbol),
                        number(*value)
                    )
                })
                .collect();
            lines.push(format!("lv2:port {}", ports.join(" , ")));
        }
        if !self.state.is_empty() {
            let properties: Vec<String> = self
                .state
                .iter()
                .map(|(key, value)| match value {
                    StateValue::Chunk(bytes) => {
                        format!("<{key}> \"{}\"^^xsd:base64Binary", base64(bytes))
                    }
                    StateValue::Text(text) => format!("<{key}> {}", string(text)),
                })
                .collect();
            lines.push(format!(
                "state:state [\n        {}\n    ]",
                properties.join(" ;\n        ")
            ));
        }
        format!("<{}>\n    {} .", self.uri, lines.join(" ;\n    "))
    }
}

/// The declaration of a plugin's own state property `key`, which a preset file names so
/// validators know the term: an `rdf:Property` labelled `label`. Uses [`PRESET_PREFIXES`].
pub fn state_property(key: &str, label: &str) -> String {
    format!(
        "<{key}>\n    a rdf:Property ;\n    rdfs:label {} .",
        string(label)
    )
}

/// `iris` as a Turtle object list.
fn iri_list(iris: &[String]) -> String {
    iris.iter()
        .map(|iri| format!("<{iri}>"))
        .collect::<Vec<_>>()
        .join(" , ")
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
        assert_eq!(iri_text("Nova Gain.so"), "Nova%20Gain.so");
    }

    #[test]
    fn base64_is_the_standard_padded_alphabet() {
        for (bytes, text) in [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"\xff\xfe\x00", "//4A"),
        ] {
            assert_eq!(base64(bytes), text);
        }
    }

    #[test]
    fn a_preset_names_its_plugins_ports_and_state() {
        let plugins = ["urn:p".to_string(), "urn:p#mono".to_string()];
        let preset = Preset {
            uri: "urn:p#preset-warm",
            plugins: &plugins,
            label: "Warm \"Pad\"",
            bank: Some("urn:p#bank-pads"),
            comment: "",
            ports: &[("gain".to_string(), -6.0)],
            state: &[
                ("urn:p#state".to_string(), StateValue::Chunk(b"{}")),
                ("urn:p#file".to_string(), StateValue::Text("Warm.x")),
            ],
        };
        let text = preset.description();
        assert!(text.starts_with("<urn:p#preset-warm>\n    a pset:Preset ;"));
        assert!(text.contains("lv2:appliesTo <urn:p> , <urn:p#mono>"));
        assert!(text.contains("rdfs:label \"Warm \\\"Pad\\\"\""));
        assert!(text.contains("pset:bank <urn:p#bank-pads>"));
        assert!(text.contains("lv2:symbol \"gain\" ;\n        pset:value -6.0"));
        assert!(text.contains("<urn:p#state> \"e30=\"^^xsd:base64Binary ;"));
        assert!(text.contains("<urn:p#file> \"Warm.x\""));
        assert!(!text.contains("rdfs:comment"));
        assert!(text.ends_with("] ."));
        let entry = preset.manifest_entry("presets.ttl");
        assert!(entry.contains("rdfs:seeAlso <presets.ttl> ."));
    }
}
