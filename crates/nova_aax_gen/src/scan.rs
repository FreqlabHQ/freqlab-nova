//! A scanner for the shape of the AAX interface headers: classes made of pure virtual
//! methods (the ACF interfaces, and the few plain C++ classes with a virtual destructor
//! that also cross the boundary) and the `DEFINE_ACFUID(...)` identifiers.
//!
//! It is not a C++ parser. It reads what those headers are made of: comments,
//! preprocessor lines, `class Name : public Base { ... };` with one `virtual` declaration
//! per method, forward declarations, and the UID macro. Anything else at the top level is
//! skipped. A declaration it can't read is an error naming the header and the method, so
//! a new SDK that changes shape fails the build instead of producing a wrong vtable. That
//! includes the two shapes that would shift every later slot without a trace: a virtual
//! method with a body or without `= 0` in an interface, and a conditional directive
//! inside one.

use std::fmt;

use crate::GenError;

/// A C or C++ type as written in a declaration, reduced to what an ABI needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CType {
    /// The named type with qualifiers removed: `int32_t`, `AAX_IString`, `unsigned char`,
    /// `AAX_IDma::EMode`.
    pub(crate) base: String,
    /// Whether the named type itself is `const`.
    pub(crate) base_const: bool,
    /// Indirections from the inside out: each `*`, `&` or array suffix, and whether the
    /// pointer itself is `const`. References and arrays are pointers at the ABI.
    pub(crate) indirections: Vec<Indirection>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Indirection {
    /// The level this indirection points at is `const` (`const T *` or `T * const *`).
    pub(crate) to_const: bool,
}

impl CType {
    pub(crate) fn is_void(&self) -> bool {
        self.base == "void" && self.indirections.is_empty()
    }
}

