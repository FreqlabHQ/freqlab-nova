//! The statements LV2 bundles make about their plugins, read from Turtle files into one
//! store the host asks questions of.
//!
//! Every file is read against its own location, so relative names (`<amp.ttl>`) become
//! `file:` URIs of the bundle's files, and each file's blank nodes get names of their own
//! (two files both saying `_:port0` mean two things).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use oxrdf::{NamedOrBlankNode, Term};
use oxttl::TurtleParser;

/// The largest Turtle file read: plugin descriptions are a few kilobytes, preset banks a
/// few hundred.
const MAX_FILE: u64 = 16 * 1024 * 1024;

/// A subject or object: a URI, a blank node (named per file) or a literal: its text and
/// its datatype's URI (`xsd:string` for plain text).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Node {
    Uri(String),
    Blank(String),
    Literal(String, String),
}

impl Node {
    /// The URI, for a URI node.
    pub(crate) fn uri(&self) -> Option<&str> {
        match self {
            Self::Uri(uri) => Some(uri),
            _ => None,
        }
    }

    /// The text, for a literal.
    pub(crate) fn literal(&self) -> Option<&str> {
        match self {
            Self::Literal(text, _) => Some(text),
            _ => None,
        }
    }

    /// A literal's number (integers and decimals alike).
    pub(crate) fn number(&self) -> Option<f64> {
        self.literal()?.trim().parse().ok()
    }
}

/// Statements from any number of files, indexed by subject and by predicate and object
/// (a bundle of many plugins says hundreds of thousands of things).
#[derive(Debug, Default)]
pub(crate) struct Store {
    statements: Vec<(Node, String, Node)>,
    /// Each subject's statements, in the order read.
    by_subject: HashMap<Node, Vec<usize>>,
    /// The statements with each predicate and object, in the order read.
    by_object: HashMap<String, HashMap<Node, Vec<usize>>>,
    /// Files read (by path), so a file named twice is read once.
    read: Vec<PathBuf>,
}

impl Store {
    /// Reads `path`'s statements (once). A file that can't be read, is too big or isn't
    /// Turtle adds nothing; a statement the parser can't make sense of is skipped.
    pub(crate) fn read(&mut self, path: &Path) {
        if self.read.iter().any(|read| read == path) {
            return;
        }
        self.read.push(path.to_path_buf());
        let Ok(text) = read_capped(path) else {
            return;
        };
        let Some(base) = path_to_file_uri(path) else {
            return;
        };
        let file = self.read.len();
        self.parse(&text, &base, file);
    }

    /// Reads Turtle `text` as if from a file at `base` (a `file:` URI); `file` names its
    /// blank nodes apart from other files'.
    pub(crate) fn parse(&mut self, text: &[u8], base: &str, file: usize) {
        let Ok(parser) = TurtleParser::new().lenient().with_base_iri(base) else {
            return;
        };
        for triple in parser.for_slice(text).flatten() {
            let subject = match triple.subject {
                NamedOrBlankNode::NamedNode(node) => Node::Uri(node.into_string()),
                NamedOrBlankNode::BlankNode(node) => {
                    Node::Blank(format!("{file}:{}", node.as_str()))
                }
            };
            let object = match triple.object {
                Term::NamedNode(node) => Node::Uri(node.into_string()),
                Term::BlankNode(node) => Node::Blank(format!("{file}:{}", node.as_str())),
                Term::Literal(literal) => Node::Literal(
                    literal.value().to_owned(),
                    literal.datatype().as_str().to_owned(),
                ),
            };
            self.add(subject, triple.predicate.into_string(), object);
        }
    }

    fn add(&mut self, subject: Node, predicate: String, object: Node) {
        let at = self.statements.len();
        self.by_subject.entry(subject.clone()).or_default().push(at);
        self.by_object
            .entry(predicate.clone())
            .or_default()
            .entry(object.clone())
            .or_default()
            .push(at);
        self.statements.push((subject, predicate, object));
    }

    /// `subject`'s statements: predicate and object.
    fn of<'a>(&'a self, subject: &Node) -> impl Iterator<Item = (&'a str, &'a Node)> + use<'a> {
        self.by_subject
            .get(subject)
            .into_iter()
            .flatten()
            .filter_map(|at| self.statements.get(*at))
            .map(|(_, p, o)| (p.as_str(), o))
    }

    /// What `subject` says with `predicate`, in the order read.
    pub(crate) fn objects<'a>(
        &'a self,
        subject: &'a Node,
        predicate: &'a str,
    ) -> impl Iterator<Item = &'a Node> + 'a {
        self.of(subject)
            .filter(move |(p, _)| *p == predicate)
            .map(|(_, o)| o)
    }

    /// Everything `subject` says: each predicate and object, in the order read.
    pub(crate) fn about<'a>(
        &'a self,
        subject: &'a Node,
    ) -> impl Iterator<Item = (&'a str, &'a Node)> + 'a {
        self.of(subject)
    }

    /// The first thing `subject` says with `predicate`.
    pub(crate) fn object(&self, subject: &Node, predicate: &str) -> Option<&Node> {
        self.of(subject)
            .find(|(p, _)| *p == predicate)
            .map(|(_, o)| o)
    }

    /// What says `object` with `predicate`.
    pub(crate) fn subjects<'a>(
        &'a self,
        predicate: &'a str,
        object: &'a Node,
    ) -> impl Iterator<Item = &'a Node> + 'a {
        self.by_object
            .get(predicate)
            .and_then(|objects| objects.get(object))
            .into_iter()
            .flatten()
            .filter_map(|at| self.statements.get(*at))
            .map(|(s, _, _)| s)
    }

    /// Whether `subject` says `predicate` `object`.
    pub(crate) fn says(&self, subject: &Node, predicate: &str, object: &Node) -> bool {
        self.objects(subject, predicate).any(|o| o == object)
    }
}

