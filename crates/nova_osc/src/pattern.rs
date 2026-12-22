//! OSC 1.0 address pattern matching: `?`, `*`, `[abc]`, `[a-z]`, `[!abc]` and
//! `{foo,bar}`, part by part between the `/`s.
//!
//! Patterns arrive from the network and are matched on the audio thread, so a match has
//! a fixed worst case: it never allocates, it recurses at most [`MAX_NESTING`] levels
//! (one per `*` or `{}` in a part), and it gives up (no match) once it has examined
//! [`MAX_STEPS`] bytes of pattern, counting every byte it rereads while backtracking, so
//! a hostile pattern such as `/*a*a*a*a*b` or `/{,}{,}{,}{,}x` costs no more than any
//! other. Real patterns finish in a few dozen steps. A pattern with no wildcards is
//! compared directly and has no limit.
//! OSC addresses are ASCII; `?` and sets compare bytes.

/// Wildcards (`*` or `{}`) per part that the matcher will follow; a pattern with more
/// never matches.
pub const MAX_NESTING: u32 = 16;
/// Pattern bytes examined, rereads included, after which a match is abandoned (no
/// match). The cost of one [`matches()`] call is at most this many byte comparisons, plus
/// one pass over each string.
pub const MAX_STEPS: u32 = 2_048;

/// Whether the address pattern `pattern` (from an incoming message) matches the
/// concrete address `address` (a method of the receiver, e.g. `/filter/1/cutoff`).
///
/// Both must start with `/` and have the same number of parts. A malformed pattern (an
/// unterminated `[` or `{`) matches nothing.
pub fn matches(pattern: &str, address: &str) -> bool {
    let mut budget = MAX_STEPS;
    matches_within(pattern, address, &mut budget)
}

