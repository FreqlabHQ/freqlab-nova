//! Port and group symbols: C identifiers, unique within a plugin, and stable once released.

use std::collections::HashSet;

/// The fixed ports' symbols, which no other port may take.
pub(crate) const FIXED: [&str; 5] = ["control", "notify", "latency", "enabled", "freeWheeling"];

/// Hands out unique symbols in the order ports are numbered. A parameter's symbol comes
/// from its key and, the order being append-only, never changes once released.
#[derive(Clone)]
pub(crate) struct Symbols {
    taken: HashSet<String>,
}

impl Symbols {
    /// Symbols for ports: the fixed ports' are taken.
    pub(crate) fn new() -> Self {
        Self {
            taken: FIXED.iter().map(|symbol| symbol.to_string()).collect(),
        }
    }

    /// Symbols for port groups: none taken yet.
    pub(crate) fn empty() -> Self {
        Self {
            taken: HashSet::new(),
        }
    }

    /// A symbol made from `name`: anything but ASCII letters, digits and `_` becomes `_`,
    /// a leading digit gets `p_` in front, and a symbol already taken gets `_2`, `_3`, ...
    pub(crate) fn take(&mut self, name: &str) -> String {
        let mut base: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if base.is_empty() {
            base.push('p');
        }
        if base.starts_with(|c: char| c.is_ascii_digit()) {
            base.insert_str(0, "p_");
        }
        let mut symbol = base.clone();
        let mut next = 2;
        while !self.taken.insert(symbol.clone()) {
            symbol = format!("{base}_{next}");
            next += 1;
        }
        symbol
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_become_unique_identifiers() {
        let mut symbols = Symbols::new();
        assert_eq!(symbols.take("osc.level"), "osc_level");
        assert_eq!(symbols.take("osc-level"), "osc_level_2");
        assert_eq!(symbols.take("3band"), "p_3band");
        assert_eq!(symbols.take("latency"), "latency_2");
        assert_eq!(symbols.take(""), "p");
    }
}
