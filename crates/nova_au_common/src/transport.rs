//! Host positions rounded to CLAP's fixed-point time scale, as the clap-wrapper builds
//! rounded them, so the plugin sees the same values in every Nova AU build.

/// CLAP's fixed-point time scale (`CLAP_BEATTIME_FACTOR`, `CLAP_SECTIME_FACTOR`).
pub const FIXED_TIME: f64 = (1u64 << 31) as f64;

/// `value` rounded to the fixed-point scale.
pub fn fixed(value: f64) -> f64 {
    (value * FIXED_TIME).round() / FIXED_TIME
}

/// `value` truncated to the fixed-point scale, as bar starts are.
pub fn fixed_truncated(value: f64) -> f64 {
    ((value * FIXED_TIME) as i64) as f64 / FIXED_TIME
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_round_and_bar_starts_truncate_to_the_fixed_scale() {
        let step = 1.0 / FIXED_TIME;
        assert_eq!(fixed(2.0 + 0.6 * step), 2.0 + step);
        assert_eq!(fixed_truncated(2.0 + 0.6 * step), 2.0);
        assert_eq!(fixed_truncated(-1.5), -1.5);
    }
}
