//! Plugins inside plugins: Nova Rack (examples/rack) loaded as a CLAP, hosting Nova Gain,
//! Nova Latency Probe or another rack through its own copy of this crate. Audio,
//! parameters, state, latency (reported up and changed live), transport, CLAP thread
//! identity at every level, the recursion guard, and the child's editor embedded through
//! the rack's (an empty rack's editor opens empty).
//!
//! Runs without libtest's harness: AppKit needs the process's main thread, and every
//! instance here belongs to the thread that created it. `cargo test -p nova_plugin_host
//! --test nesting -- <filter>` runs the tests whose name contains it.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stdout,
    reason = "a test program with its own `main`: a step that fails panics, and each that \
              passes prints its name; what it uses depends on the target"
)]
#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

mod common;

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use nova_graph::{EventBuffer, Node, Transport};
use nova_plugin_host::nesting::{HostingChain, NestingLimits, RecursionLimit};
use nova_plugin_host::{
    ClapInstance, ClapProcessor, HostError, HostInfo, HostRequest, RecursionError, Tail,
    load_nested,
};

const GAIN: &str = "com.freqlab.nova-gain";
const PROBE: &str = "com.freqlab.nova-latency-probe";
const SYNTH: &str = "com.freqlab.nova-synth";
const RACK: &str = "com.freqlab.nova-rack";
/// Nova Gain's `gain` (-60..12 dB) and the probe's `latency_frames` (0..4096).
const GAIN_DB: u32 = 0x1b54_26fe;
const PROBE_LATENCY: u32 = 0x4f4c_0eb0;
/// The probe's test-output switch, and its Host Tempo output (on while the switch is),
/// whose CLAP value is normalised over 0..999 BPM.
const PROBE_REPORT: u32 = 0x4255_cd42;
const PROBE_HOST_TEMPO: u32 = 0x4c43_212b;
const PROBE_TEMPO_RANGE: f64 = 999.0;
/// Nova Synth's `release`, which its tail follows.
const SYNTH_RELEASE: u32 = 0x1036_ae7e;
/// The rack's parameters (examples/rack/src-plugin/params.lock).
const MACRO: u32 = 0x36a3_cad3;
const CHILD_LATENCY: u32 = 0x1189_e0dc;
const MONITOR: u32 = 0x763e_0219;
const THREAD_VIOLATIONS: u32 = 0x763d_b46e;
const STATUS: u32 = 0x3a4b_77ef;
const RECURSION: f64 = 3.0;
const BLOCK: usize = 256;

struct Plugins {
    gain: PathBuf,
    probe: PathBuf,
    synth: PathBuf,
    rack: PathBuf,
}

fn plugins() -> &'static Plugins {
    static PLUGINS: OnceLock<Plugins> = OnceLock::new();
    PLUGINS.get_or_init(|| {
        let dir = common::scratch("nesting");
        Plugins {
            gain: common::gain(&dir),
            probe: common::latency_probe(&dir),
            synth: common::synth(&dir),
            rack: common::bundle(
                &dir,
                "Nova Rack",
                &common::built_library("nova_rack", "nova_rack"),
            ),
        }
    })
}

