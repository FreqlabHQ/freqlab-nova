//! Reading the C headers the backend mirrors, for the tests that hold the mirrors to them.

use std::collections::BTreeMap;

/// A header with comments removed and whitespace runs collapsed, so a declaration reads the
/// same however clang-format wrapped it.
pub(crate) fn declarations(header: &str) -> String {
    let code: String = header
        .lines()
        .map(|line| line.split("//").next().unwrap_or_default())
        .collect::<Vec<_>>()
        .join(" ");
    code.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Every `static const CLAP_CONSTEXPR char NAME[] = "value";` of the declarations.
pub(crate) fn strings(declarations: &str) -> BTreeMap<&str, &str> {
    declarations
        .split("static const CLAP_CONSTEXPR char ")
        .skip(1)
        .map(|rest| {
            let (name, rest) = rest.split_once("[] = \"").expect("a string constant");
            let (value, _) = rest.split_once('"').expect("a closing quote");
            (name, value)
        })
        .collect()
}
