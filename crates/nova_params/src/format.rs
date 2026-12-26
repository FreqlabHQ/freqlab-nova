//! Value-to-text and text-to-value. Mirrors packages/nova-core/src/params.ts; both are
//! tested against tests/fixtures/param-format.json.

use crate::spec::{ParamKind, ParamSpec};

fn fixed(value: f64, digits: usize) -> String {
    // Rust rounds exact decimal ties (6.25 to one place) to even; JavaScript's toFixed,
    // and the editor with it, rounds them away from zero. Nudge a tie off its midpoint so
    // both print the same text.
    let value = if is_decimal_tie(value, digits) {
        value + value.signum() * 10f64.powi(-(digits as i32) - 1) * 1e-3
    } else {
        value
    };
    let text = format!("{value:.digits$}");
    // Avoid "-0.0".
    if text.starts_with('-') && text[1..].chars().all(|c| c == '0' || c == '.') {
        text[1..].to_string()
    } else {
        text
    }
}

/// Whether `value`'s exact decimal expansion ends in a 5 just after `digits` places.
fn is_decimal_tie(value: f64, digits: usize) -> bool {
    if !value.is_finite() {
        return false;
    }
    // f64 values print exactly at enough precision; a tie at `digits` places has exactly
    // `digits + 1` decimals, the last a 5.
    let exact = format!("{:.40}", value.abs());
    let Some(point) = exact.find('.') else {
        return false;
    };
    let decimals = &exact.as_bytes()[point + 1..];
    decimals.get(digits) == Some(&b'5') && decimals[digits + 1..].iter().all(|&d| d == b'0')
}

/// `|value|` rounded to `digits` decimals, as the formatter would print it.
fn shown(value: f64, digits: usize) -> f64 {
    fixed(value.abs(), digits).parse().unwrap_or(value.abs())
}

fn signed(value: f64, digits: usize) -> String {
    let text = fixed(value, digits);
    if value > 0.0 && text.parse::<f64>().is_ok_and(|v| v != 0.0) {
        format!("+{text}")
    } else {
        text
    }
}

/// Display text for a plain value.
pub fn format_value(spec: &ParamSpec, plain: f64) -> String {
    let value = spec.clamp(plain);
    if let Some((_, label)) = spec.labels.iter().find(|(at, _)| (at - value).abs() < 1e-9) {
        return (*label).to_string();
    }
    match spec.unit {
        "pan" => return format_pan(spec, value),
        "note" => return note_name(value),
        _ => {}
    }
    match spec.kind {
        ParamKind::Bool => return if value >= 0.5 { "On" } else { "Off" }.to_string(),
        ParamKind::Choice => {
            return spec
                .choices
                .get(value as usize)
                .map_or_else(|| format!("{value}"), |choice| choice.to_string());
        }
        ParamKind::Int => {
            let integer = value as i64;
            return if spec.unit.is_empty() {
                integer.to_string()
            } else {
                format!("{integer} {}", spec.unit)
            };
        }
        ParamKind::Float => {}
    }
    match spec.unit {
        "dB" => format!("{} dB", fixed(value, 1)),
        // Unit and precision switches compare the value as it will be shown, so 999.9999
        // reads "1.00 kHz" like 1000 does, and text always parses back to the same text.
        "Hz" if shown(value, 0) >= 1000.0 => format!("{} kHz", fixed(value / 1000.0, 2)),
        "Hz" => format!(
            "{} Hz",
            fixed(value, if shown(value, 1) >= 100.0 { 0 } else { 1 })
        ),
        "ms" if shown(value, 0) >= 1000.0 => format!("{} s", fixed(value / 1000.0, 2)),
        "ms" => format!(
            "{} ms",
            fixed(value, if shown(value, 1) >= 10.0 { 0 } else { 1 })
        ),
        "s" => format!("{} s", fixed(value, 2)),
        "%" => format!("{} %", fixed(value * 100.0, 0)),
        "st" => format!("{} st", signed(value, 1)),
        "" => fixed(value, spec.precision as usize),
        unit => format!("{} {unit}", fixed(value, spec.precision as usize)),
    }
}

