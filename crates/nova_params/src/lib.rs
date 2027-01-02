//! Freqlab Nova parameter runtime.
//!
//! - [`ParamSpec`]: one parameter, generated from plugin.toml (see nova_codegen).
//! - Plain values everywhere in plugin code; [`ParamSpec::to_host`] and
//!   [`ParamSpec::from_host`] convert at the host boundary.
//! - [`format_value`] and [`parse_text`] give every parameter value-to-text and
//!   text-to-value, identical to `@freqlab/nova-core`.
//! - [`ParamStore`]: lock-free values with per-parameter dirty flags.
//! - [`state`]: the versioned, format-independent state chunk and its migrations.
//! - [`formatters`]: ready-made text for `custom_text` parameters (ratios, powers of two,
//!   Hz with a note name, bypass, dB from a gain).

#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]

#[cfg(test)]
#[global_allocator]
static ALLOC: nova_alloc_check::CheckingAllocator = nova_alloc_check::CheckingAllocator;

mod format;
pub mod formatters;
mod meter;
mod role;
mod smoothing;
mod spec;
pub mod state;
mod store;

pub use format::{NOTE_NAMES, format_value, parse_text};
pub use meter::MeterKind;
pub use role::ParamRole;
pub use smoothing::{Declick, LogRamp, ParamSmoother, Ramp, Smoother, Switch};
pub use spec::{
    BYPASS_KEY, PARAM_ID_MASK, ParamKind, ParamSpec, Smoothing, Taper, Travel, fnv1a_32,
    fnv1a_32_bytes, fnv1a_64, fnv1a_64_extend, param_id,
};
pub use store::ParamStore;

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use std::collections::HashMap;

    #[derive(Deserialize)]
    struct FixtureSpec {
        kind: ParamKind,
        min: f64,
        max: f64,
        default: f64,
        unit: String,
        taper: Taper,
        skew: f64,
        #[serde(default)]
        step: f64,
        #[serde(default)]
        snap: Vec<f64>,
        #[serde(default)]
        curve: Vec<(f64, f64)>,
        precision: u8,
        choices: Vec<String>,
        #[serde(default)]
        labels: Vec<(f64, String)>,
    }

    #[derive(Deserialize)]
    struct Fixture {
        params: HashMap<String, FixtureSpec>,
        format: Vec<(String, f64, String)>,
        parse: Vec<(String, String, Option<f64>)>,
        normalize: Vec<(String, f64, f64)>,
        denormalize: Vec<(String, f64, f64)>,
    }

    fn leak(text: &str) -> &'static str {
        Box::leak(text.to_string().into_boxed_str())
    }

    fn fixture() -> (Fixture, HashMap<String, ParamSpec>) {
        let text = include_str!("../../../tests/fixtures/param-format.json");
        let fixture: Fixture = serde_json::from_str(text).unwrap();
        let specs = fixture
            .params
            .iter()
            .map(|(key, f)| {
                let choices: Vec<&'static str> = f.choices.iter().map(|c| leak(c)).collect();
                let labels: Vec<(f64, &'static str)> = f
                    .labels
                    .iter()
                    .map(|(value, label)| (*value, leak(label)))
                    .collect();
                let spec = ParamSpec {
                    unit: leak(&f.unit),
                    taper: f.taper,
                    skew: f.skew,
                    step: f.step,
                    snap: Box::leak(f.snap.clone().into_boxed_slice()),
                    curve: Box::leak(f.curve.clone().into_boxed_slice()),
                    precision: f.precision,
                    choices: Box::leak(choices.into_boxed_slice()),
                    bypass: key == "bypass",
                    labels: Box::leak(labels.into_boxed_slice()),
                    ..ParamSpec::new(leak(key), f.kind, f.min, f.max, f.default)
                };
                (key.clone(), spec)
            })
            .collect();
        (fixture, specs)
    }

    #[test]
    fn reversed_ranges_flip_the_host_value_only() {
        let (_, specs) = fixture();
        let cutoff = ParamSpec {
            reversed: true,
            ..specs["cutoff"]
        };
        assert!(
            (cutoff.to_host(20_000.0) - 0.0).abs() < 1e-12,
            "the maximum is host 0"
        );
        assert!((cutoff.to_host(20.0) - 1.0).abs() < 1e-12);
        assert!((cutoff.from_host(0.25) - specs["cutoff"].from_host(0.75)).abs() < 1e-9);
        assert_eq!(
            cutoff.normalize(20.0),
            0.0,
            "control positions don't change"
        );
        let voices = ParamSpec {
            reversed: true,
            ..specs["voices"]
        };
        assert_eq!(voices.to_host(1.0), 16.0);
        assert_eq!(voices.from_host(16.0), 1.0);
        assert_eq!(voices.from_host(3.0), 14.0);
        for plain in [1.0, 5.0, 16.0] {
            assert_eq!(voices.from_host(voices.to_host(plain)), plain);
        }
        // Modulation moves the host value: toward the minimum for a reversed parameter.
        assert!(cutoff.offset_host(1000.0, 0.1) < 1000.0);
    }

    #[test]
    fn next_and_previous_steps() {
        let (_, specs) = fixture();
        assert_eq!(specs["voices"].next_step(4.0, false), 5.0);
        assert_eq!(
            specs["voices"].previous_step(1.0, false),
            1.0,
            "clamped at the minimum"
        );
        assert_eq!(
            specs["trim"].next_step(0.0, false),
            0.5,
            "the declared step"
        );
        assert_eq!(
            specs["division"].next_step(125.0, false),
            250.0,
            "the next snap value"
        );
        assert_eq!(specs["division"].previous_step(125.0, false), 62.5);
        assert_eq!(specs["division"].next_step(1000.0, false), 1000.0);
        // Continuous: 1% of the control's travel, 0.1% finer, through the taper.
        let mix = specs["mix"];
        assert!((mix.next_step(0.5, false) - 0.51).abs() < 1e-9);
        assert!((mix.previous_step(0.5, true) - 0.499).abs() < 1e-9);
        let cutoff = specs["cutoff"];
        let up = cutoff.next_step(1000.0, false);
        assert!((cutoff.normalize(up) - cutoff.normalize(1000.0) - 0.01).abs() < 1e-9);
    }

    #[test]
    fn shared_fixture_format_cases() {
        let (fixture, specs) = fixture();
        for (key, plain, expected) in &fixture.format {
            assert_eq!(
                &format_value(&specs[key], *plain),
                expected,
                "{key} {plain}"
            );
        }
    }

    #[test]
    fn shared_fixture_parse_cases() {
        let (fixture, specs) = fixture();
        for (key, text, expected) in &fixture.parse {
            let parsed = parse_text(&specs[key], text);
            match (parsed, expected) {
                (Some(value), Some(expected)) => {
                    assert!((value - expected).abs() < 1e-9, "{key} {text:?}: {value}")
                }
                (None, None) => {}
                _ => panic!("{key} {text:?}: got {parsed:?}, expected {expected:?}"),
            }
        }
    }

    #[test]
    fn shared_fixture_taper_cases() {
        let (fixture, specs) = fixture();
        for (key, plain, expected) in &fixture.normalize {
            let value = specs[key].normalize(*plain);
            assert!(
                (value - expected).abs() < 1e-9,
                "normalize {key} {plain}: {value}"
            );
        }
        for (key, normalized, expected) in &fixture.denormalize {
            let value = specs[key].denormalize(*normalized);
            assert!(
                (value - expected).abs() < 1e-6,
                "denormalize {key} {normalized}: {value}"
            );
        }
    }

    #[test]
    fn host_domain_round_trips() {
        let (_, specs) = fixture();
        let cutoff = specs["cutoff"];
        assert_eq!(cutoff.host_range(), (0.0, 1.0));
        let host = cutoff.to_host(1234.0);
        assert!((cutoff.from_host(host) - 1234.0).abs() < 1e-6);
        let mode = specs["mode"];
        assert_eq!(mode.host_range(), (0.0, 2.0));
        assert_eq!(mode.step_count(), 2);
        assert_eq!(mode.from_host(1.4), 1.0);
    }

    static TEST_SPECS: &[ParamSpec] = &[
        ParamSpec {
            name: "Gain",
            unit: "dB",
            precision: 1,
            smoothing_ms: 20.0,
            ..ParamSpec::new("gain", ParamKind::Float, -60.0, 12.0, 0.0)
        },
        ParamSpec {
            name: "Bypass",
            precision: 0,
            bypass: true,
            ..ParamSpec::new(BYPASS_KEY, ParamKind::Bool, 0.0, 1.0, 0.0)
        },
    ];

    #[test]
    fn store_clamps_tracks_changes_and_looks_up_by_id() {
        let store = ParamStore::new(TEST_SPECS);
        let gain = param_id("gain");
        let mut first = Vec::new();
        store.drain_dirty(|index, value| first.push((index, value)));
        assert_eq!(first.len(), 2, "everything is dirty at start");
        assert_eq!(store.set(gain, 99.0), Some(12.0));
        assert_eq!(store.get(gain), Some(12.0));
        let mut changed = Vec::new();
        store.drain_dirty(|index, value| changed.push((index, value)));
        assert_eq!(changed, vec![(0, 12.0)]);
        store.set(gain, 12.0);
        let mut none = Vec::new();
        store.drain_dirty(|index, _| none.push(index));
        assert!(none.is_empty(), "setting the same value isn't a change");
        assert_eq!(store.bypass_index(), Some(1));
        assert_eq!(store.get(12345), None);
    }

    #[test]
    fn audio_thread_reads_and_writes_do_not_allocate() {
        let store = ParamStore::new(TEST_SPECS);
        nova_alloc_check::assert_no_alloc(|| {
            let index = store.index_of(param_id("gain")).unwrap();
            store.set_at(index, -6.0);
            assert_eq!(store.get_at(index), -6.0);
        });
    }

    #[test]
    fn state_round_trips_and_defaults_missing_keys() {
        let store = ParamStore::new(TEST_SPECS);
        store.set(param_id("gain"), -6.0);
        let bytes = state::save(
            &store,
            "com.test",
            1,
            serde_json::json!({"page": "fx"}),
            serde_json::Value::Null,
        )
        .unwrap();
        let other = ParamStore::new(TEST_SPECS);
        let chunk = state::parse(&bytes, "com.test", 1, &state::no_migrations).unwrap();
        state::apply_params(&other, &chunk);
        assert_eq!(other.get(param_id("gain")), Some(-6.0));
        assert_eq!(chunk.editor["page"], "fx");

        let partial = br#"{"nova":1,"plugin":"com.test","version":1,"params":{"unknown":5}}"#;
        let chunk = state::parse(partial, "com.test", 1, &state::no_migrations).unwrap();
        state::apply_params(&other, &chunk);
        assert_eq!(
            other.get(param_id("gain")),
            Some(0.0),
            "missing key -> default"
        );
    }

    #[test]
    fn state_migrates_step_by_step_and_rejects_bad_input() {
        let v1 = br#"{"nova":1,"plugin":"com.test","version":1,"params":{"volume":-3}}"#;
        let migrate =
            |from: u32, value: &mut serde_json::Value| -> Result<(), state::MigrationError> {
                match from {
                    // v1 -> v2: "volume" was renamed "gain".
                    1 => {
                        let params = value["params"].as_object_mut().ok_or("no params")?;
                        if let Some(volume) = params.remove("volume") {
                            params.insert("gain".into(), volume);
                        }
                        Ok(())
                    }
                    // v2 -> v3: gain range doubled; halve stored values.
                    2 => {
                        let gain = value["params"]["gain"].as_f64().unwrap_or(0.0);
                        value["params"]["gain"] = (gain / 2.0).into();
                        Ok(())
                    }
                    _ => Err(format!("no migration from {from}").into()),
                }
            };
        let chunk = state::parse(v1, "com.test", 3, &migrate).unwrap();
        assert_eq!(chunk.version, 3);
        assert_eq!(chunk.params["gain"], -1.5);

        assert_eq!(
            state::parse(b"not json", "com.test", 1, &state::no_migrations),
            Err(state::StateError::Unrecognised)
        );
        assert!(matches!(
            state::parse(v1, "com.other", 1, &state::no_migrations),
            Err(state::StateError::WrongPlugin(_))
        ));
        assert_eq!(
            state::parse(v1, "com.test", 0, &state::no_migrations),
            Err(state::StateError::TooNew {
                saved: 1,
                current: 0
            })
        );
        // Foreign JSON goes through migration 0; without one it's rejected.
        assert!(matches!(
            state::parse(br#"{"gain":1.0}"#, "com.test", 1, &state::no_migrations),
            Err(state::StateError::Migration { from: 0, .. })
        ));
        // A chunk from a newer Nova is refused, not treated as legacy state.
        let migrate_anything = |_: u32, _: &mut serde_json::Value| Ok(());
        assert_eq!(
            state::parse(
                br#"{"nova":2,"plugin":"com.test","version":1,"params":{}}"#,
                "com.test",
                1,
                &migrate_anything
            ),
            Err(state::StateError::TooNewFormat {
                saved: 2,
                current: state::CHUNK_FORMAT
            })
        );
        // A version past u32 isn't truncated into an old one.
        assert!(matches!(
            state::parse(
                br#"{"nova":1,"plugin":"com.test","version":4294967297,"params":{}}"#,
                "com.test",
                3,
                &migrate_anything
            ),
            Err(state::StateError::TooNew { .. })
        ));
    }
}
