//! The useful lines from a tool's output: compiler errors with their locations, failing
//! tests and their panic messages, TypeScript errors, the allocation checker's report.
//! `nova check --json` puts them in `error.details` so an agent sees what failed without
//! scraping the whole log.

/// Most lines kept: enough for the first few errors, not the whole log.
const MAX_LINES: usize = 40;

/// The diagnostic lines in a tool's output `lines`, in order, at most `MAX_LINES`: each
/// error, panic or failing test's heading with the lines that locate or explain it.
pub fn extract(lines: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut index = 0;
    while index < lines.len() && out.len() < MAX_LINES {
        let line = lines[index].trim_end();
        let trimmed = line.trim_start();
        let interesting = trimmed.starts_with("error[")
            || trimmed.starts_with("error:") && !trimmed.starts_with("error: test failed")
            || trimmed.starts_with("nova_alloc_check:")
            || trimmed.starts_with("thread '") && trimmed.contains("panicked at")
            || trimmed.starts_with("---- ") && trimmed.ends_with(" stdout ----")
            || trimmed.contains(": error TS")
            || trimmed.starts_with("error TS");
        if interesting && trimmed.starts_with("nova_alloc_check:") {
            out.push(trimmed.to_string());
            out.extend(user_frames(&lines[index + 1..]).into_iter().take(6));
            index += 1;
            continue;
        }
        if interesting {
            out.push(trimmed.to_string());
            // The lines that locate or explain it: rustc's `--> file:line`, a panic's
            // message and its `left:`/`right:` values.
            for next in lines.iter().skip(index + 1).take(4) {
                let next = next.trim_end();
                if next.trim().is_empty() {
                    break;
                }
                let next_trimmed = next.trim_start();
                let useful = next_trimmed.starts_with("-->")
                    || trimmed.starts_with("thread '")
                    || next_trimmed.starts_with("left:")
                    || next_trimmed.starts_with("right:");
                if useful && out.len() < MAX_LINES {
                    out.push(next_trimmed.to_string());
                }
            }
        }
        index += 1;
    }
    out
}

/// The backtrace frames in the plugin's own code (`symbol (path:line)`), skipping the
/// standard library, Rust's runtime and Nova's checker. Backtraces print `  N: symbol`
/// then `at path:line:col`.
fn user_frames(lines: &[String]) -> Vec<String> {
    const SKIP: [&str; 10] = [
        "std::",
        "core::",
        "alloc::",
        "nova_alloc_check::",
        "<nova_alloc_check::",
        "__rust",
        "rust_begin_unwind",
        "<alloc::",
        "<core::",
        "<std::",
    ];
    let mut frames = Vec::new();
    let mut lines = lines.iter().map(|line| line.trim()).peekable();
    while let Some(line) = lines.next() {
        let Some((number, symbol)) = line.split_once(": ") else {
            if line.is_empty() || !line.starts_with("at ") {
                break;
            }
            continue;
        };
        if number.parse::<u32>().is_err() {
            break;
        }
        let location = lines
            .peek()
            .and_then(|next| next.strip_prefix("at "))
            .map(str::to_string);
        if location.is_some() {
            lines.next();
        }
        let internal = SKIP.iter().any(|prefix| symbol.starts_with(prefix))
            || location
                .as_deref()
                .is_some_and(|path| path.starts_with("/rustc/") || path.contains("/rustlib/src/"));
        if !internal {
            frames.push(match location {
                Some(location) => format!("{symbol} ({location})"),
                None => symbol.to_string(),
            });
        }
    }
    frames
}

#[cfg(test)]
mod tests {
    use super::extract;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_string).collect()
    }

    #[test]
    fn keeps_compiler_errors_with_their_location() {
        let out = extract(&lines(
            "   Compiling x v0.1.0\nerror[E0425]: cannot find value `gian` in this scope\n  --> src/lib.rs:12:9\n   |\nwarning: unused\n",
        ));
        assert_eq!(
            out,
            [
                "error[E0425]: cannot find value `gian` in this scope",
                "--> src/lib.rs:12:9"
            ]
        );
    }

    #[test]
    fn keeps_test_panics_and_typescript_errors() {
        let out = extract(&lines(
            "running 3 tests\n---- tests::gain stdout ----\nthread 'tests::gain' panicked at src/lib.rs:40:9:\nassertion `left == right` failed\n  left: 1\n right: 2\n\nsrc/App.tsx(4,7): error TS2345: Argument of type '\"gian\"' is not assignable.\n",
        ));
        assert!(out.contains(&"thread 'tests::gain' panicked at src/lib.rs:40:9:".to_string()));
        assert!(out.contains(&"assertion `left == right` failed".to_string()));
        assert!(out.iter().any(|line| line.contains("error TS2345")));
    }

    #[test]
    fn keeps_the_allocation_report() {
        let out = extract(&lines(
            "nova_alloc_check: 1024-byte allocation in a real-time scope (Dsp::process must not allocate)\n   0: std::backtrace::Backtrace::create\n             at /rustc/abc/library/std/src/backtrace.rs:331:13\n   1: nova_alloc_check::CheckingAllocator::check\n             at /nova/crates/nova_alloc_check/src/lib.rs:209:17\n  12: <my_plugin::Effect as nova_plugin::dsp::Dsp>::process\n             at ./src-plugin/src/lib.rs:40:23\n",
        ));
        assert!(out[0].starts_with("nova_alloc_check:"));
        assert_eq!(
            out[1],
            "<my_plugin::Effect as nova_plugin::dsp::Dsp>::process (./src-plugin/src/lib.rs:40:23)"
        );
        assert_eq!(out.len(), 2, "std and checker frames are left out: {out:?}");
    }
}