/// Pan as "50L", "C", "30R": percent of the larger side of the range.
fn format_pan(spec: &ParamSpec, value: f64) -> String {
    let side = spec.min.abs().max(spec.max.abs()).max(f64::MIN_POSITIVE);
    let percent = (value / side * 100.0).round();
    if percent == 0.0 {
        "C".to_string()
    } else if percent < 0.0 {
        format!("{}L", -percent)
    } else {
        format!("{percent}R")
    }
}

/// Note names in an octave, from C, with sharps: shared by parameter text and
/// `nova_plugin::midi::note_name`.
pub const NOTE_NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

/// MIDI note number as a name, with middle C (60) as C4.
pub(crate) fn note_name(value: f64) -> String {
    let note = value.round() as i64;
    format!(
        "{}{}",
        NOTE_NAMES[note.rem_euclid(12) as usize],
        note.div_euclid(12) - 1
    )
}

/// "C#4", "db4", "c-1" → MIDI note number.
fn parse_note(lower: &str) -> Option<f64> {
    let mut chars = lower.chars();
    let base = match chars.next()? {
        'c' => 0,
        'd' => 2,
        'e' => 4,
        'f' => 5,
        'g' => 7,
        'a' => 9,
        'b' => 11,
        _ => return None,
    };
    let rest = chars.as_str();
    let (accidental, octave) = if let Some(rest) = rest.strip_prefix('#') {
        (1, rest)
    } else if let Some(rest) = rest.strip_prefix('b').filter(|rest| !rest.is_empty()) {
        (-1, rest)
    } else {
        (0, rest)
    };
    // Typed text: an octave no keyboard has is refused here, not left to overflow below.
    let octave: i16 = octave.trim().parse().ok()?;
    Some(f64::from((i32::from(octave) + 1) * 12 + base + accidental))
}

/// "C", "center", "50L", "L50", "30 R" → pan value.
fn parse_pan(spec: &ParamSpec, lower: &str) -> Option<f64> {
    let side = spec.min.abs().max(spec.max.abs());
    let compact: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
    if matches!(compact.as_str(), "c" | "center" | "centre") {
        return Some(0.0);
    }
    // "l20", "20l", "r35%": the side's letter before or after the amount.
    let strip_side = |letter| {
        compact
            .strip_suffix(letter)
            .or_else(|| compact.strip_prefix(letter))
    };
    let (sign, digits) = match (strip_side('l'), strip_side('r')) {
        (Some(rest), _) => (-1.0, rest),
        (None, Some(rest)) => (1.0, rest),
        (None, None) => return None,
    };
    let percent: f64 = digits.trim_end_matches('%').parse().ok()?;
    Some(sign * percent / 100.0 * side)
}