fn read_capped(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let mut text = Vec::new();
    file.take(MAX_FILE + 1).read_to_end(&mut text)?;
    if text.len() as u64 > MAX_FILE {
        return Err(std::io::ErrorKind::FileTooLarge.into());
    }
    Ok(text)
}

/// `path` (absolute) as a `file:` URI, with what URIs can't hold escaped.
pub(crate) fn path_to_file_uri(path: &Path) -> Option<String> {
    let text = path.to_str()?.replace('\\', "/");
    let mut uri = String::from("file://");
    if !text.starts_with('/') {
        // `C:/...`: a path with a drive letter.
        uri.push('/');
    }
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' | b':' => {
                uri.push(byte as char)
            }
            other => uri.push_str(&format!("%{other:02X}")),
        }
    }
    Some(uri)
}

/// A `file:` URI as a path (`None` for any other URI, or escapes that aren't UTF-8).
pub(crate) fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    // A host part other than none or `localhost` names another machine.
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    let mut bytes = Vec::with_capacity(rest.len());
    let mut at = rest.as_bytes().iter();
    while let Some(&byte) = at.next() {
        if byte == b'%' {
            let high = (*at.next()? as char).to_digit(16)?;
            let low = (*at.next()? as char).to_digit(16)?;
            bytes.push((high * 16 + low) as u8);
        } else {
            bytes.push(byte);
        }
    }
    let text = String::from_utf8(bytes).ok()?;
    // Two separators at the start name a machine on the network (`//server/share`).
    if text.starts_with("//") || text.starts_with("/\\") {
        return None;
    }
    // `/C:/...` on Windows is `C:/...`.
    let drive = text.len() > 2 && text.as_bytes()[2] == b':';
    Some(PathBuf::from(if drive { &text[1..] } else { &text[..] }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_names_are_the_files_and_blank_nodes_stay_apart() {
        let mut store = Store::default();
        let ttl = br#"
            @prefix lv2: <http://lv2plug.in/ns/lv2core#> .
            <urn:amp> lv2:port [ lv2:index 0 ] ; <http://www.w3.org/2000/01/rdf-schema#seeAlso> <amp.ttl> .
        "#;
        store.parse(ttl, "file:///plugins/amp.lv2/manifest.ttl", 1);
        store.parse(
            b"<urn:other> <http://lv2plug.in/ns/lv2core#port> [ <http://lv2plug.in/ns/lv2core#index> 0 ] .",
            "file:///plugins/other.lv2/manifest.ttl",
            2,
        );
        let amp = Node::Uri("urn:amp".into());
        assert_eq!(
            store
                .object(&amp, "http://www.w3.org/2000/01/rdf-schema#seeAlso")
                .and_then(Node::uri),
            Some("file:///plugins/amp.lv2/amp.ttl")
        );
        let port = store
            .object(&amp, "http://lv2plug.in/ns/lv2core#port")
            .unwrap()
            .clone();
        let other = store
            .object(
                &Node::Uri("urn:other".into()),
                "http://lv2plug.in/ns/lv2core#port",
            )
            .unwrap();
        assert_ne!(&port, other, "each file's blank nodes are its own");
        assert_eq!(
            store
                .object(&port, "http://lv2plug.in/ns/lv2core#index")
                .and_then(Node::number),
            Some(0.0)
        );
    }

    #[test]
    fn file_uris_round_trip_with_spaces_and_drive_letters() {
        let path = Path::new("/Library/Audio/Plug-Ins/LV2/My Amp.lv2/amp.so");
        let uri = path_to_file_uri(path).unwrap();
        assert_eq!(
            uri,
            "file:///Library/Audio/Plug-Ins/LV2/My%20Amp.lv2/amp.so"
        );
        assert_eq!(file_uri_to_path(&uri).unwrap(), path);
        assert_eq!(
            file_uri_to_path("file:///C:/Program%20Files/Common%20Files/LV2/amp.lv2/amp.dll")
                .unwrap(),
            Path::new("C:/Program Files/Common Files/LV2/amp.lv2/amp.dll")
        );
        assert_eq!(
            file_uri_to_path("file://localhost/usr/lib/lv2/a.lv2/a.so").unwrap(),
            Path::new("/usr/lib/lv2/a.lv2/a.so")
        );
        assert_eq!(file_uri_to_path("file://server/share/a.so"), None);
        assert_eq!(file_uri_to_path("file:////server/share/a.ttl"), None);
        assert_eq!(file_uri_to_path("file:///%5C%5Cserver/share/a.ttl"), None);
        assert_eq!(file_uri_to_path("file:///%2F%2Fserver/share/a.ttl"), None);
        assert_eq!(file_uri_to_path("http://example.com/a.so"), None);
        assert_eq!(file_uri_to_path("file:///a%2"), None);
    }
}
