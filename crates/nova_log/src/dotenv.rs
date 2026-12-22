//! A small `.env` parser shared by the debug log filter and the `nova` CLI.
//!
//! Supported: `KEY=value`, an optional `export ` prefix, blank lines, `#` comments on their
//! own line or after an unquoted value (` #`), and values in single or double quotes taken
//! literally. Not supported: escapes inside double quotes, `${VAR}` substitution and
//! values spanning several lines. Nova's `.env` holds paths and log filters, which need
//! none of these.

use std::fmt;

/// A line that isn't `KEY=value`, with its 1-based line number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DotenvError {
    /// The line's number, from 1.
    pub line: usize,
    /// What is wrong with it.
    pub reason: &'static str,
}

impl fmt::Display for DotenvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.reason)
    }
}

impl std::error::Error for DotenvError {}

/// Parses every assignment in order. A later assignment of the same key comes later in the
/// list; callers decide which wins.
///
/// # Errors
///
/// The first line that is neither blank, a comment nor an assignment, with its number.
pub fn parse(content: &str) -> Result<Vec<(String, String)>, DotenvError> {
    content
        .lines()
        .enumerate()
        .filter_map(|(index, line)| {
            parse_line(line).map(|entry| {
                entry.map_err(|reason| DotenvError {
                    line: index + 1,
                    reason,
                })
            })
        })
        .collect()
}

/// Like [`parse`], but skips lines it can't read instead of failing.
pub fn parse_lenient(content: &str) -> impl Iterator<Item = (String, String)> + '_ {
    content.lines().filter_map(|line| parse_line(line)?.ok())
}

/// `None` for blank and comment lines.
fn parse_line(line: &str) -> Option<Result<(String, String), &'static str>> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
    let Some((key, value)) = line.split_once('=') else {
        return Some(Err("expected KEY=value"));
    };
    let key = key.trim();
    let valid_key = key
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
    if !valid_key {
        return Some(Err("the key must be letters, digits, `_` or `.`"));
    }
    Some(parse_value(value.trim()).map(|value| (key.to_string(), value)))
}

fn parse_value(value: &str) -> Result<String, &'static str> {
    for quote in ['"', '\''] {
        if let Some(rest) = value.strip_prefix(quote) {
            let Some(end) = rest.find(quote) else {
                return Err("unterminated quote");
            };
            let trailing = rest[end + 1..].trim_start();
            if !trailing.is_empty() && !trailing.starts_with('#') {
                return Err("text after the closing quote");
            }
            return Ok(rest[..end].to_string());
        }
    }
    Ok(value
        .split_once(" #")
        .map_or(value, |(value, _)| value.trim_end())
        .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(key: &str, value: &str) -> (String, String) {
        (key.to_string(), value.to_string())
    }

    #[test]
    fn reads_assignments_quotes_and_comments() {
        let content = r#"
# AAX paths
AAX_SDK_ROOT=/opt/aax sdk
export RUST_LOG="nova_gain=debug,nova_log=trace" # comment
QUOTED='a # not a comment'
EMPTY=
TRAILING=value # comment
"#;
        assert_eq!(
            parse(content).unwrap(),
            vec![
                pair("AAX_SDK_ROOT", "/opt/aax sdk"),
                pair("RUST_LOG", "nova_gain=debug,nova_log=trace"),
                pair("QUOTED", "a # not a comment"),
                pair("EMPTY", ""),
                pair("TRAILING", "value"),
            ]
        );
    }

    #[test]
    fn malformed_lines_name_their_line_number() {
        assert_eq!(
            parse("A=1\nnot an assignment\n").unwrap_err(),
            DotenvError {
                line: 2,
                reason: "expected KEY=value"
            }
        );
        assert_eq!(parse("A=\"open").unwrap_err().reason, "unterminated quote");
        assert_eq!(
            parse("A='x' y").unwrap_err().reason,
            "text after the closing quote"
        );
        assert!(parse("1A=x").is_err());
        assert!(parse("A B=x").is_err());
        assert!(parse("=x").is_err());
    }

    #[test]
    fn the_lenient_parser_skips_what_it_cant_read() {
        let entries: Vec<_> = parse_lenient("junk\nA=1\nB=\"open\nC=3").collect();
        assert_eq!(entries, vec![pair("A", "1"), pair("C", "3")]);
    }
}