/// A rack state (examples/rack/src-plugin/src/state.rs): magic, version, the JSON
/// configuration's length, the configuration, then the child's own state.
fn rack_state(config: serde_json::Value, child_state: &[u8]) -> Vec<u8> {
    let config = serde_json::to_vec(&config).unwrap();
    let mut bytes = b"NOVARACK".to_vec();
    bytes.extend_from_slice(&1_u32.to_le_bytes());
    bytes.extend_from_slice(&(config.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&config);
    bytes.extend_from_slice(child_state);
    bytes
}

fn rack_config(state: &[u8]) -> serde_json::Value {
    let length = u32::from_le_bytes(state[12..16].try_into().unwrap()) as usize;
    serde_json::from_slice(&state[16..16 + length]).unwrap()
}

fn child(path: &std::path::Path, id: &str) -> serde_json::Value {
    serde_json::json!({ "path": path, "id": id })
}

fn rack() -> ClapInstance {
    ClapInstance::load(&plugins().rack, RACK, &HostInfo::default()).expect("load Nova Rack")
}

/// A rack hosting `id` from `path` with `config` merged in.
fn rack_hosting(path: &std::path::Path, id: &str, config: serde_json::Value) -> ClapInstance {
    let mut rack = rack();
    let mut full = serde_json::json!({ "child": child(path, id) });
    if let (Some(full), Some(extra)) = (full.as_object_mut(), config.as_object()) {
        full.extend(extra.clone());
    }
    rack.load_state(&rack_state(full, &[]))
        .expect("the rack takes its state");
    rack
}

fn status(rack: &ClapInstance) -> (f64, String) {
    let value = rack.param_value(STATUS).unwrap();
    (value, rack.param_to_text(STATUS, value).unwrap_or_default())
}

/// Nova Gain's state at `db`.
fn gain_state(db: f64) -> Vec<u8> {
    let mut gain = ClapInstance::load(&plugins().gain, GAIN, &HostInfo::default()).unwrap();
    let value = gain.text_to_param(GAIN_DB, &format!("{db} dB")).unwrap();
    gain.set_param(GAIN_DB, value).unwrap();
    gain.save_state().unwrap()
}

/// The Macro value that sets Nova Gain to `db` (the Macro spans the child parameter's
/// CLAP range, whatever its units).
fn macro_for_db(db: f64) -> f64 {
    (db + 60.0) / 72.0
}

/// Runs `blocks` blocks of a constant 1.0 (or an impulse at 0 with `impulse`) and returns
/// the left output.
fn run(
    processor: &mut ClapProcessor,
    blocks: usize,
    impulse: bool,
    transport: Option<&Transport>,
) -> Vec<f32> {
    let mut left = Vec::new();
    let events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    let mut output = vec![vec![0.0; BLOCK]; 2];
    for block in 0..blocks {
        let mut input = vec![vec![if impulse { 0.0 } else { 1.0 }; BLOCK]; 2];
        if impulse && block == 0 {
            input[0][0] = 1.0;
        }
        events_out.clear();
        processor.process_block(
            BLOCK,
            &input,
            &mut output,
            (&events_in, &mut events_out),
            transport,
        );
        left.extend_from_slice(&output[0]);
    }
    left
}

fn level(left: &[f32]) -> f32 {
    *left.last().unwrap()
}

fn db(value: f32) -> f64 {
    20.0 * f64::from(value).log10()
}

/// Polls `instance` (serving the rack's main-thread side, which polls its child) until
/// `done` says so, for at most two seconds; returns everything it asked for.
fn poll_until(
    instance: &mut ClapInstance,
    mut done: impl FnMut(&ClapInstance, &[HostRequest]) -> bool,
) -> Vec<HostRequest> {
    let start = Instant::now();
    let mut requests = Vec::new();
    while start.elapsed() < Duration::from_secs(2) {
        requests.extend(instance.poll());
        if done(instance, &requests) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    requests
}

fn audio_passes_through_the_child_and_the_macro_drives_its_parameter() {
    let mut rack = rack_hosting(
        &plugins().gain,
        GAIN,
        serde_json::json!({ "map_param": GAIN_DB }),
    );
    assert_eq!(status(&rack), (0.0, format!("hosting {GAIN}")));
    assert_eq!(rack.descriptor().name, "Nova Rack");

    let mut processor = rack.activate(48_000.0, 1, BLOCK as u32).unwrap();
    let unity = run(&mut processor, 4, false, None);
    assert!((level(&unity) - 1.0).abs() < 1e-4, "{}", level(&unity));
    // While active: the host's change reaches the child as an event in the next block,
    // then Nova Gain's smoothing (20 ms, exponential).
    rack.set_param(MACRO, macro_for_db(-6.0)).unwrap();
    let ramped = run(&mut processor, 60, false, None);
    assert!(
        (db(level(&ramped)) + 6.0).abs() < 0.05,
        "{}",
        db(level(&ramped))
    );
    drop(processor);

    // While inactive: flushed to the child at once.
    rack.set_param(MACRO, macro_for_db(-12.0)).unwrap();
    assert!((rack.param_value(MACRO).unwrap() - macro_for_db(-12.0)).abs() < 1e-9);
    let mut processor = rack.activate(48_000.0, 1, BLOCK as u32).unwrap();
    let quiet = run(&mut processor, 12, false, None);
    assert!(
        (db(level(&quiet)) + 12.0).abs() < 0.05,
        "{}",
        db(level(&quiet))
    );
}

fn the_rack_state_carries_the_child_and_its_state() {
    let mut first = rack_hosting(
        &plugins().gain,
        GAIN,
        serde_json::json!({ "map_param": GAIN_DB }),
    );
    first.set_param(MACRO, macro_for_db(-12.0)).unwrap();
    let saved = first.save_state().unwrap();
    assert_eq!(&saved[..8], b"NOVARACK");
    let config = rack_config(&saved);
    assert_eq!(config["child"]["id"], GAIN);
    assert!((config["macro"].as_f64().unwrap() - macro_for_db(-12.0)).abs() < 1e-9);
    drop(first);

    // A fresh rack loads the same child with the same state.
    let mut second = rack();
    second.load_state(&saved).unwrap();
    assert_eq!(status(&second).0, 0.0);
    assert!((second.param_value(MACRO).unwrap() - macro_for_db(-12.0)).abs() < 1e-9);
    let mut processor = second.activate(48_000.0, 1, BLOCK as u32).unwrap();
    let left = run(&mut processor, 4, false, None);
    assert!(
        (db(level(&left)) + 12.0).abs() < 0.05,
        "{}",
        db(level(&left))
    );
    drop(processor);

    // The child's own state (not the Macro) is what restores its gain: the same child
    // bytes under a configuration whose Macro says something else.
    let mut config = rack_config(&saved);
    config["macro"] = serde_json::json!(1.0);
    let length = u32::from_le_bytes(saved[12..16].try_into().unwrap()) as usize;
    let mut third = rack();
    third
        .load_state(&rack_state(config, &saved[16 + length..]))
        .unwrap();
    let mut processor = third.activate(48_000.0, 1, BLOCK as u32).unwrap();
    let left = run(&mut processor, 4, false, None);
    assert!(
        (db(level(&left)) + 12.0).abs() < 0.05,
        "{}",
        db(level(&left))
    );
    drop(processor);

    // A state from a child the rack can't load is kept, and saved again unchanged.
    let missing = rack_state(
        serde_json::json!({ "child": child(std::path::Path::new("/nowhere/Gone.clap"), GAIN) }),
        b"opaque child state",
    );
    let mut fourth = rack();
    fourth.load_state(&missing).unwrap();
    assert_eq!(status(&fourth).0, 2.0, "{}", status(&fourth).1);
    let again = fourth.save_state().unwrap();
    assert!(again.ends_with(b"opaque child state"));
    assert!(fourth.load_state(b"not a rack state").is_err());
}

fn child_latency_reaches_the_host_and_a_change_restarts_the_rack() {
    let mut rack = rack_hosting(
        &plugins().probe,
        PROBE,
        serde_json::json!({ "map_param": PROBE_LATENCY }),
    );
    rack.set_param(MACRO, 64.0 / 4096.0).unwrap();
    let mut processor = rack.activate(48_000.0, 1, BLOCK as u32).unwrap();
    assert_eq!(rack.query_latency(), Some(64));
    assert_eq!(processor.latency(), 64);
    assert_eq!(rack.param_value(CHILD_LATENCY), Some(64.0));
    let left = run(&mut processor, 2, true, None);
    assert_eq!(left.iter().position(|sample| *sample != 0.0), Some(64));

    // The child's latency follows the Macro at once; the child asks its host (the rack)
    // to restart, and the rack asks its own.
    rack.set_param(MACRO, 128.0 / 4096.0).unwrap();
    run(&mut processor, 2, false, None);
    let requests = poll_until(&mut rack, |_, requests| {
        requests.contains(&HostRequest::Restart)
    });
    assert!(requests.contains(&HostRequest::Restart), "{requests:?}");
    rack.deactivate(processor).unwrap();
    let mut processor = rack.activate(48_000.0, 1, BLOCK as u32).unwrap();
    assert_eq!(rack.query_latency(), Some(128));
    assert_eq!(processor.latency(), 128);
    let left = run(&mut processor, 2, true, None);
    assert_eq!(left.iter().position(|sample| *sample != 0.0), Some(128));
    drop(processor);
    // Every CLAP call on its thread, at both levels: the rack's latency.changed (and the
    // probe's, inside the rack) from activate on the main thread.
    poll_until(&mut rack, |_, _| false);
    assert!(
        rack.thread_violations().is_empty(),
        "{:?}",
        rack.thread_violations()
    );
    assert_eq!(rack.param_value(THREAD_VIOLATIONS), Some(0.0));
}

fn threads_latency_and_state_hold_through_two_racks() {
    // outer rack > inner rack > probe (100 samples, from the probe's own state).
    let mut probe = ClapInstance::load(&plugins().probe, PROBE, &HostInfo::default()).unwrap();
    let frames = probe.text_to_param(PROBE_LATENCY, "100").unwrap();
    probe.set_param(PROBE_LATENCY, frames).unwrap();
    let probe_state = probe.save_state().unwrap();
    drop(probe);
    let inner = rack_state(
        serde_json::json!({ "child": child(&plugins().probe, PROBE) }),
        &probe_state,
    );
    let outer = rack_state(
        serde_json::json!({ "child": child(&plugins().rack, RACK) }),
        &inner,
    );
    let mut rack = rack();
    rack.load_state(&outer).unwrap();
    assert_eq!(status(&rack).0, 0.0, "{}", status(&rack).1);
    let mut processor = rack.activate(48_000.0, 1, BLOCK as u32).unwrap();
    assert_eq!(
        rack.query_latency(),
        Some(100),
        "reported up through both racks"
    );
    let left = run(&mut processor, 2, true, None);
    assert_eq!(left.iter().position(|sample| *sample != 0.0), Some(100));
    drop(processor);
    let mut processor = rack.activate(44_100.0, 32, 128).unwrap();
    run(&mut processor, 4, false, None);
    drop(processor);
    // Each level's host checks the level below: the probe's latency.changed and
    // callbacks against the inner rack's thread identity, the inner rack's against the
    // outer's, the outer's against this test's.
    poll_until(&mut rack, |_, _| false);
    assert!(
        rack.thread_violations().is_empty(),
        "{:?}",
        rack.thread_violations()
    );
    assert_eq!(rack.param_value(THREAD_VIOLATIONS), Some(0.0));
    // Saved and reloaded, the whole nest comes back.
    let saved = rack.save_state().unwrap();
    let mut again = self::rack();
    again.load_state(&saved).unwrap();
    let _processor = again.activate(48_000.0, 1, BLOCK as u32).unwrap();
    assert_eq!(again.query_latency(), Some(100));
}

fn a_tail_change_passes_up_from_the_audio_thread_at_every_level() {
    // outer rack (Macro > inner Macro) > inner rack (Macro > release) > Nova Synth. A
    // release change makes the synth call tail.changed, an audio-thread-only call, on the
    // inner rack's host; each rack passes it up from its own audio thread. Each level's
    // thread check (in its own copy of this crate) must see its caller's audio thread as
    // the audio thread, or it counts a violation.
    let inner = rack_state(
        serde_json::json!({ "child": child(&plugins().synth, SYNTH), "map_param": SYNTH_RELEASE }),
        &[],
    );
    let mut rack = rack();
    rack.load_state(&rack_state(
        serde_json::json!({ "child": child(&plugins().rack, RACK), "map_param": MACRO }),
        &inner,
    ))
    .unwrap();
    assert_eq!(status(&rack).0, 0.0, "{}", status(&rack).1);
    rack.set_param(MACRO, 0.1).unwrap();
    let mut processor = rack.activate(48_000.0, 1, BLOCK as u32).unwrap();
    let Some(Tail::Samples(short)) = rack.tail() else {
        panic!("the synth's tail, through two racks: {:?}", rack.tail());
    };
    rack.set_param(MACRO, 0.9).unwrap();
    let start = Instant::now();
    let mut requests = Vec::new();
    while !requests.contains(&HostRequest::TailChanged) && start.elapsed() < Duration::from_secs(3)
    {
        run(&mut processor, 1, false, None);
        requests.extend(rack.poll());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(requests.contains(&HostRequest::TailChanged), "{requests:?}");
    let Some(Tail::Samples(long)) = rack.tail() else {
        panic!("{:?}", rack.tail());
    };
    assert!(
        long > short,
        "a longer release, a longer tail: {short} -> {long}"
    );
    drop(processor);
    poll_until(&mut rack, |_, _| false);
    assert!(
        rack.thread_violations().is_empty(),
        "{:?}",
        rack.thread_violations()
    );
    assert_eq!(rack.param_value(THREAD_VIOLATIONS), Some(0.0));
}

fn the_hosts_transport_reaches_a_nested_child() {
    // outer rack > inner rack > probe reporting the tempo it sees. The inner rack monitors
    // the probe's Host Tempo, the outer rack the inner's Monitor.
    let probe_state = {
        let mut probe = ClapInstance::load(&plugins().probe, PROBE, &HostInfo::default()).unwrap();
        probe.set_param(PROBE_REPORT, 1.0).unwrap();
        probe.save_state().unwrap()
    };
    let inner = rack_state(
        serde_json::json!({
            "child": child(&plugins().probe, PROBE),
            "monitor_param": PROBE_HOST_TEMPO,
        }),
        &probe_state,
    );
    let mut rack = rack();
    rack.load_state(&rack_state(
        serde_json::json!({ "child": child(&plugins().rack, RACK), "monitor_param": MONITOR }),
        &inner,
    ))
    .expect("the rack takes its state");
    let mut processor = rack.activate(48_000.0, 1, BLOCK as u32).unwrap();
    let transport = Transport {
        playing: true,
        tempo: Some(133.0),
        position_beats: Some(4.0),
        ..Transport::default()
    };
    let tempo_seen = |rack: &ClapInstance| {
        rack.param_value(MONITOR)
            .map(|value| value * PROBE_TEMPO_RANGE)
    };
    let start = Instant::now();
    while tempo_seen(&rack).is_none_or(|tempo| (tempo - 133.0).abs() > 1e-6)
        && start.elapsed() < Duration::from_secs(3)
    {
        run(&mut processor, 1, false, Some(&transport));
        rack.poll();
        std::thread::sleep(Duration::from_millis(5));
    }
    let tempo = tempo_seen(&rack).unwrap();
    assert!(
        (tempo - 133.0).abs() < 1e-6,
        "the probe two racks down saw {tempo} BPM, not 133"
    );
}

fn the_recursion_guard_refuses_typed_and_through_racks() {
    let info = HostInfo::default();
    // Directly: a rack whose chain already holds the rack may not load it again when the
    // limit is one of each.
    let one_each = NestingLimits {
        max_depth: 8,
        max_same_plugin: 1,
    };
    let inside_rack = HostingChain::new(one_each).child(RACK).unwrap();
    match load_nested(&plugins().rack, RACK, &info, &inside_rack) {
        Err(HostError::Recursion(RecursionError { chain, limit })) => {
            assert_eq!(chain, [RACK, RACK]);
            assert_eq!(limit, RecursionLimit::SamePlugin(1));
        }
        Err(other) => panic!("{other}"),
        Ok(_) => panic!("a rack loaded itself"),
    }
    let shallow = NestingLimits {
        max_depth: 2,
        max_same_plugin: 8,
    };
    let deep = HostingChain::new(shallow)
        .child("com.example.host-plugin")
        .unwrap()
        .child(RACK)
        .unwrap();
    let error = load_nested(&plugins().gain, GAIN, &info, &deep)
        .err()
        .unwrap();
    assert!(
        matches!(&error, HostError::Recursion(RecursionError { limit: RecursionLimit::Depth(2), chain }) if chain.len() == 3),
        "{error}"
    );
    assert!(error.to_string().contains("recursion guard"), "{error}");
    let nested = load_nested(&plugins().gain, GAIN, &info, &inside_rack).unwrap();
    assert_eq!(nested.chain.ids(), [RACK, GAIN]);
    assert_eq!(nested.instance.descriptor().id, GAIN);
    drop(nested);

    // A rack told to load itself with its own state, endlessly: the guard stops it at
    // the fourth rack, and the reason comes up to the outermost one, which still passes
    // audio.
    let endless = rack_state(
        serde_json::json!({
            "child": child(&plugins().rack, RACK),
            "child_inherits_state": true,
            "nesting": { "max_depth": 8, "max_same_plugin": 3 },
        }),
        &[],
    );
    let mut rack = rack();
    rack.load_state(&endless).unwrap();
    let (code, text) = status(&rack);
    assert_eq!(code, RECURSION, "{text}");
    assert!(text.contains("recursion guard"), "{text}");
    assert!(
        text.contains("appear 4 times") && text.contains("limit 3"),
        "{text}"
    );
    let mut processor = rack.activate(48_000.0, 1, BLOCK as u32).unwrap();
    assert_eq!(level(&run(&mut processor, 2, false, None)), 1.0);
    drop(processor);

    // Depth: rack > rack > gain under a limit of two plugins.
    let gain_inside = rack_state(
        serde_json::json!({ "child": child(&plugins().gain, GAIN) }),
        &[],
    );
    let too_deep = rack_state(
        serde_json::json!({
            "child": child(&plugins().rack, RACK),
            "nesting": { "max_depth": 2, "max_same_plugin": 8 },
        }),
        &gain_inside,
    );
    let mut rack = self::rack();
    rack.load_state(&too_deep).unwrap();
    let (code, text) = status(&rack);
    assert_eq!(code, RECURSION, "{text}");
    assert!(text.contains("3 plugins deep (limit 2)"), "{text}");

    // The default limits let a rack hold a rack holding a plugin.
    let gain_at_minus_12 = rack_state(
        serde_json::json!({ "child": child(&plugins().gain, GAIN) }),
        &gain_state(-12.0),
    );
    let two_racks = rack_state(
        serde_json::json!({ "child": child(&plugins().rack, RACK) }),
        &gain_at_minus_12,
    );
    let mut rack = self::rack();
    rack.load_state(&two_racks).unwrap();
    assert_eq!(status(&rack).0, 0.0, "{}", status(&rack).1);
    let mut processor = rack.activate(48_000.0, 1, BLOCK as u32).unwrap();
    let left = run(&mut processor, 4, false, None);
    assert!(
        (db(level(&left)) + 12.0).abs() < 0.05,
        "{}",
        db(level(&left))
    );
}

#[cfg(target_os = "macos")]
fn the_childs_editor_embeds_through_the_racks() {
    use std::ptr::NonNull;

    use nova_plugin_host::GuiApi;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSBackingStoreType, NSWindow, NSWindowStyleMask};
    use objc2_foundation::{NSDate, NSPoint, NSRect, NSRunLoop, NSSize};
    use raw_window_handle::{AppKitWindowHandle, RawWindowHandle};

    /// The rack's editor size with no child editor in it, and its minimum (examples/rack,
    /// `EMPTY_EDITOR`).
    const EMPTY_EDITOR: (u32, u32) = (400, 120);

    let mtm = MainThreadMarker::new().expect("the test runs on the main thread");
    let _app = NSApplication::sharedApplication(mtm);
    // Far off any screen, never ordered front: nothing appears.
    let frame = NSRect::new(
        NSPoint::new(-30_000.0, -30_000.0),
        NSSize::new(900.0, 700.0),
    );
    // SAFETY: plain AppKit window creation on the main thread.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            mtm.alloc(),
            frame,
            NSWindowStyleMask::Borderless,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // SAFETY: the window is owned by this `Retained`, which outlives every use of it.
    unsafe { window.setReleasedWhenClosed(false) };
    let view = window.contentView().expect("a content view");
    let pump = |seconds: f64| {
        let until = NSDate::dateWithTimeIntervalSinceNow(seconds);
        NSRunLoop::currentRunLoop().runUntilDate(&until);
    };
    let handle = RawWindowHandle::AppKit(AppKitWindowHandle::new(NonNull::from(&*view).cast()));

    // Nova Gain's own editor size, to compare with what the racks report.
    let mut gain = ClapInstance::load(&plugins().gain, GAIN, &HostInfo::default()).unwrap();
    gain.create_gui(GuiApi::Cocoa, false).unwrap();
    let gain_size = gain.gui_size().unwrap();
    gain.destroy_gui();
    drop(gain);

    // An empty rack's editor opens empty; a child loaded while it is open is embedded in
    // it, and goes again when a state without one is loaded.
    let mut empty = rack();
    assert!(empty.has_gui());
    let before = view.subviews().count();
    empty.create_gui(GuiApi::Cocoa, false).expect("gui.create");
    empty.set_gui_parent(handle).expect("gui.set_parent");
    empty.show_gui().expect("gui.show");
    assert_eq!(
        empty.gui_size(),
        Some(EMPTY_EDITOR),
        "the empty editor's size"
    );
    assert!(empty.can_resize_gui());
    assert_eq!(
        empty.adjust_gui_size(1, 1),
        Some(EMPTY_EDITOR),
        "it may grow, not shrink"
    );
    empty
        .load_state(&rack_state(
            serde_json::json!({ "child": child(&plugins().gain, GAIN) }),
            &[],
        ))
        .unwrap();
    pump(0.3);
    assert!(
        view.subviews().count() > before,
        "the loaded child's editor is inside the host's view"
    );
    assert_eq!(empty.gui_size(), Some(gain_size), "the child's size");
    empty
        .load_state(&rack_state(serde_json::json!({}), &[]))
        .unwrap();
    pump(0.2);
    assert_eq!(view.subviews().count(), before, "the child's editor went");
    assert_eq!(empty.gui_size(), Some(EMPTY_EDITOR));
    empty.hide_gui().expect("gui.hide");
    empty.destroy_gui();
    drop(empty);

    let one_level = rack_hosting(&plugins().gain, GAIN, serde_json::json!({}));
    let inner = rack_state(
        serde_json::json!({ "child": child(&plugins().gain, GAIN) }),
        &[],
    );
    let mut two_levels = rack();
    two_levels
        .load_state(&rack_state(
            serde_json::json!({ "child": child(&plugins().rack, RACK) }),
            &inner,
        ))
        .unwrap();
    for (name, mut rack) in [("one rack", one_level), ("two racks", two_levels)] {
        assert!(rack.is_gui_api_supported(GuiApi::Cocoa, false), "{name}");
        assert!(!rack.is_gui_api_supported(GuiApi::Cocoa, true), "{name}");
        let before = view.subviews().count();
        rack.create_gui(GuiApi::Cocoa, false).expect("gui.create");
        rack.set_gui_parent(handle).expect("gui.set_parent");
        rack.show_gui().expect("gui.show");
        pump(0.3);
        assert!(
            view.subviews().count() > before,
            "{name}: Nova Gain's editor is inside the host's view"
        );
        assert_eq!(rack.gui_size(), Some(gain_size), "{name}: the child's size");
        for _ in 0..5 {
            rack.poll();
            pump(0.05);
        }
        rack.hide_gui().expect("gui.hide");
        rack.destroy_gui();
        pump(0.2);
        assert_eq!(
            view.subviews().count(),
            before,
            "{name}: destroying the rack's editor removed the child's"
        );
    }

    // Two Nova builds' editors at once in one process: Nova Gain's through a rack and
    // Nova Synth's directly. Both binaries link wry; with the same wry source (one
    // checkout) their Objective-C classes have the same names, and objc2 reuses the class
    // the first binary registered.
    let mut rack = rack_hosting(&plugins().gain, GAIN, serde_json::json!({}));
    let mut synth = ClapInstance::load(&plugins().synth, SYNTH, &HostInfo::default()).unwrap();
    let before = view.subviews().count();
    for instance in [&mut rack, &mut synth] {
        instance
            .create_gui(GuiApi::Cocoa, false)
            .expect("gui.create");
        instance.set_gui_parent(handle).expect("gui.set_parent");
        instance.show_gui().expect("gui.show");
    }
    pump(0.5);
    assert!(
        view.subviews().count() >= before + 2,
        "both editors are in the window"
    );
    rack.destroy_gui();
    synth.destroy_gui();
    pump(0.2);
    assert_eq!(view.subviews().count(), before);
    window.close();
}

fn main() {
    let filter = std::env::args().skip(1).find(|arg| !arg.starts_with('-'));
    let tests: &[(&str, fn())] = &[
        (
            "audio_passes_through_the_child_and_the_macro_drives_its_parameter",
            audio_passes_through_the_child_and_the_macro_drives_its_parameter,
        ),
        (
            "the_rack_state_carries_the_child_and_its_state",
            the_rack_state_carries_the_child_and_its_state,
        ),
        (
            "child_latency_reaches_the_host_and_a_change_restarts_the_rack",
            child_latency_reaches_the_host_and_a_change_restarts_the_rack,
        ),
        (
            "threads_latency_and_state_hold_through_two_racks",
            threads_latency_and_state_hold_through_two_racks,
        ),
        (
            "a_tail_change_passes_up_from_the_audio_thread_at_every_level",
            a_tail_change_passes_up_from_the_audio_thread_at_every_level,
        ),
        (
            "the_hosts_transport_reaches_a_nested_child",
            the_hosts_transport_reaches_a_nested_child,
        ),
        (
            "the_recursion_guard_refuses_typed_and_through_racks",
            the_recursion_guard_refuses_typed_and_through_racks,
        ),
        #[cfg(target_os = "macos")]
        (
            "the_childs_editor_embeds_through_the_racks",
            the_childs_editor_embeds_through_the_racks,
        ),
    ];
    for (name, test) in tests {
        if filter
            .as_deref()
            .is_some_and(|filter| !name.contains(filter))
        {
            continue;
        }
        test();
        println!("test {name} ... ok");
    }
}