/// Parses typed text into a plain value.
pub fn parse_text(spec: &ParamSpec, text: &str) -> Option<f64> {
    let input = text.trim();
    if input.is_empty() {
        return None;
    }
    let lower = input.to_lowercase();
    if let Some((value, _)) = spec
        .labels
        .iter()
        .find(|(_, label)| label.to_lowercase() == lower)
    {
        return Some(spec.clamp(*value));
    }
    let special = match spec.unit {
        "pan" => parse_pan(spec, &lower),
        "note" => parse_note(&lower),
        _ => None,
    };
    if let Some(value) = special {
        return Some(spec.clamp(value));
    }
    match spec.kind {
        ParamKind::Bool => {
            return match lower.as_str() {
                "on" | "true" | "yes" | "1" => Some(1.0),
                "off" | "false" | "no" | "0" => Some(0.0),
                _ => None,
            };
        }
        ParamKind::Choice => {
            if let Some(index) = spec
                .choices
                .iter()
                .position(|choice| choice.to_lowercase() == lower)
            {
                return Some(index as f64);
            }
            // An index, as decimal digits ("1" or "1.0"; not "1.5", "1e0" or "inf").
            let (whole, fraction) = lower.split_once('.').unwrap_or((&lower, ""));
            if whole.is_empty()
                || !whole.bytes().all(|b| b.is_ascii_digit())
                || !fraction.bytes().all(|b| b == b'0')
            {
                return None;
            }
            let index: f64 = whole.parse().ok()?;
            let index = index as usize;
            return (index < spec.choices.len()).then_some(index as f64);
        }
        ParamKind::Int | ParamKind::Float => {}
    }
    let (number, suffix) = split_number(&lower)?;
    let mut value: f64 = number.parse().ok()?;
    if !value.is_finite() {
        return None;
    }
    match spec.unit {
        "Hz" => match suffix {
            "k" | "khz" => value *= 1000.0,
            "" | "hz" => {}
            _ => return None,
        },
        "ms" => match suffix {
            "s" => value *= 1000.0,
            "" | "ms" => {}
            _ => return None,
        },
        "s" => match suffix {
            "ms" => value /= 1000.0,
            "" | "s" => {}
            _ => return None,
        },
        "%" => {
            value /= 100.0;
            if !matches!(suffix, "" | "%") {
                return None;
            }
        }
        "dB" => {
            if !matches!(suffix, "" | "db") {
                return None;
            }
        }
        "st" => {
            if !matches!(suffix, "" | "st") {
                return None;
            }
        }
        unit => {
            if !suffix.is_empty() && suffix != unit.to_lowercase() {
                return None;
            }
        }
    }
    Some(spec.clamp(value))
}

/// Splits "2.5 khz" into ("2.5", "khz"). Accepts a sign, decimals and an exponent.
fn split_number(input: &str) -> Option<(&str, &str)> {
    let bytes = input.as_bytes();
    let mut end = 0;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        end = 1;
    }
    let digits_start = end;
    let mut seen_digit = false;
    let mut seen_dot = false;
    while end < bytes.len() {
        match bytes[end] {
            b'0'..=b'9' => seen_digit = true,
            b'.' if !seen_dot => seen_dot = true,
            _ => break,
        }
        end += 1;
    }
    if !seen_digit || end == digits_start {
        return None;
    }
    // Exponent, only if digits follow.
    if end < bytes.len() && bytes[end] == b'e' {
        let mut exp_end = end + 1;
        if matches!(bytes.get(exp_end), Some(b'+' | b'-')) {
            exp_end += 1;
        }
        let exp_digits = exp_end;
        while exp_end < bytes.len() && bytes[exp_end].is_ascii_digit() {
            exp_end += 1;
        }
        if exp_end > exp_digits {
            end = exp_end;
        }
    }
    // Any suffix: the caller checks it against the parameter's unit, so custom units such as
    // ":1" or "smp" parse back too.
    Some((&input[..end], input[end..].trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_name_parses_to_its_number_and_an_absurd_octave_is_refused() {
        let spec = ParamSpec {
            unit: "note",
            ..ParamSpec::new("note", ParamKind::Int, 0.0, 127.0, 60.0)
        };
        assert_eq!(parse_text(&spec, "C4"), Some(60.0));
        assert_eq!(parse_text(&spec, "db4"), Some(61.0));
        assert_eq!(parse_text(&spec, "c-1"), Some(0.0));
        assert_eq!(parse_note("c32767"), Some(393_216.0));
        assert_eq!(
            parse_text(&spec, "c32767"),
            Some(127.0),
            "clamped to the range"
        );
        assert_eq!(parse_text(&spec, "c32768"), None);
        assert_eq!(parse_text(&spec, "c9223372036854775807"), None);
        assert_eq!(parse_text(&spec, "c-9223372036854775808"), None);
    }
}
