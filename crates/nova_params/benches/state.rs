//! Saving and loading a 256-parameter state chunk, the host's session save and load.
//!
//! `cargo bench -p nova_params --bench state`. Fixed sample counts, so a load spike during
//! divan's calibration can't shrink a sample to one iteration.

#![expect(
    clippy::unwrap_used,
    reason = "a benchmark: setup that fails ends it, as a failed test does"
)]

use std::hint::black_box;

use nova_params::state::{self, StateChunk};
use nova_params::{ParamKind, ParamSpec, ParamStore};
use serde_json::Value;

fn main() {
    divan::main();
}

fn store() -> ParamStore {
    let specs: Vec<ParamSpec> = (0..256)
        .map(|index| {
            let key: &'static str = Box::leak(format!("param_{index:03}").into_boxed_str());
            ParamSpec::new(key, ParamKind::Float, 0.0, 1.0, 0.5)
        })
        .collect();
    let store = ParamStore::new(Box::leak(specs.into_boxed_slice()));
    for index in 0..256 {
        store.set_at(index, index as f64 / 255.0);
    }
    store
}

#[divan::bench(sample_count = 200, sample_size = 20)]
fn save(bencher: divan::Bencher) {
    let store = store();
    bencher.bench_local(|| state::save(&store, "com.example", 1, Value::Null, Value::Null));
}

/// A chunk of the current version: read straight into the struct.
#[divan::bench(sample_count = 200, sample_size = 20)]
fn load(bencher: divan::Bencher) {
    let bytes = state::save(&store(), "com.example", 1, Value::Null, Value::Null).unwrap();
    bencher
        .bench_local(|| state::parse(black_box(&bytes), "com.example", 1, &state::no_migrations));
}

/// A chunk one version old: read through `serde_json::Value` and migrated.
#[divan::bench(sample_count = 200, sample_size = 20)]
fn load_migrating(bencher: divan::Bencher) {
    let bytes = state::save(&store(), "com.example", 1, Value::Null, Value::Null).unwrap();
    let migrate = |_: u32, _: &mut Value| Ok(());
    bencher.bench_local(|| -> Result<StateChunk, _> {
        state::parse(black_box(&bytes), "com.example", 2, &migrate)
    });
}