impl fmt::Display for CType {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.base_const {
            formatter.write_str("const ")?;
        }
        formatter.write_str(&self.base)?;
        for _ in &self.indirections {
            formatter.write_str("*")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Param {
    pub(crate) name: Option<String>,
    pub(crate) ty: CType,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MethodKind {
    /// A pure virtual method.
    Pure,
    /// A virtual destructor (it takes ABI-specific vtable slots).
    Destructor,
    /// A virtual method that isn't pure. It takes a slot the scanner can't place, so a
    /// class that has one is never emitted: with pure methods beside it, it is an error.
    Defined,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Method {
    /// The method's name; `operator=` for assignment operators.
    pub(crate) name: String,
    pub(crate) kind: MethodKind,
    pub(crate) ret: CType,
    pub(crate) params: Vec<Param>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Class {
    pub(crate) name: String,
    pub(crate) base: Option<String>,
    /// The class's own virtual members, in declaration order (inherited ones excluded).
    pub(crate) methods: Vec<Method>,
}

/// `DEFINE_ACFUID(type, name, l, w1, w2, b1, ..., b8)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Uid {
    pub(crate) ty: String,
    pub(crate) name: String,
    pub(crate) data1: u32,
    pub(crate) data2: u16,
    pub(crate) data3: u16,
    pub(crate) data4: [u8; 8],
}

/// What one header declares.
#[derive(Debug, Default)]
pub(crate) struct Header {
    pub(crate) classes: Vec<Class>,
    pub(crate) uids: Vec<Uid>,
    /// `class Name;` forward declarations.
    pub(crate) forward_classes: Vec<String>,
}

/// Calling-convention and export macros that may sit between a return type and a method
/// name; they expand to nothing that changes the vtable on the targets AAX supports
/// (64-bit only, where `__stdcall` is ignored).
const IGNORED_MACROS: &[&str] = &[
    "ACFMETHODCALLTYPE",
    "ACFAPICALLTYPE",
    "ACFMETHODVCALLTYPE",
    "AAX_CALLBACK",
    "AAX_OVERRIDE",
    "AAX_FINAL",
    "__stdcall",
    "__cdecl",
    "BEGIN_ACFINTERFACE",
    "END_ACFINTERFACE",
];

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Ident(String),
    Number(String),
    Punct(&'static str),
    /// String and character literals: kept only so they are never mistaken for code.
    Literal,
    /// Where a conditional preprocessor directive stood ([`CONDITIONAL_MARK`]).
    Conditional,
}

impl Token {
    fn is_punct(&self, punct: &str) -> bool {
        matches!(self, Token::Punct(p) if *p == punct)
    }

    fn ident(&self) -> Option<&str> {
        match self {
            Token::Ident(ident) => Some(ident),
            _ => None,
        }
    }
}

/// Comments removed, string literals kept intact, newlines kept so preprocessor lines
/// stay recognisable.
fn strip_comments(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index += 2;
                while index < bytes.len()
                    && !(bytes[index] == b'*' && bytes.get(index + 1) == Some(&b'/'))
                {
                    if bytes[index] == b'\n' {
                        out.push('\n');
                    }
                    index += 1;
                }
                index += 2;
                out.push(' ');
            }
            quote @ (b'"' | b'\'') => {
                let start = index;
                index += 1;
                while index < bytes.len() && bytes[index] != quote {
                    if bytes[index] == b'\\' {
                        index += 1;
                    }
                    index += 1;
                }
                index += 1;
                out.push_str(&source[start..index.min(bytes.len())]);
            }
            _ => {
                let character = source[index..].chars().next().unwrap_or(' ');
                out.push(character);
                index += character.len_utf8();
            }
        }
    }
    out
}

/// Stands in for a conditional directive in the stripped source. A control character no
/// header contains outside a literal.
const CONDITIONAL_MARK: char = '\u{1}';

/// Preprocessor lines (and their continuations) removed. A conditional directive leaves
/// [`CONDITIONAL_MARK`] behind: the scanner reads both arms of a conditional, which is
/// only harmless outside the classes it emits.
fn strip_preprocessor(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut continuing = false;
    for line in source.lines() {
        let start = line.trim_start();
        let directive = continuing || start.starts_with('#');
        if !continuing && is_conditional(start) {
            out.push(CONDITIONAL_MARK);
        }
        continuing = directive && line.trim_end().ends_with('\\');
        if !directive {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

/// Whether a directive line opens or switches a conditional (`#if`, `#ifdef`, `#ifndef`,
/// `#elif`, `#else`).
fn is_conditional(line: &str) -> bool {
    let Some(directive) = line.strip_prefix('#') else {
        return false;
    };
    let word: String = directive
        .trim_start()
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect();
    matches!(word.as_str(), "if" | "ifdef" | "ifndef" | "elif" | "else")
}

const PUNCTUATION: &[&str] = &[
    "::", "(", ")", "{", "}", "[", "]", "<", ">", ";", ",", "*", "&", "=", "~", ":", "+", "-", "|",
    "/", "!", ".", "?", "%", "^",
];

fn tokenize(source: &str) -> Vec<Token> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte.is_ascii_whitespace() {
            index += 1;
        } else if byte == CONDITIONAL_MARK as u8 {
            tokens.push(Token::Conditional);
            index += 1;
        } else if byte.is_ascii_alphabetic() || byte == b'_' {
            let start = index;
            while index < bytes.len()
                && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
            {
                index += 1;
            }
            tokens.push(Token::Ident(source[start..index].to_string()));
        } else if byte.is_ascii_digit() {
            let start = index;
            while index < bytes.len()
                && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'.')
            {
                index += 1;
            }
            tokens.push(Token::Number(source[start..index].to_string()));
        } else if byte == b'"' || byte == b'\'' {
            index += 1;
            while index < bytes.len() && bytes[index] != byte {
                if bytes[index] == b'\\' {
                    index += 1;
                }
                index += 1;
            }
            index += 1;
            tokens.push(Token::Literal);
        } else if let Some(punct) = PUNCTUATION
            .iter()
            .find(|punct| source[index..].starts_with(**punct))
        {
            tokens.push(Token::Punct(punct));
            index += punct.len();
        } else {
            // `@`, `$`, `\` and the like appear in no declaration the scanner reads: the
            // statement holding one is skipped anyway, so the character is too.
            index += source[index..].chars().next().map_or(1, char::len_utf8);
        }
    }
    tokens
}

/// Scans one header. `file` names it in errors.
pub(crate) fn scan_header(file: &str, source: &str) -> Result<Header, GenError> {
    let cleaned = strip_preprocessor(&strip_comments(source));
    let tokens = tokenize(&cleaned);
    let mut header = Header::default();
    let mut index = 0;
    while index < tokens.len() {
        match tokens[index].ident() {
            Some("template") => {
                // A template is not an interface; skip its declaration.
                index = skip_declaration(&tokens, index);
            }
            Some("class" | "struct") => {
                index = scan_class(file, &tokens, index, &mut header)?;
            }
            Some("DEFINE_ACFUID") if tokens.get(index + 1).is_some_and(|t| t.is_punct("(")) => {
                let close = matching(&tokens, index + 1, "(", ")").ok_or_else(|| {
                    GenError::header(file, "DEFINE_ACFUID without a closing parenthesis")
                })?;
                header
                    .uids
                    .push(parse_uid(file, &tokens[index + 2..close])?);
                index = close + 1;
            }
            _ => index += 1,
        }
    }
    Ok(header)
}

/// The index of the token closing the bracket opened at `open`.
fn matching(tokens: &[Token], open: usize, opening: &str, closing: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (index, token) in tokens.iter().enumerate().skip(open) {
        if token.is_punct(opening) {
            depth += 1;
        } else if token.is_punct(closing) {
            depth -= 1;
            if depth == 0 {
                return Some(index);
            }
        }
    }
    None
}

/// The index after the `;` (or the closing brace of a body) ending the declaration that
/// starts at `start`.
fn skip_declaration(tokens: &[Token], start: usize) -> usize {
    let mut index = start;
    while index < tokens.len() {
        if tokens[index].is_punct(";") {
            return index + 1;
        }
        if tokens[index].is_punct("{") {
            let close = matching(tokens, index, "{", "}").unwrap_or(tokens.len() - 1);
            index = close + 1;
            if tokens.get(index).is_some_and(|t| t.is_punct(";")) {
                index += 1;
            }
            return index;
        }
        index += 1;
    }
    index
}

fn scan_class(
    file: &str,
    tokens: &[Token],
    start: usize,
    header: &mut Header,
) -> Result<usize, GenError> {
    let Some(name) = tokens.get(start + 1).and_then(Token::ident) else {
        return Ok(start + 1);
    };
    // `class Name;`: a forward declaration.
    if tokens.get(start + 2).is_some_and(|t| t.is_punct(";")) {
        header.forward_classes.push(name.to_string());
        return Ok(start + 3);
    }
    // Between the name and the body: macros (`ACFCOMBASE`) and the base clause.
    let mut index = start + 2;
    let mut base = None;
    while index < tokens.len() && !tokens[index].is_punct("{") {
        if tokens[index].is_punct(";") {
            // A variable or typedef of the class type, not a definition we read.
            return Ok(index + 1);
        }
        if tokens[index].is_punct(":") {
            let mut cursor = index + 1;
            while let Some(word) = tokens.get(cursor).and_then(Token::ident) {
                if matches!(word, "public" | "protected" | "private" | "virtual") {
                    cursor += 1;
                } else {
                    break;
                }
            }
            base = tokens
                .get(cursor)
                .and_then(Token::ident)
                .map(str::to_string);
            if tokens.get(cursor + 1).is_some_and(|t| t.is_punct(",")) {
                return Err(GenError::header(
                    file,
                    format!("{name} has more than one base class; AAX interfaces have one"),
                ));
            }
            index = cursor;
        }
        index += 1;
    }
    let Some(close) = matching(tokens, index, "{", "}") else {
        return Err(GenError::header(
            file,
            format!("{name} has no closing brace"),
        ));
    };
    let body = &tokens[index + 1..close];
    let methods = scan_members(file, name, body)?;
    // A class with a pure virtual method is an interface, and is emitted.
    if methods.iter().any(|method| method.kind == MethodKind::Pure) {
        if let Some(defined) = methods
            .iter()
            .find(|method| method.kind == MethodKind::Defined)
        {
            return Err(GenError::header(
                file,
                format!(
                    "{name}: virtual method {} is not pure, so its vtable slot can't be placed; the interfaces this scanner reads have only pure virtual methods",
                    defined.name
                ),
            ));
        }
        if body.contains(&Token::Conditional) {
            return Err(GenError::header(
                file,
                format!(
                    "{name} has a conditional preprocessor directive inside it, so its methods depend on the build; the interfaces this scanner reads have none"
                ),
            ));
        }
        header.classes.push(Class {
            name: name.to_string(),
            base,
            methods,
        });
    }
    let mut after = close + 1;
    if tokens.get(after).is_some_and(|t| t.is_punct(";")) {
        after += 1;
    }
    Ok(after)
}

/// The virtual members of a class body, in order.
fn scan_members(file: &str, class: &str, body: &[Token]) -> Result<Vec<Method>, GenError> {
    let mut methods = Vec::new();
    let mut index = 0;
    while index < body.len() {
        let token = &body[index];
        if token.ident() == Some("virtual") {
            let end = member_end(body, index);
            methods.push(parse_virtual(file, class, &body[index + 1..end.0])?);
            index = end.1;
        } else if token.is_punct("{") {
            // A nested type or inline body: not part of the vtable.
            index = matching(body, index, "{", "}").map_or(body.len(), |close| close + 1);
        } else if matches!(token.ident(), Some("class" | "struct" | "enum" | "union")) {
            index = skip_declaration(body, index);
        } else {
            index += 1;
        }
    }
    Ok(methods)
}

/// For a member starting at `start`: the end of its declaration (before `;` or a body)
/// and the index after it.
fn member_end(body: &[Token], start: usize) -> (usize, usize) {
    let mut depth = 0usize;
    let mut index = start;
    while index < body.len() {
        let token = &body[index];
        if token.is_punct("(") {
            depth += 1;
        } else if token.is_punct(")") {
            depth = depth.saturating_sub(1);
        } else if depth == 0 && token.is_punct(";") {
            return (index, index + 1);
        } else if depth == 0 && token.is_punct("{") {
            let close = matching(body, index, "{", "}").unwrap_or(body.len() - 1);
            let mut after = close + 1;
            if body.get(after).is_some_and(|t| t.is_punct(";")) {
                after += 1;
            }
            return (index, after);
        }
        index += 1;
    }
    (body.len(), body.len())
}

fn significant(tokens: &[Token]) -> Vec<Token> {
    tokens
        .iter()
        .filter(|token| {
            !token
                .ident()
                .is_some_and(|ident| IGNORED_MACROS.contains(&ident))
        })
        .cloned()
        .collect()
}

fn parse_virtual(file: &str, class: &str, decl: &[Token]) -> Result<Method, GenError> {
    let decl = significant(decl);
    let error = |what: &str| GenError::header(file, format!("{class}: {what}"));
    if decl.first().is_some_and(|t| t.is_punct("~")) {
        return Ok(Method {
            name: format!("~{class}"),
            kind: MethodKind::Destructor,
            ret: void(),
            params: Vec::new(),
        });
    }
    let open = decl
        .iter()
        .position(|t| t.is_punct("("))
        .ok_or_else(|| error("a virtual member without a parameter list"))?;
    let close =
        matching(&decl, open, "(", ")").ok_or_else(|| error("an unclosed parameter list"))?;
    // The name: `operator` followed by its symbol, or the last identifier.
    let (name, ret_end) = match decl.get(open.wrapping_sub(2)).and_then(Token::ident) {
        Some("operator") => {
            let symbol = match &decl[open - 1] {
                Token::Punct(punct) => *punct,
                _ => return Err(error("an operator this scanner doesn't read")),
            };
            (format!("operator{symbol}"), open - 2)
        }
        _ => {
            let name = decl
                .get(open.wrapping_sub(1))
                .and_then(Token::ident)
                .ok_or_else(|| error("a method without a name"))?;
            (name.to_string(), open - 1)
        }
    };
    let tail = &decl[close + 1..];
    let pure = tail
        .windows(2)
        .any(|pair| pair[0].is_punct("=") && matches!(&pair[1], Token::Number(n) if n == "0"));
    if !pure {
        // Its types are not read: only classes that are never emitted may have one.
        return Ok(Method {
            name,
            kind: MethodKind::Defined,
            ret: void(),
            params: Vec::new(),
        });
    }
    let ret = parse_type(&decl[..ret_end])
        .ok_or_else(|| error(&format!("{name}: a return type this scanner doesn't read")))?;
    let params = parse_params(&decl[open + 1..close]).ok_or_else(|| {
        error(&format!(
            "{name}: a parameter list this scanner doesn't read"
        ))
    })?;
    Ok(Method {
        name,
        kind: MethodKind::Pure,
        ret,
        params,
    })
}

fn void() -> CType {
    CType {
        base: "void".into(),
        base_const: false,
        indirections: Vec::new(),
    }
}

fn parse_params(tokens: &[Token]) -> Option<Vec<Param>> {
    if tokens.is_empty() || (tokens.len() == 1 && tokens[0].ident() == Some("void")) {
        return Some(Vec::new());
    }
    let mut params = Vec::new();
    let mut start = 0;
    let mut depth = 0usize;
    for index in 0..=tokens.len() {
        let at_end = index == tokens.len();
        if !at_end {
            if tokens[index].is_punct("(") || tokens[index].is_punct("<") {
                depth += 1;
            } else if tokens[index].is_punct(")") || tokens[index].is_punct(">") {
                depth = depth.saturating_sub(1);
            }
        }
        if at_end || (depth == 0 && tokens[index].is_punct(",")) {
            params.push(parse_param(&tokens[start..index])?);
            start = index + 1;
        }
    }
    Some(params)
}

fn parse_param(tokens: &[Token]) -> Option<Param> {
    // A default value is not part of the ABI.
    let tokens = match tokens.iter().position(|t| t.is_punct("=")) {
        Some(equals) => &tokens[..equals],
        None => tokens,
    };
    // `name[]` (with or without a size): a pointer.
    let (tokens, array) = match tokens.iter().position(|t| t.is_punct("[")) {
        Some(bracket) => (&tokens[..bracket], true),
        None => (tokens, false),
    };
    let named = tokens.len() >= 2
        && tokens.last().and_then(Token::ident).is_some()
        && !is_type_word(tokens.last()?.ident()?)
        && !tokens[tokens.len() - 2].is_punct("::");
    let (type_tokens, name) = if named {
        (
            &tokens[..tokens.len() - 1],
            tokens.last().and_then(Token::ident).map(str::to_string),
        )
    } else {
        (tokens, None)
    };
    let mut ty = parse_type(type_tokens)?;
    if array {
        ty.indirections.push(Indirection {
            to_const: ty.base_const && ty.indirections.is_empty(),
        });
    }
    Some(Param { name, ty })
}

/// Words that are part of a type, never a parameter name.
fn is_type_word(word: &str) -> bool {
    matches!(
        word,
        "const"
            | "unsigned"
            | "signed"
            | "int"
            | "char"
            | "short"
            | "long"
            | "void"
            | "bool"
            | "float"
            | "double"
    )
}

fn parse_type(tokens: &[Token]) -> Option<CType> {
    let mut words: Vec<String> = Vec::new();
    let mut base_const = false;
    let mut indirections: Vec<Indirection> = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        match &tokens[index] {
            Token::Ident(word) if word == "const" => {
                // `const` before any indirection qualifies the named type; after a `*`
                // it qualifies that pointer, which doesn't change the ABI.
                if indirections.is_empty() {
                    base_const = true;
                }
            }
            Token::Ident(word) if matches!(word.as_str(), "class" | "struct" | "enum") => {}
            Token::Ident(word) => {
                if !indirections.is_empty() {
                    return None;
                }
                if tokens.get(index + 1).is_some_and(|t| t.is_punct("::")) {
                    let next = tokens.get(index + 2).and_then(Token::ident)?;
                    words.push(format!("{word}::{next}"));
                    index += 2;
                } else {
                    words.push(word.clone());
                }
            }
            Token::Punct("*") | Token::Punct("&") => {
                let to_const = if indirections.is_empty() {
                    base_const
                } else {
                    // `T * const *`: the inner pointer is const.
                    tokens.get(index.wrapping_sub(1)).and_then(Token::ident) == Some("const")
                };
                indirections.push(Indirection { to_const });
            }
            _ => return None,
        }
        index += 1;
    }
    if words.is_empty() {
        return None;
    }
    Some(CType {
        base: words.join(" "),
        base_const,
        indirections,
    })
}

