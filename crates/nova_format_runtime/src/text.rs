//! Text for fixed-size foreign fields.

/// The longest prefix of `text` that fits `max_bytes` without splitting a character.
/// Hosts garble a field cut inside a UTF-8 sequence.
pub fn utf8_prefix(text: &str, max_bytes: usize) -> &str {
    let mut end = text.len().min(max_bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::utf8_prefix;

    #[test]
    fn a_cut_inside_a_character_backs_up_to_its_start() {
        assert_eq!(utf8_prefix("aé", 2), "a");
        assert_eq!(utf8_prefix("aé", 3), "aé");
        assert_eq!(utf8_prefix("日本", 5), "日");
    }

    #[test]
    fn text_that_fits_is_returned_whole_and_zero_bytes_is_empty() {
        assert_eq!(utf8_prefix("gain", 16), "gain");
        assert_eq!(utf8_prefix("gain", 0), "");
    }
}