fn matches_within(pattern: &str, address: &str, budget: &mut u32) -> bool {
    if !has_wildcards(pattern) {
        return pattern.starts_with('/') && pattern == address;
    }
    let (Some(pattern), Some(address)) = (pattern.strip_prefix('/'), address.strip_prefix('/'))
    else {
        return false;
    };
    let mut pattern_parts = pattern.split('/');
    let mut address_parts = address.split('/');
    loop {
        match (pattern_parts.next(), address_parts.next()) {
            (None, None) => return true,
            (Some(p), Some(a)) => {
                if !match_part(p.as_bytes(), a.as_bytes(), budget, 0) {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

/// Whether `address` contains any pattern characters (`?*[]{}`).
pub fn has_wildcards(address: &str) -> bool {
    address
        .bytes()
        .any(|b| matches!(b, b'?' | b'*' | b'[' | b']' | b'{' | b'}'))
}

/// Whether `address` is a valid concrete OSC address for a method: it starts with `/`,
/// and its parts are non-empty printable ASCII without space, `#`, `,` or pattern
/// characters.
pub fn is_valid_address(address: &str) -> bool {
    let Some(rest) = address.strip_prefix('/') else {
        return false;
    };
    rest.split('/').all(|part| {
        !part.is_empty()
            && part.bytes().all(|b| {
                b.is_ascii_graphic()
                    && !matches!(b, b'#' | b',' | b'?' | b'*' | b'[' | b']' | b'{' | b'}')
            })
    })
}

/// Takes `bytes` steps from the budget; false (and an empty budget) when it runs out.
fn spend(budget: &mut u32, bytes: usize) -> bool {
    match u32::try_from(bytes)
        .ok()
        .and_then(|cost| budget.checked_sub(cost))
    {
        Some(left) => {
            *budget = left;
            true
        }
        None => {
            *budget = 0;
            false
        }
    }
}

/// Every pattern byte looked at is paid for before it is read, so the budget bounds the
/// work whatever the pattern's shape: a run of `*`, a set and a group of alternatives
/// each cost their length every time backtracking returns to them.
fn match_part(p: &[u8], s: &[u8], budget: &mut u32, depth: u32) -> bool {
    let (mut pi, mut si) = (0, 0);
    loop {
        let Some(&token) = p.get(pi) else {
            return si == s.len();
        };
        match token {
            b'*' => {
                let run = p[pi..].iter().take_while(|&&b| b == b'*').count();
                if !spend(budget, run) {
                    return false;
                }
                pi += run;
                if pi == p.len() {
                    return true;
                }
                if depth >= MAX_NESTING {
                    return false;
                }
                return first_within_budget(si..=s.len(), budget, |k, budget| {
                    match_part(&p[pi..], &s[k..], budget, depth + 1)
                });
            }
            b'?' => {
                if !spend(budget, 1) || si >= s.len() {
                    return false;
                }
                pi += 1;
                si += 1;
            }
            b'[' => {
                let Some(close) = closing(&p[pi + 1..], b']', budget) else {
                    return false;
                };
                let set = &p[pi + 1..pi + 1 + close];
                let Some(&c) = s.get(si) else {
                    return false;
                };
                if !set_contains(set, c) {
                    return false;
                }
                pi += close + 2;
                si += 1;
            }
            b'{' => {
                let Some(close) = closing(&p[pi + 1..], b'}', budget) else {
                    return false;
                };
                if depth >= MAX_NESTING {
                    return false;
                }
                let alternatives = &p[pi + 1..pi + 1 + close];
                let rest = &p[pi + close + 2..];
                let tail = &s[si..];
                let alternatives = alternatives.split(|&b| b == b',');
                return first_within_budget(alternatives, budget, |alt, budget| {
                    tail.starts_with(alt) && match_part(rest, &tail[alt.len()..], budget, depth + 1)
                });
            }
            literal => {
                if !spend(budget, 1) || s.get(si) != Some(&literal) {
                    return false;
                }
                pi += 1;
                si += 1;
            }
        }
    }
}

/// Whether `attempt` succeeds for any of `choices`, tried in order. Stops at the first
/// success, and as soon as the budget is spent: every attempt left would fail on its
/// first step, and walking them anyway would be work the budget doesn't count.
fn first_within_budget<T>(
    choices: impl IntoIterator<Item = T>,
    budget: &mut u32,
    mut attempt: impl FnMut(T, &mut u32) -> bool,
) -> bool {
    for choice in choices {
        if attempt(choice, budget) {
            return true;
        }
        if *budget == 0 {
            return false;
        }
    }
    false
}

/// Where `close` ends the set or group that `body` starts, paying for the scan and for
/// one more pass over its contents (the membership test, or trying each alternative).
/// `None` when it is unterminated or the budget runs out first.
fn closing(body: &[u8], close: u8, budget: &mut u32) -> Option<usize> {
    let affordable = usize::try_from(*budget / 2).unwrap_or(usize::MAX);
    let scanned = &body[..body.len().min(affordable)];
    match scanned.iter().position(|&b| b == close) {
        Some(at) => spend(budget, 2 * (at + 1)).then_some(at),
        None => {
            // Unterminated, or longer than the budget allows: no match either way.
            spend(budget, 2 * scanned.len().max(1));
            None
        }
    }
}

/// `[...]` contents: characters and `a-z` ranges, negated by a leading `!`. A `-` first
/// or last is literal.
fn set_contains(set: &[u8], c: u8) -> bool {
    let (negated, set) = match set.split_first() {
        Some((b'!', rest)) => (true, rest),
        _ => (false, set),
    };
    let mut found = false;
    let mut i = 0;
    while i < set.len() {
        if i + 2 < set.len() && set[i + 1] == b'-' {
            let (lo, hi) = (set[i].min(set[i + 2]), set[i].max(set[i + 2]));
            found |= (lo..=hi).contains(&c);
            i += 3;
        } else {
            found |= set[i] == c;
            i += 1;
        }
    }
    found != negated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards_match_like_the_osc_spec_says() {
        assert!(matches("/a/b", "/a/b"));
        assert!(!matches("/a/b", "/a/c"));
        assert!(!matches("/a", "/a/b"));
        assert!(!matches("/a/b", "/a"));
        assert!(!matches("a/b", "a/b"));
        // ? is one character.
        assert!(matches("/osc/?", "/osc/1"));
        assert!(!matches("/osc/?", "/osc/12"));
        assert!(!matches("/osc/?", "/osc/"));
        // * is any run within one part, never across a `/`.
        assert!(matches("/osc/*", "/osc/anything"));
        assert!(matches("/osc/*", "/osc/"));
        assert!(matches("/*/cutoff", "/filter/cutoff"));
        assert!(!matches("/*", "/filter/cutoff"));
        assert!(matches("/f*r/c*f", "/filter/cutoff"));
        assert!(matches("/a*b*c", "/aXbYbZc"));
        assert!(!matches("/a*b*c", "/aXbYbZ"));
        assert!(matches("/**x", "/abcx"));
        // Sets, ranges, negation.
        assert!(matches("/ch/[123]", "/ch/2"));
        assert!(!matches("/ch/[123]", "/ch/4"));
        assert!(matches("/ch/[0-9]", "/ch/7"));
        assert!(matches("/ch/[9-0]", "/ch/7"), "reversed ranges still work");
        assert!(matches("/ch/[!0-9]", "/ch/x"));
        assert!(!matches("/ch/[!0-9]", "/ch/5"));
        assert!(matches("/ch/[-a]", "/ch/-"));
        assert!(matches("/ch/[a-]", "/ch/-"));
        // Alternatives.
        assert!(matches("/{osc,midi}/in", "/osc/in"));
        assert!(matches("/{osc,midi}/in", "/midi/in"));
        assert!(!matches("/{osc,midi}/in", "/cv/in"));
        assert!(
            matches("/x{a,ab}c", "/xabc"),
            "backtracks into the next alternative"
        );
        assert!(matches("/{,pre}fix", "/fix"));
        assert!(matches("/v{1,2}/*/[a-c]?", "/v2/anything/bz"));
        // Malformed patterns match nothing.
        assert!(!matches("/ch/[12", "/ch/1"));
        assert!(!matches("/{a,b", "/a"));
    }

    /// Steps `pattern` takes against `address`.
    fn steps(pattern: &str, address: &str) -> u32 {
        let mut budget = MAX_STEPS;
        matches_within(pattern, address, &mut budget);
        MAX_STEPS - budget
    }

    #[test]
    fn hostile_patterns_stop_at_the_step_limit() {
        let long = format!("/{}", "a".repeat(200));
        let hostile = [
            // Stars that can each start anywhere.
            (format!("/{}b", "*a".repeat(40)), long.clone()),
            // Empty alternatives: two ways through each group, every one a match so far.
            (format!("/{}x", "{,}".repeat(16)), "/y".to_string()),
            // A group far longer than the limit, reached down many branches.
            (
                format!("/{}{{{}}}", "{,}".repeat(8), "ab,".repeat(20_000)),
                "/zz".to_string(),
            ),
            // The same with a set, and with a run of stars.
            (
                format!("/{}[{}]", "{,}".repeat(8), "a".repeat(60_000)),
                "/z".to_string(),
            ),
            (format!("/{}{}b", "{,}".repeat(8), "*".repeat(60_000)), long),
        ];
        for (pattern, address) in &hostile {
            let name = &pattern[..pattern.len().min(24)];
            assert!(!matches(pattern, address), "{name}");
            assert_eq!(steps(pattern, address), MAX_STEPS, "{name}: ran out");
        }
        // Deep nesting is refused, not followed into a stack overflow.
        let deep = format!("/{}", "*x".repeat(10_000));
        assert!(!matches(&deep, &format!("/{}", "x".repeat(10_000))));
    }

    #[test]
    fn nothing_more_is_tried_once_the_budget_is_spent() {
        let mut tried = 0;
        let mut budget = 3;
        let found = first_within_budget(0..1_000, &mut budget, |_, budget| {
            tried += 1;
            spend(budget, 1);
            false
        });
        assert!(!found);
        assert_eq!((tried, budget), (3, 0));
    }

    #[test]
    fn real_patterns_use_a_small_part_of_the_step_limit() {
        for (pattern, address) in [
            ("/track/*/volume", "/track/12/volume"),
            ("/ch/[1-8]/mute", "/ch/3/mute"),
            ("/{osc,midi}/in/?", "/midi/in/4"),
            ("/synth/*cutoff*", "/synth/filter_1_cutoff_hz"),
            ("/v{1,2}/*/[a-c]?", "/v2/anything/bz"),
        ] {
            assert!(matches(pattern, address), "{pattern}");
            let used = steps(pattern, address);
            assert!(used <= 100, "{pattern}: {used} steps");
        }
    }

    #[test]
    fn an_address_without_wildcards_matches_at_any_length() {
        // Compared directly: no step limit applies.
        let address = format!("/{}", "long/".repeat(2_000));
        assert_eq!(steps(&address, &address), 0);
        assert!(matches(&address, &address));
        assert!(!matches(&address, &address[..address.len() - 1]));
        assert!(!matches("a/b", "a/b"));
    }

    #[test]
    fn addresses_are_checked_for_method_use() {
        assert!(is_valid_address("/filter/1/cutoff"));
        assert!(!is_valid_address("filter"));
        assert!(!is_valid_address("/"));
        assert!(!is_valid_address("/a//b"));
        assert!(!is_valid_address("/a b"));
        assert!(!is_valid_address("/a/*"));
        assert!(has_wildcards("/a/[12]"));
        assert!(!has_wildcards("/a/b"));
    }
}
