//! Levels: decibels to linear gain and back, with a floor that reads as silence. The
//! conversions never return NaN; [`crate::fast`] has approximations with the same edges.

/// The level [`db_to_gain`] and [`gain_to_db`] treat as silence, in dB (24-bit audio's
/// noise floor is about -144 dB).
pub const SILENCE_DB: f32 = -144.0;

/// Decibels to linear gain; [`SILENCE_DB`] and below (and NaN) is silence. `+inf` gives
/// `+inf`.
#[inline]
pub fn db_to_gain(db: f32) -> f32 {
    db_to_gain_with_floor(db, SILENCE_DB)
}

/// Linear gain to decibels, never below [`SILENCE_DB`]: 0, negative and NaN gains read
/// the floor, and quiet gains approach it continuously (no jump where the floor starts,
/// so a meter near it doesn't flicker). `+inf` gives `+inf`.
#[inline]
pub fn gain_to_db(gain: f32) -> f32 {
    gain_to_db_with_floor(gain, SILENCE_DB)
}

/// [`db_to_gain`] with a chosen floor: `floor_db` and below (and NaN) is silence.
#[inline]
pub fn db_to_gain_with_floor(db: f32, floor_db: f32) -> f32 {
    // `db > floor` rather than `db <= floor` for silence, so NaN is silence too.
    if db > floor_db {
        10.0_f32.powf(db / 20.0)
    } else {
        0.0
    }
}

