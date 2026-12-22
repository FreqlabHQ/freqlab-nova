//! Saving, loading and saving again must give the same bytes (clap-validator's
//! state-reproducibility-binary test). JSON floats have to parse back exactly.

use nova_params::state;

#[test]
fn json_floats_round_trip_exactly() {
    // A value from a log-taper parameter that serde_json's fast float parser reads back
    // one ULP off without the `float_roundtrip` feature.
    for value in [
        7.3401041303032475_f64,
        0.1 + 0.2,
        1.0 / 3.0,
        463.9591688956283,
        1.0e-7 * 3.0,
    ] {
        let text = serde_json::to_string(&value).unwrap();
        let back: f64 = serde_json::from_str(&text).unwrap();
        assert_eq!(back.to_bits(), value.to_bits(), "{text}");
    }
    let bytes = br#"{"nova":1,"plugin":"p","version":1,"params":{"release":7.3401041303032475},"editor":{},"extra":null}"#;
    let chunk = state::parse(bytes, "p", 1, &state::no_migrations).expect("parses");
    assert_eq!(
        chunk.params["release"].to_bits(),
        7.3401041303032475_f64.to_bits()
    );
}
