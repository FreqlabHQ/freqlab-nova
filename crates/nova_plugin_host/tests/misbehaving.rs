//! Plugins that misbehave on purpose (`examples/misbehaving_plugin.rs`), hosted in this
//! process: everything the host can survive it survives with a typed error or a reported
//! fault, without deadlocking. What it can't survive here (crashes, hangs in main-thread
//! calls) ends this process, shown by `in_process_crashes_end_the_host_process`; out of
//! process hosting contains those (`tests/remote.rs`).

#![allow(
    clippy::unwrap_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests); what they use depends on the target"
)]
#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]
#![allow(
    clippy::undocumented_unsafe_blocks,
    reason = "test-only FFI calls, not documented one by one"
)]

mod common;

use std::cell::Cell;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use nova_graph::EventBuffer;
use nova_plugin_host::{
    ClapInstance, HostError, HostInfo, HostRequest, Misbehavior, PluginFault, ProcessStatus,
};

thread_local! {
    /// Bytes this thread allocated minus what it freed, for the leak test.
    static NET_BYTES: Cell<isize> = const { Cell::new(0) };
}

/// Counts each thread's allocations (plugins allocate through their own allocator, so
/// this sees only the host's).
struct Counting;

unsafe impl std::alloc::GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        let _ = NET_BYTES.try_with(|net| net.set(net.get() + layout.size() as isize));
        unsafe { std::alloc::System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
        let _ = NET_BYTES.try_with(|net| net.set(net.get() - layout.size() as isize));
        unsafe { std::alloc::System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: std::alloc::Layout, size: usize) -> *mut u8 {
        let _ =
            NET_BYTES.try_with(|net| net.set(net.get() + size as isize - layout.size() as isize));
        unsafe { std::alloc::System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn fixture(name: &str) -> PathBuf {
    common::misbehaving(&common::scratch(&format!("misbehave-{name}"))).0
}

fn load(bundle: &std::path::Path, behaviour: &str) -> ClapInstance {
    ClapInstance::load(
        bundle,
        &common::misbehave_id(behaviour),
        &HostInfo::default(),
    )
    .unwrap()
}

/// Runs `blocks` blocks of a constant 0.5 through a processor, returning the last output.
fn run(
    processor: &mut nova_plugin_host::ClapProcessor,
    blocks: usize,
) -> (Vec<Vec<f32>>, ProcessStatus) {
    let inputs = vec![vec![0.5_f32; 64]; 2];
    let mut outputs = vec![vec![0.0_f32; 64]; 2];
    let (events_in, mut events_out) = (EventBuffer::default(), EventBuffer::default());
    let mut status = ProcessStatus::Continue;
    for _ in 0..blocks {
        status = processor.process_block(
            64,
            &inputs,
            &mut outputs,
            (&events_in, &mut events_out),
            None,
        );
    }
    (outputs, status)
}

/// What the fixture has counted, process-wide (its `nova_misbehave_counters` hook).
struct Counters {
    nested_exec_refused: u32,
    tasks_run: u32,
    main_thread_callbacks: u32,
    timers_refused_on_audio: u32,
    missing_cookies: u32,
    stops_off_audio: u32,
}

fn counters(binary: &std::path::Path) -> Counters {
    // SAFETY: the fixture's test hook, in the library the host already loaded.
    let library = unsafe { libloading::Library::new(binary) }.unwrap();
    let hook: libloading::Symbol<unsafe extern "C" fn(*mut [u32; 6])> =
        unsafe { library.get(b"nova_misbehave_counters\0") }.unwrap();
    let mut out = [0; 6];
    unsafe { hook(&mut out) };
    let [
        nested_exec_refused,
        tasks_run,
        main_thread_callbacks,
        timers_refused_on_audio,
        missing_cookies,
        stops_off_audio,
    ] = out;
    Counters {
        nested_exec_refused,
        tasks_run,
        main_thread_callbacks,
        timers_refused_on_audio,
        missing_cookies,
        stops_off_audio,
    }
}

#[test]
fn the_well_behaved_fixture_processes_and_keeps_its_state() {
    let bundle = fixture("good");
    let mut plugin = load(&bundle, "good");
    plugin.set_param(0, 0.5).unwrap();
    let state = plugin.save_state().unwrap();
    let mut processor = plugin.activate(48_000.0, 1, 64).unwrap();
    let (outputs, status) = run(&mut processor, 2);
    assert_eq!(status, ProcessStatus::Continue);
    assert_eq!(outputs[1][..4], [0.25; 4]);
    drop(processor);
    plugin.set_param(0, 2.0).unwrap();
    plugin.load_state(&state).unwrap();
    assert_eq!(plugin.param_value(0), Some(0.5));
    assert!(
        plugin
            .poll()
            .iter()
            .all(|r| !matches!(r, HostRequest::Fault(_)))
    );
    assert!(plugin.thread_violations().is_empty());
}

#[test]
fn a_plugin_without_audio_outputs_is_never_judged_quiet() {
    // A note effect answering "continue if not quiet" has no output to be quiet: put to
    // sleep, an arpeggiator would stop between the keys it holds.
    let bundle = fixture("no-audio");
    let mut plugin = load(&bundle, "no-audio");
    assert!(plugin.audio_ports(false).is_empty());
    let mut processor = plugin.activate(48_000.0, 1, 64).unwrap();
    let (events_in, mut events_out) = (EventBuffer::default(), EventBuffer::default());
    for _ in 0..8 {
        let status = processor.process_block(64, &[], &mut [], (&events_in, &mut events_out), None);
        assert_eq!(status, ProcessStatus::ContinueIfNotQuiet);
    }
}

#[test]
fn answers_no_plugin_would_give_are_refused_at_activation_with_a_typed_error() {
    let bundle = fixture("refused");
    let cases = [
        (
            "too-many-ports",
            Misbehavior::TooManyPorts {
                input: false,
                count: 100_000,
            },
        ),
        (
            "port-info-fails",
            Misbehavior::PortInfo {
                input: true,
                index: 1,
            },
        ),
        (
            "wide-port",
            Misbehavior::TooManyChannels {
                input: false,
                port: 0,
                channels: 1 << 20,
            },
        ),
        ("huge-latency", Misbehavior::Latency { samples: u32::MAX }),
    ];
    for (behaviour, expected) in cases {
        let mut plugin = load(&bundle, behaviour);
        let error = plugin.activate(48_000.0, 1, 64).err();
        assert_eq!(error, Some(HostError::Misbehaved(expected)), "{behaviour}");
        assert!(!plugin.is_active(), "{behaviour} is left inactive");
        assert!(error.unwrap().to_string().contains("misbehaved"));
        // The lists stay bounded however many ports it claims.
        assert!(plugin.audio_ports(false).len() <= nova_plugin_host::MAX_PORTS as usize);
    }
}

#[test]
fn null_functions_are_refused_never_called() {
    let bundle = fixture("null");
    let mut plugin = load(&bundle, "null-vtable");
    assert!(plugin.params().is_empty());
    assert_eq!(plugin.param_value(0), None);
    assert_eq!(
        plugin.save_state(),
        Err(HostError::Unsupported("state.save"))
    );
    assert_eq!(
        plugin.load_state(&[0; 8]),
        Err(HostError::Unsupported("state.load"))
    );
    assert_eq!(
        plugin.set_param(0, 1.0),
        Err(HostError::Unsupported("params.flush"))
    );
    assert!(plugin.audio_ports(true).is_empty());
    assert_eq!(plugin.query_latency(), None);
    assert_eq!(
        plugin.create_gui(nova_plugin_host::GuiApi::native(), false),
        Err(HostError::Unsupported("gui.create"))
    );
    assert!(matches!(
        plugin.activate(48_000.0, 1, 64),
        Err(HostError::Refused("activate"))
    ));
    plugin.poll();
}

#[test]
fn non_finite_output_is_silenced_and_reported() {
    let bundle = fixture("nan");
    let mut plugin = load(&bundle, "non-finite");
    let mut processor = plugin.activate(48_000.0, 1, 64).unwrap();
    let (outputs, _) = run(&mut processor, 3);
    assert!(outputs.iter().flatten().all(|&x| x == 0.0));
    let faults: Vec<_> = plugin
        .poll()
        .into_iter()
        .filter_map(|request| match request {
            HostRequest::Fault(fault) => Some(fault),
            _ => None,
        })
        .collect();
    assert_eq!(faults, [PluginFault::NonFiniteOutput { blocks: 3 }]);
}

#[test]
fn a_write_past_the_buffer_is_caught_and_the_plugin_is_no_longer_called() {
    let bundle = fixture("overrun");
    let mut plugin = load(&bundle, "overrun");
    let mut processor = plugin.activate(48_000.0, 1, 64).unwrap();
    let (outputs, status) = run(&mut processor, 1);
    assert_eq!(status, ProcessStatus::Error);
    assert!(outputs.iter().flatten().all(|&x| x == 0.0));
    assert!(
        plugin
            .poll()
            .contains(&HostRequest::Fault(PluginFault::BufferOverrun {
                output: true,
                channel: 0
            }))
    );
    let (_, status) = run(&mut processor, 2);
    assert_eq!(status, ProcessStatus::Error, "still quarantined");
    // A new activation gives it fresh buffers and another chance.
    drop(processor);
    let mut processor = plugin.activate(48_000.0, 1, 64).unwrap();
    assert_eq!(
        run(&mut processor, 1).1,
        ProcessStatus::Error,
        "and it overruns again"
    );
}

#[test]
fn callbacks_from_the_wrong_thread_are_counted_by_call_and_still_answered() {
    let (bundle, binary) = common::misbehaving(&common::scratch("misbehave-threads"));
    let before = counters(&binary).timers_refused_on_audio;
    let mut plugin = load(&bundle, "wrong-thread");
    let mut processor = plugin.activate(48_000.0, 1, 64).unwrap();
    // On another thread, as a real audio thread would be.
    let processor = std::thread::spawn(move || {
        run(&mut processor, 2);
        processor
    })
    .join()
    .unwrap();
    let requests = plugin.poll();
    assert!(
        requests.contains(&HostRequest::StateDirty),
        "still answered"
    );
    assert_eq!(
        counters(&binary).timers_refused_on_audio - before,
        2,
        "timers are refused to the audio thread"
    );
    if cfg!(debug_assertions) {
        let violations = plugin.thread_violations();
        let calls: Vec<_> = violations.iter().map(|v| (v.call, v.count)).collect();
        assert_eq!(
            calls,
            [
                ("params.rescan", 2),
                ("state.mark_dirty", 2),
                ("timer_support.register_timer", 2)
            ]
        );
        assert!(
            violations
                .iter()
                .all(|v| v.rule == nova_plugin_host::ThreadRule::Main)
        );
    }
    drop(processor);
}

#[test]
fn a_latency_change_made_inside_process_is_reported_and_the_old_latency_holds_until_reactivation() {
    use nova_graph::Node;
    let bundle = fixture("latency");
    let mut plugin = load(&bundle, "latency-in-process");
    let mut processor = plugin.activate(48_000.0, 1, 64).unwrap();
    assert_eq!(processor.latency(), 64);
    run(&mut processor, 3);
    assert_eq!(
        processor.latency(),
        64,
        "a running processor keeps its compensation"
    );
    assert!(plugin.poll().contains(&HostRequest::LatencyChanged));
    if cfg!(debug_assertions) {
        assert_eq!(plugin.thread_violations()[0].call, "latency.changed");
    }
    drop(processor);
    let processor = plugin.activate(48_000.0, 1, 64).unwrap();
    assert_eq!(processor.latency(), 164);
}

#[test]
fn reentrant_requests_neither_recurse_nor_loop() {
    let (bundle, binary) = common::misbehaving(&common::scratch("misbehave-reentrant"));
    let before = counters(&binary);
    let mut plugin = load(&bundle, "reentrant");
    // Its flush asks for another flush: one per poll, not an endless loop.
    plugin.set_param(0, 0.5).unwrap();
    for _ in 0..3 {
        plugin.poll();
    }
    let mut processor = plugin.activate(48_000.0, 1, 64).unwrap();
    run(&mut processor, 1);
    let after = counters(&binary);
    // Each task's request for two more runs serially; each of those asks again and is
    // refused.
    assert_eq!(after.tasks_run - before.tasks_run, 2 + 4, "tasks run");
    assert_eq!(
        after.nested_exec_refused - before.nested_exec_refused,
        4,
        "the requests of tasks inside tasks were refused"
    );
    // The plugin asks for a main-thread callback from inside each (and once from init):
    // one runs per poll, however often it asks.
    drop(processor);
    let callbacks_before = counters(&binary).main_thread_callbacks;
    for _ in 0..3 {
        plugin.poll();
    }
    assert_eq!(
        counters(&binary).main_thread_callbacks - callbacks_before,
        3
    );
}

#[test]
fn a_process_call_that_never_returns_is_reported_as_stalled_without_blocking_the_host() {
    let bundle = fixture("hang");
    let mut plugin = load(&bundle, "hang-process");
    plugin.set_stall_timeout(Duration::from_millis(50));
    let mut processor = plugin.activate(48_000.0, 1, 64).unwrap();
    // The audio thread is lost to the plugin for good: in process, nothing can free it.
    std::thread::spawn(move || {
        run(&mut processor, 1);
    });
    let started = Instant::now();
    let stalled = loop {
        let requests = plugin.poll();
        if let Some(fault) = requests.iter().find_map(|r| match r {
            HostRequest::Fault(fault @ PluginFault::ProcessStalled { .. }) => Some(*fault),
            _ => None,
        }) {
            break fault;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "no stall reported"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(matches!(stalled, PluginFault::ProcessStalled { millis } if millis >= 50));
    // The main thread still answers (no lock is shared with the stuck audio thread).
    assert_eq!(plugin.param_value(0), Some(1.0));
    std::mem::forget(plugin);
}

#[test]
fn loading_and_unloading_plugins_that_leak_leaves_no_host_memory_behind() {
    let bundle = fixture("leak");
    let cycle = || {
        let mut plugin = load(&bundle, "leak");
        let mut processor = plugin.activate(48_000.0, 1, 64).unwrap();
        run(&mut processor, 4);
        drop(processor);
        plugin.poll();
    };
    cycle();
    cycle();
    let before = NET_BYTES.with(Cell::get);
    for _ in 0..20 {
        cycle();
    }
    let grown = NET_BYTES.with(Cell::get) - before;
    assert!(
        grown < 1024,
        "the host kept {grown} bytes over 20 load/unload cycles"
    );
}

/// The behaviours a host process can't survive in process, run in a child copy of this
/// test binary (`in_process_crash_child`).
#[cfg(unix)]
#[test]
fn in_process_crashes_end_the_host_process() {
    let exe = std::env::current_exe().unwrap();
    for behaviour in [
        "crash-init",
        "crash-activate",
        "panic-process",
        "crash-state-load",
        "crash-gui",
    ] {
        let mut child = std::process::Command::new(&exe)
            .args([
                "--exact",
                "in_process_crash_child",
                "--include-ignored",
                "--nocapture",
            ])
            .env("NOVA_MISBEHAVE", behaviour)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // A crashed process only finishes dying once the system has written its crash
        // report; on a machine whose crash reporter is behind, that can take minutes.
        // Fail then, rather than wait without end.
        let started = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            assert!(
                started.elapsed() < Duration::from_secs(120),
                "{behaviour}: the child hasn't ended after two minutes: either it didn't \
                 crash, or the system's crash reporter is behind (`ps` shows it in state E)"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        use std::os::unix::process::ExitStatusExt;
        assert!(
            status.signal().is_some(),
            "{behaviour}: the host process should have died ({status:?})"
        );
    }
}

#[test]
#[ignore = "run by in_process_crashes_end_the_host_process"]
fn in_process_crash_child() {
    let Ok(behaviour) = std::env::var("NOVA_MISBEHAVE") else {
        return;
    };
    let bundle = fixture(&format!("child-{behaviour}"));
    let mut plugin = load(&bundle, &behaviour);
    plugin.load_state(&1.0_f64.to_le_bytes()).unwrap();
    let _ = plugin.create_gui(nova_plugin_host::GuiApi::native(), true);
    let mut processor = plugin.activate(48_000.0, 1, 64).unwrap();
    run(&mut processor, 1);
}

/// Two faults real plugins have: some dereference parameter cookies (null crashes them),
/// and some abort when `stop_processing` comes off the audio thread (as dropping a
/// processor on the main thread would send it).
#[test]
fn parameter_events_carry_their_cookie_and_stop_processing_comes_as_the_audio_thread() {
    let (bundle, binary) = common::misbehaving(&common::scratch("misbehave-zoo-findings"));
    let before = counters(&binary);
    let mut plugin = load(&bundle, "good");
    plugin.set_param(0, 0.5).unwrap();
    let mut processor = plugin.activate(48_000.0, 1, 64).unwrap();
    plugin.set_param(0, 0.75).unwrap();
    let inputs = vec![vec![0.5_f32; 64]; 2];
    let mut outputs = vec![vec![0.0_f32; 64]; 2];
    let mut events_in = EventBuffer::default();
    events_in.push(nova_graph::Event {
        time: 3,
        kind: nova_graph::EventKind::ParamValue {
            param_id: 0,
            note: nova_graph::NoteTarget::ALL,
            value: 1.5,
        },
    });
    let mut events_out = EventBuffer::default();
    processor.process_block(
        64,
        &inputs,
        &mut outputs,
        (&events_in, &mut events_out),
        None,
    );
    drop(processor);
    let after = counters(&binary);
    assert_eq!(
        after.missing_cookies, before.missing_cookies,
        "no parameter event without its cookie"
    );
    assert_eq!(
        after.stops_off_audio, before.stops_off_audio,
        "stop_processing came as the audio thread"
    );
}