fn parse_number(token: &Token) -> Option<u64> {
    let Token::Number(text) = token else {
        return None;
    };
    let digits = text.trim_end_matches(['u', 'U', 'l', 'L']);
    if let Some(hex) = digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16).ok()
    } else {
        digits.parse().ok()
    }
}

fn parse_uid(file: &str, args: &[Token]) -> Result<Uid, GenError> {
    let parts: Vec<&[Token]> = args.split(|t| t.is_punct(",")).collect();
    let error = || GenError::header(file, "a DEFINE_ACFUID this scanner doesn't read");
    if parts.len() != 13 {
        return Err(error());
    }
    let word = |part: &[Token]| match part {
        [Token::Ident(word)] => Some(word.clone()),
        _ => None,
    };
    let number = |part: &[Token]| match part {
        [token] => parse_number(token),
        _ => None,
    };
    let ty = word(parts[0]).ok_or_else(error)?;
    let name = word(parts[1]).ok_or_else(error)?;
    let data1 = number(parts[2])
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(error)?;
    let data2 = number(parts[3])
        .and_then(|n| u16::try_from(n).ok())
        .ok_or_else(error)?;
    let data3 = number(parts[4])
        .and_then(|n| u16::try_from(n).ok())
        .ok_or_else(error)?;
    let mut data4 = [0u8; 8];
    for (byte, part) in data4.iter_mut().zip(&parts[5..]) {
        *byte = number(part)
            .and_then(|n| u8::try_from(n).ok())
            .ok_or_else(error)?;
    }
    Ok(Uid {
        ty,
        name,
        data1,
        data2,
        data3,
        data4,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Made-up headers in the shapes the scanner reads; nothing here comes from the SDK.

    #[test]
    fn interfaces_keep_their_methods_in_order_and_their_base() {
        let header = scan_header(
            "fixture.h",
            r#"
            #include "base.h"
            #define WIDGET_ID 5 \
                    + 1
            class IWidget; // forward
            /* A comment with virtual void Fake() = 0; inside */
            class IWidgetHost : public IBaseUnknown
            {
            public:
                virtual int32_t Count ( const char * inName ) const = 0;
                virtual void *	Pointer () = 0;
                virtual
                int32_t
                Many (
                    IWidget ** outWidgets, /* how many */ uint32_t inCount,
                    const float inValues[], double * ioScale = nullptr) = 0;
                void NotVirtual();
            };
            "#,
        )
        .unwrap();
        assert_eq!(header.forward_classes, ["IWidget"]);
        let class = &header.classes[0];
        assert_eq!(class.name, "IWidgetHost");
        assert_eq!(class.base.as_deref(), Some("IBaseUnknown"));
        let names: Vec<&str> = class.methods.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["Count", "Pointer", "Many"]);
        let many = &class.methods[2];
        assert_eq!(many.params.len(), 4);
        assert_eq!(many.params[0].ty.base, "IWidget");
        assert_eq!(many.params[0].ty.indirections.len(), 2);
        assert_eq!(many.params[2].name.as_deref(), Some("inValues"));
        assert!(many.params[2].ty.indirections[0].to_const);
        assert_eq!(many.params[3].name.as_deref(), Some("ioScale"));
        assert!(class.methods[1].ret.indirections.len() == 1);
    }

    #[test]
    fn destructors_operators_and_calling_conventions_are_read() {
        let header = scan_header(
            "fixture.h",
            r#"
            class IThing
            {
            public:
                virtual ~IThing () {}
                virtual uint32_t ACFMETHODCALLTYPE Size () const = 0;
                virtual IThing & operator=(const IThing & other) = 0;
                virtual IThing & operator=(const char * text) = 0;
            };
            "#,
        )
        .unwrap();
        let class = &header.classes[0];
        assert_eq!(class.methods[0].kind, MethodKind::Destructor);
        let names: Vec<&str> = class.methods.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["~IThing", "Size", "operator=", "operator="]);
        assert_eq!(class.methods[2].params[0].ty.base, "IThing");
        assert!(class.methods[2].params[0].ty.base_const);
    }

    #[test]
    fn uids_are_read_with_their_type() {
        let header = scan_header(
            "fixture.h",
            "DEFINE_ACFUID(myIID, IID_IWidget, 0x01020304, 0x0506, 0x0708, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F, 0x10);\n\
             DEFINE_ACFUID( myUID , NullID, 0L, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0 );",
        )
        .unwrap();
        assert_eq!(header.uids.len(), 2);
        let uid = &header.uids[0];
        assert_eq!(uid.ty, "myIID");
        assert_eq!(uid.name, "IID_IWidget");
        assert_eq!(uid.data1, 0x0102_0304);
        assert_eq!(uid.data2, 0x0506);
        assert_eq!(uid.data4, [9, 10, 11, 12, 13, 14, 15, 16]);
        assert_eq!(header.uids[1].data1, 0);
    }

    #[test]
    fn classes_without_pure_methods_and_templates_are_skipped() {
        let header = scan_header(
            "fixture.h",
            r#"
            template <typename T> class Holder { virtual void Get() = 0; };
            struct Plain { int32_t value; };
            class Concrete { public: virtual void Run() {} };
            "#,
        )
        .unwrap();
        assert!(header.classes.is_empty());
    }

    #[test]
    fn a_virtual_method_that_is_not_pure_in_an_interface_is_an_error() {
        for helper in ["virtual void Helper() { }", "virtual void Helper();"] {
            let error = scan_header(
                "fixture.h",
                &format!(
                    "class IThing {{ public: virtual void First() = 0; {helper} virtual void Last() = 0; }};"
                ),
            )
            .unwrap_err();
            assert_eq!(error.kind(), crate::GenErrorKind::Scan);
            let message = error.to_string();
            assert!(
                message.contains("IThing") && message.contains("Helper"),
                "{message}"
            );
        }
    }

    #[test]
    fn a_conditional_directive_inside_an_interface_is_an_error() {
        for directive in [
            "#if WIDGETS_V2",
            "#ifdef WIDGETS_V2",
            "#  ifndef WIDGETS_V1",
        ] {
            let error = scan_header(
                "fixture.h",
                &format!(
                    "class IWidget\n{{\npublic:\n    virtual void First() = 0;\n{directive}\n    virtual void Second() = 0;\n#endif\n}};\n"
                ),
            )
            .unwrap_err();
            assert!(
                error.to_string().contains("IWidget has a conditional"),
                "{error}"
            );
        }
    }

    #[test]
    fn conditionals_outside_interfaces_and_other_directives_inside_are_read_past() {
        let header = scan_header(
            "fixture.h",
            r#"
            #ifndef FIXTURE_H
            #define FIXTURE_H
            #ifdef __cplusplus
            class IWidget
            {
            public:
            #pragma mark Methods
                virtual void First() = 0;
            };
            #else
            struct Plain { int value; };
            #endif
            #endif
            "#,
        )
        .unwrap();
        assert_eq!(header.classes.len(), 1);
        assert_eq!(header.classes[0].methods.len(), 1);
    }

    #[test]
    fn a_second_base_class_is_an_error() {
        let error = scan_header(
            "fixture.h",
            "class IBoth : public IOne, public ITwo { virtual void Run() = 0; };",
        )
        .unwrap_err();
        assert!(error.to_string().contains("more than one base"));
    }
}