/// [`gain_to_db`] with a chosen floor: silence, NaN and anything quieter than the floor
/// read `floor_db`.
#[inline]
pub fn gain_to_db_with_floor(gain: f32, floor_db: f32) -> f32 {
    if gain > 0.0 {
        (20.0 * gain.log10()).max(floor_db)
    } else {
        floor_db
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decibels_and_gains_convert_at_reference_points_and_floors() {
        assert!((db_to_gain(-6.0) - 0.501).abs() < 1e-3);
        assert!((gain_to_db(0.5) + 6.02).abs() < 1e-2);
        assert_eq!(db_to_gain_with_floor(-80.0, -72.0), 0.0);
        assert!((db_to_gain_with_floor(-60.0, -72.0) - 0.001).abs() < 1e-7);
        assert_eq!(db_to_gain_with_floor(f32::NAN, -72.0), 0.0);
        assert_eq!(gain_to_db_with_floor(1e-6, -72.0), -72.0);
        assert_eq!(gain_to_db_with_floor(0.0, -100.0), -100.0);
        assert!((gain_to_db_with_floor(0.1, -100.0) + 20.0).abs() < 1e-5);
    }

    /// Seeded property checks over random bit patterns (every float, NaN and infinities
    /// included) plus the edge values: the exact and fast conversions never return NaN,
    /// agree on every special value, are monotonic, round-trip above the floor, and reach
    /// the floor continuously.
    #[test]
    fn decibel_conversions_agree_on_every_input() {
        use crate::fast;
        let mut state = 0x9e37_79b9_u32;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        let specials = [
            f32::NAN,
            -f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            0.0,
            -0.0,
            f32::MIN_POSITIVE,
            1e-45,
            -1.0,
            f32::MAX,
            f32::MIN,
            SILENCE_DB,
            SILENCE_DB + 1e-4,
            6.309_573e-8,
            1e-7,
        ];
        let mut inputs = specials.to_vec();
        inputs.extend((0..200_000).map(|_| f32::from_bits(next())));
        // Plausible audio ranges, densely.
        inputs.extend((0..50_000).map(|_| (next() as f32 / u32::MAX as f32) * 300.0 - 200.0));
        inputs.extend((0..50_000).map(|_| (next() as f32 / u32::MAX as f32).powi(8) * 4.0));
        for &x in &inputs {
            for (name, value) in [
                ("db_to_gain", db_to_gain(x)),
                ("gain_to_db", gain_to_db(x)),
                ("fast::db_to_gain", fast::db_to_gain(x)),
                ("fast::gain_to_db", fast::gain_to_db(x)),
                ("db_to_gain_with_floor", db_to_gain_with_floor(x, -60.0)),
                ("gain_to_db_with_floor", gain_to_db_with_floor(x, -60.0)),
            ] {
                assert!(!value.is_nan(), "{name}({x}) is NaN");
            }
            assert!(gain_to_db(x) >= SILENCE_DB && fast::gain_to_db(x) >= SILENCE_DB);
            assert!(db_to_gain(x) >= 0.0 && fast::db_to_gain(x) >= 0.0);
            assert!(gain_to_db_with_floor(x, -60.0) >= -60.0);
            // Exact and fast agree: identical at and below the floor and on infinities,
            // within the fast versions' stated error elsewhere.
            let (exact, quick) = (db_to_gain(x), fast::db_to_gain(x));
            if exact == 0.0 || exact.is_infinite() {
                assert_eq!(exact, quick, "db_to_gain({x})");
            } else if exact > f32::MIN_POSITIVE * 1e3 && exact < f32::MAX / 2.0 {
                assert!((quick / exact - 1.0).abs() < 2e-5, "db_to_gain({x})");
            }
            let (exact, quick) = (gain_to_db(x), fast::gain_to_db(x));
            if exact == SILENCE_DB || exact.is_infinite() {
                assert_eq!(exact, quick, "gain_to_db({x})");
            } else {
                assert!(
                    (quick - exact).abs() < 2e-4,
                    "gain_to_db({x}): {quick} vs {exact}"
                );
            }
            // The default versions are the floored ones at SILENCE_DB.
            assert_eq!(
                db_to_gain(x).to_bits(),
                db_to_gain_with_floor(x, SILENCE_DB).to_bits()
            );
            assert_eq!(gain_to_db(x), gain_to_db_with_floor(x, SILENCE_DB));
            // Round trips above the floor (where the gain is a normal float).
            if x.is_finite() && x > SILENCE_DB && x < 300.0 {
                assert!((gain_to_db(db_to_gain(x)) - x).abs() < 1e-3 * x.abs().max(1.0));
            }
            if x.is_finite() && x > 1e-7 && x < 1e15 {
                let back = db_to_gain(gain_to_db(x));
                assert!((back / x - 1.0).abs() < 1e-4, "{x} -> {back}");
            }
        }
        // Monotonic (non-decreasing) over sorted inputs, NaN excluded.
        let mut sorted: Vec<f32> = inputs.iter().copied().filter(|x| !x.is_nan()).collect();
        sorted.sort_by(f32::total_cmp);
        for pair in sorted.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            assert!(db_to_gain(a) <= db_to_gain(b), "db_to_gain {a} {b}");
            assert!(gain_to_db(a) <= gain_to_db(b), "gain_to_db {a} {b}");
            assert!(
                fast::db_to_gain(a) <= fast::db_to_gain(b) * (1.0 + 1e-6),
                "fast::db_to_gain {a} {b}"
            );
            assert!(
                fast::gain_to_db(a) <= fast::gain_to_db(b) + 1e-5,
                "fast::gain_to_db {a} {b}"
            );
        }
        // No jump where the floor starts: just above and below the floor's gain, the
        // reading is within a hair of -144 dB.
        let floor_gain = 10.0_f32.powf(SILENCE_DB / 20.0);
        for gain in [floor_gain * 0.999, floor_gain, floor_gain * 1.001] {
            assert!((gain_to_db(gain) - SILENCE_DB).abs() < 0.01, "{gain}");
            assert!((fast::gain_to_db(gain) - SILENCE_DB).abs() < 0.01, "{gain}");
        }
        // The edge values, exactly.
        assert_eq!(db_to_gain(f32::NAN), 0.0);
        assert_eq!(fast::db_to_gain(f32::NAN), 0.0);
        assert_eq!(gain_to_db(f32::NAN), SILENCE_DB);
        assert!((gain_to_db(1e-7) + 140.0).abs() < 1e-3);
    }
}
