//! Ready-made value text for `custom_text` parameters: the formats plugin.toml's units
//! don't cover. Use them from `Dsp::format_param` and `Dsp::parse_param`:
//!
//! ```
//! use nova_params::formatters;
//! assert_eq!(formatters::ratio(4.0, 1), "4.0:1");
//! assert_eq!(formatters::parse_ratio("4:1"), Some(4.0));
//! assert_eq!(formatters::power_of_two(10.0), "1024");
//! assert_eq!(formatters::hz_with_note(440.0), "440 Hz, A4");
//! ```

/// A compression ratio, `ratio:1` with `digits` decimals; "∞:1" from 1000 up (a limiter).
pub fn ratio(ratio: f64, digits: usize) -> String {
    if !ratio.is_finite() || ratio >= 1000.0 {
        "∞:1".to_string()
    } else {
        format!("{ratio:.digits$}:1")
    }
}

/// Reads "4:1", "4", "4.5 : 1", "inf" or "∞" back into a ratio (at least 1).
pub fn parse_ratio(text: &str) -> Option<f64> {
    let text = text.trim().to_ascii_lowercase();
    let head = text.split(':').next()?.trim();
    if head.starts_with('∞') || head.starts_with("inf") {
        return Some(f64::INFINITY);
    }
    head.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 1.0)
}

/// 2 to the power `exponent` (an FFT or buffer size from its exponent): 10 is "1024".
pub fn power_of_two(exponent: f64) -> String {
    let exponent = exponent.round().clamp(0.0, 62.0) as u32;
    (1_u64 << exponent).to_string()
}

/// Reads a power of two ("1024") back into its exponent; `None` for other numbers.
pub fn parse_power_of_two(text: &str) -> Option<f64> {
    let value: u64 = text.trim().parse().ok()?;
    value
        .is_power_of_two()
        .then(|| f64::from(value.trailing_zeros()))
}

/// A frequency with the nearest note: "440 Hz, A4", "1.20 kHz, D6" (middle C is C4).
pub fn hz_with_note(hz: f64) -> String {
    let frequency = if hz >= 1000.0 {
        format!("{:.2} kHz", hz / 1000.0)
    } else if hz >= 100.0 {
        format!("{hz:.0} Hz")
    } else {
        format!("{hz:.1} Hz")
    };
    if !(hz > 0.0 && hz.is_finite()) {
        return frequency;
    }
    let note = (69.0 + 12.0 * (hz / 440.0).log2()).round() as i64;
    if !(0..=127).contains(&note) {
        return frequency;
    }
    format!(
        "{frequency}, {}{}",
        crate::NOTE_NAMES[note.rem_euclid(12) as usize],
        note.div_euclid(12) - 1
    )
}

/// A bypass switch's text: "Bypassed" or "Active".
pub fn bypass(on: bool) -> &'static str {
    if on { "Bypassed" } else { "Active" }
}

/// A linear gain as decibels with `digits` decimals ("-6.0 dB"); "-inf dB" for silence.
pub fn gain_to_db(gain: f64, digits: usize) -> String {
    if gain <= 0.0 || !gain.is_finite() {
        return "-inf dB".to_string();
    }
    let db = 20.0 * gain.log10();
    format!("{db:.digits$} dB")
}

/// Reads decibels ("-6", "-6 dB", "-inf") back into a linear gain.
pub fn parse_db_to_gain(text: &str) -> Option<f64> {
    let text = text.trim().to_ascii_lowercase();
    let number = text.trim_end_matches("db").trim();
    if number == "-inf" || number == "-∞" {
        return Some(0.0);
    }
    number
        .parse::<f64>()
        .ok()
        .filter(|db| db.is_finite())
        .map(|db| 10_f64.powf(db / 20.0))
}

/// A 0..1 value as a whole percentage ("75%").
pub fn percent(value: f64) -> String {
    format!("{:.0}%", value * 100.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_and_reads_back() {
        assert_eq!(ratio(4.0, 1), "4.0:1");
        assert_eq!(ratio(2000.0, 1), "∞:1");
        assert_eq!(parse_ratio(" 4.5 : 1 "), Some(4.5));
        assert_eq!(parse_ratio("inf"), Some(f64::INFINITY));
        assert_eq!(parse_ratio("0.5"), None, "below 1:1");
        assert_eq!(power_of_two(9.0), "512");
        assert_eq!(parse_power_of_two("512"), Some(9.0));
        assert_eq!(parse_power_of_two("500"), None);
        assert_eq!(hz_with_note(440.0), "440 Hz, A4");
        assert_eq!(hz_with_note(261.63), "262 Hz, C4");
        assert_eq!(hz_with_note(1174.66), "1.17 kHz, D6");
        assert_eq!(hz_with_note(20.0), "20.0 Hz, D#0");
        assert_eq!(hz_with_note(0.0), "0.0 Hz");
        assert_eq!(bypass(true), "Bypassed");
        assert_eq!(gain_to_db(0.5, 1), "-6.0 dB");
        assert_eq!(gain_to_db(0.0, 1), "-inf dB");
        assert!((parse_db_to_gain("-6.0206 dB").unwrap() - 0.5).abs() < 1e-4);
        assert_eq!(parse_db_to_gain("-inf"), Some(0.0));
        assert_eq!(percent(0.754), "75%");
    }
}
