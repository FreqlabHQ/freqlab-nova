//! Property lists: the `Info.plist` of every macOS and iOS bundle Nova writes, and the
//! entitlements it signs with. Each bundle describes itself as a [`Dict`]; the XML, and
//! the escaping of text from plugin.toml, is written here once.

/// A property list value.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Value {
    String(String),
    Integer(u64),
    Bool(bool),
    Array(Vec<Value>),
    Dict(Dict),
}

/// A property list dictionary, written in the order its keys were added.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Dict(Vec<(Key, Value)>);

/// A key: a literal, or text from plugin.toml.
type Key = std::borrow::Cow<'static, str>;

impl Dict {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn string(self, key: impl Into<Key>, value: impl Into<String>) -> Self {
        self.value(key, Value::String(value.into()))
    }

    pub(crate) fn integer(self, key: impl Into<Key>, value: u64) -> Self {
        self.value(key, Value::Integer(value))
    }

    pub(crate) fn bool(self, key: impl Into<Key>, value: bool) -> Self {
        self.value(key, Value::Bool(value))
    }

    pub(crate) fn strings<S: Into<String>>(
        self,
        key: impl Into<Key>,
        values: impl IntoIterator<Item = S>,
    ) -> Self {
        let values = values
            .into_iter()
            .map(|value| Value::String(value.into()))
            .collect();
        self.value(key, Value::Array(values))
    }

    pub(crate) fn integers(
        self,
        key: impl Into<Key>,
        values: impl IntoIterator<Item = u64>,
    ) -> Self {
        self.value(
            key,
            Value::Array(values.into_iter().map(Value::Integer).collect()),
        )
    }

    pub(crate) fn dicts(self, key: impl Into<Key>, values: impl IntoIterator<Item = Dict>) -> Self {
        self.value(
            key,
            Value::Array(values.into_iter().map(Value::Dict).collect()),
        )
    }

    pub(crate) fn dict(self, key: impl Into<Key>, value: Dict) -> Self {
        self.value(key, Value::Dict(value))
    }

    /// Adds what `add` adds when `condition` holds.
    pub(crate) fn when(self, condition: bool, add: impl FnOnce(Self) -> Self) -> Self {
        if condition { add(self) } else { self }
    }

    fn value(mut self, key: impl Into<Key>, value: Value) -> Self {
        self.0.push((key.into(), value));
        self
    }

    /// The dictionary as a property list file.
    pub(crate) fn to_document(&self) -> String {
        let mut out = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n",
        );
        write_dict(&mut out, self, 1);
        out.push_str("</plist>\n");
        out
    }
}

fn write_dict(out: &mut String, dict: &Dict, depth: usize) {
    let indent = "  ".repeat(depth);
    if dict.0.is_empty() {
        out.push_str(&format!("{indent}<dict/>\n"));
        return;
    }
    out.push_str(&format!("{indent}<dict>\n"));
    for (key, value) in &dict.0 {
        out.push_str(&format!("{indent}  <key>{}</key>\n", xml_text(key)));
        write_value(out, value, depth + 1);
    }
    out.push_str(&format!("{indent}</dict>\n"));
}

fn write_value(out: &mut String, value: &Value, depth: usize) {
    let indent = "  ".repeat(depth);
    match value {
        Value::String(text) => {
            out.push_str(&format!("{indent}<string>{}</string>\n", xml_text(text)))
        }
        Value::Integer(number) => out.push_str(&format!("{indent}<integer>{number}</integer>\n")),
        Value::Bool(true) => out.push_str(&format!("{indent}<true/>\n")),
        Value::Bool(false) => out.push_str(&format!("{indent}<false/>\n")),
        Value::Array(values) => {
            out.push_str(&format!("{indent}<array>\n"));
            for value in values {
                write_value(out, value, depth + 1);
            }
            out.push_str(&format!("{indent}</array>\n"));
        }
        Value::Dict(dict) => write_dict(out, dict, depth),
    }
}

/// Escapes text for an XML element: a plugin called "Tone & Drive" would otherwise make
/// the property list unreadable.
fn xml_text(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_escaped_and_every_kind_of_value_is_written() {
        let document = Dict::new()
            .string("Name", "Tone & Drive <2>")
            .integer("Version", 65536)
            .bool("Sandboxed", true)
            .strings("Tags", ["Effect"])
            .integers("Devices", [1, 2])
            .dict("Empty", Dict::new())
            .dicts("Parts", [Dict::new().bool("Off", false)])
            .when(false, |dict| dict.string("Never", "x"))
            .to_document();
        assert_eq!(
            document,
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
  <dict>
    <key>Name</key>
    <string>Tone &amp; Drive &lt;2&gt;</string>
    <key>Version</key>
    <integer>65536</integer>
    <key>Sandboxed</key>
    <true/>
    <key>Tags</key>
    <array>
      <string>Effect</string>
    </array>
    <key>Devices</key>
    <array>
      <integer>1</integer>
      <integer>2</integer>
    </array>
    <key>Empty</key>
    <dict/>
    <key>Parts</key>
    <array>
      <dict>
        <key>Off</key>
        <false/>
      </dict>
    </array>
  </dict>
</plist>
"#
        );
    }

    /// Apple's own reader accepts what is written.
    #[cfg(target_os = "macos")]
    #[test]
    fn plutil_reads_a_written_document() {
        let path = std::env::temp_dir().join(format!("nova-plist-{}.plist", std::process::id()));
        let document = Dict::new()
            .string("CFBundleName", "Tone & Drive")
            .dicts("AudioComponents", [Dict::new().integer("version", 1)])
            .to_document();
        std::fs::write(&path, document).unwrap();
        let lint = std::process::Command::new("plutil")
            .arg("-lint")
            .arg(&path)
            .output()
            .unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(
            lint.status.success(),
            "{}",
            String::from_utf8_lossy(&lint.stdout)
        );
    }
}
