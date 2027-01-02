//! The rack's state saved and restored from a thread other than its main thread, as
//! pluginval and some hosts do: the parameters' values are the ones the host set, both
//! ways, though the hosted plugin's part waits for the main thread.

#![expect(
    clippy::expect_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests)"
)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use nova_host_kit::plugin::Isolation;
use nova_host_kit::rack::{RackAudio, RackEntry, RackKind, RackNetwork, RackSpec, UiSource};
use nova_host_kit::slot::LatencyMode;
use nova_host_kit::snapshot::{HostSnapshot, RackSnapshot};
use nova_plugin_api::testing::NativeTestHost;
use nova_plugin_api::{
    InputEvent, LoadedFormat, LogConfig, ParamValueEvent, PluginDescriptor, PluginFeature, State,
};

const ID: &str = "com.freqlab.test.rack-state-threads";
const BYPASS: u32 = 1;
const MACROS: [u32; 4] = [10, 11, 12, 13];

static DESCRIPTORS: [PluginDescriptor; 1] = [PluginDescriptor {
    id: ID,
    name: "Rack State Threads",
    vendor: "Freqlab",
    url: "",
    manual_url: "",
    support_url: "",
    version: "0.1.0",
    description: "",
    features: &[PluginFeature::AudioEffect],
    auv2: None,
    vst3: None,
    lv2: None,
    aax: None,
}];

static SPECS: [RackSpec; 1] = [RackSpec {
    plugin_id: ID,
    name: "Rack State Threads",
    kind: RackKind::Effect,
    audio: RackAudio::new(&[nova_plugin_api::layout::IoConfig::STEREO], &[]),
    macro_ids: &MACROS,
    bypass_id: BYPASS,
    ui: UiSource::DevServer("http://127.0.0.1:1"),
    editor_helper: &[],
    product: "Nova Rack State Threads Test",
    setup: None,
    network: RackNetwork {
        connect: &[],
        images: &[],
    },
    isolation: Isolation::OutOfProcess,
    latency: LatencyMode::Exact,
}];

static ENTRY: RackEntry = RackEntry::new(
    &DESCRIPTORS,
    &SPECS,
    LogConfig::new("nova-rack-state-threads-test", None),
);

fn set(host: &mut NativeTestHost, values: &[(u32, f64)]) {
    let events: Vec<_> = values
        .iter()
        .map(|&(param_id, value)| {
            InputEvent::ParamValue(ParamValueEvent {
                time: 0,
                param_id,
                value,
                note_id: -1,
                port_index: -1,
                channel: -1,
                key: -1,
            })
        })
        .collect();
    host.flush_params(&events).expect("flush");
}

/// The tests one at a time, each with the rack's files in a fresh folder of its own.
static SERIAL: Mutex<()> = Mutex::new(());

fn data_folder(test: &str) -> (MutexGuard<'static, ()>, PathBuf) {
    let guard = SERIAL.lock().unwrap_or_else(|poison| poison.into_inner());
    let data = std::env::temp_dir().join(format!(
        "nova-rack-state-threads-{test}-{}",
        std::process::id()
    ));
    // SAFETY: the tests in this binary run one at a time (`SERIAL`) and set it before the
    // rack reads it; nothing else in the binary reads the environment.
    unsafe { std::env::set_var(nova_host_kit::rack::DATA_ENV, &data) };
    (guard, data)
}

#[test]
fn values_set_before_an_off_thread_save_are_in_it_and_an_off_thread_restore_sets_them() {
    let (_serial, data) = data_folder("save");
    let mut host = NativeTestHost::new(&ENTRY, ID, LoadedFormat::Clap).expect("the rack");
    assert!(
        host.instance().activation_needs_main_thread(),
        "a rack tells the backend to activate it on the main thread"
    );
    let state = host.instance().state().expect("a state extension");
    let params = host.instance().params();

    // A main-thread save first, which the rack keeps for saves from other threads.
    set(&mut host, &[(MACROS[1], 0.2)]);
    state.save_state().expect("save");
    set(&mut host, &[(MACROS[1], 0.9), (BYPASS, 1.0)]);

    let saver = state.clone();
    let bytes = thread::spawn(move || saver.save_state().expect("save").state.bytes)
        .join()
        .unwrap();
    let saved = RackSnapshot::decode(&bytes)
        .expect("a rack state")
        .into_single();
    assert_eq!(
        saved.settings.macro_values[1], 0.9,
        "the value set after the last main-thread save"
    );
    assert!(saved.settings.bypass);

    set(&mut host, &[(MACROS[1], 0.4), (BYPASS, 0.0)]);
    let restorer = state.clone();
    thread::spawn(move || restorer.restore_state(State { bytes }).expect("restore"))
        .join()
        .unwrap();
    assert_eq!(
        params.get_value(MACROS[1]).unwrap(),
        0.9,
        "at once, before the main thread runs"
    );
    assert_eq!(params.get_value(BYPASS).unwrap(), 1.0);

    drop(host);
    let _ = std::fs::remove_dir_all(&data);
}

/// A state whose bypass and macros hold values that tell restore `n` apart.
fn numbered_state(n: usize) -> (Vec<u8>, bool, f64) {
    let mut snapshot = HostSnapshot::default();
    let bypass = n % 2 == 1;
    let value = (n % 97) as f64 / 100.0;
    snapshot.settings.bypass = bypass;
    snapshot.settings.macro_values = vec![value; MACROS.len()];
    (snapshot.encode(), bypass, value)
}

#[test]
fn a_restore_off_the_main_thread_is_not_undone_by_an_earlier_one_the_main_thread_applies() {
    let (_serial, data) = data_folder("overlap");
    let mut host = NativeTestHost::new(&ENTRY, ID, LoadedFormat::Clap).expect("the rack");
    let state = host.instance().state().expect("a state extension");
    let params = host.instance().params();
    let done = Arc::new(AtomicBool::new(false));

    // Restores from a host thread, each read back at once, while the main thread applies
    // the earlier ones as fast as it can.
    let restorer = {
        let (done, params) = (done.clone(), params.clone());
        thread::spawn(move || {
            let mut stale = Vec::new();
            for n in 0..5_000 {
                let (bytes, bypass, value) = numbered_state(n);
                state.restore_state(State { bytes }).expect("restore");
                // Read back for a while: the main thread may be mid-way through an
                // earlier state, and must not write its values over this one's.
                let started = Instant::now();
                while started.elapsed() < Duration::from_micros(200) {
                    let read = (
                        params.get_value(BYPASS).unwrap(),
                        params.get_value(MACROS[2]).unwrap(),
                    );
                    if read != (f64::from(u8::from(bypass)), value) {
                        stale.push((n, read));
                        break;
                    }
                }
            }
            done.store(true, Ordering::Release);
            stale
        })
    };
    while !done.load(Ordering::Acquire) {
        host.run_main_thread();
    }
    let stale = restorer.join().unwrap();
    assert!(
        stale.is_empty(),
        "{} restores read back another state's values, first {:?}",
        stale.len(),
        stale.first()
    );
    // The main thread catches up with the last one.
    host.run_main_thread();
    let (_, bypass, value) = numbered_state(4_999);
    assert_eq!(
        params.get_value(BYPASS).unwrap(),
        f64::from(u8::from(bypass))
    );
    assert_eq!(params.get_value(MACROS[0]).unwrap(), value);

    drop(host);
    let _ = std::fs::remove_dir_all(&data);
}
