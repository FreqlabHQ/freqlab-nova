//! The host's thread pool (`clap.thread-pool`), driven by `tests/fixtures/pool_plugin.rs`
//! in process and out of process: tasks run once each with the right results, on several
//! threads at once; a task's own request runs serially and one inside that is refused; a
//! stalled task is reported; and splitting work across the pool is faster than not.
//! `request_exec_overhead` prints what a request costs (run with `--nocapture`).

#![allow(
    clippy::unwrap_used,
    clippy::print_stdout,
    reason = "test helpers fail by panicking and report by printing (clippy.toml exempts \
              only the tests)"
)]
#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]
#![cfg(any(unix, windows))]

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use nova_graph::{EventBuffer, Node, ProcessContext};
use nova_plugin_host::{
    ClapInstance, HostInfo, HostRequest, HostedPlugin, OnCrash, PluginDescription, PluginFault,
    RemoteOptions, RemotePlugin, scan_file,
};

const SAMPLE_RATE: f64 = 48_000.0;
/// Long enough for the overhead variant's report to fit (eight samples) and for out of
/// process blocks to be given time.
const BLOCK: usize = 4096;

/// The fixture, built once per test binary.
fn fixture() -> &'static (PathBuf, PathBuf) {
    static FIXTURE: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
    FIXTURE.get_or_init(|| common::pool_plugin(&common::scratch("thread-pool")))
}

fn id(variant: &str) -> String {
    match variant {
        "" => "com.nova.test.pool".into(),
        variant => format!("com.nova.test.pool.{variant}"),
    }
}

/// In-process tests share this process's pool and the fixture's counters: one at a time.
fn in_process() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|poison| poison.into_inner())
}

fn local(variant: &str) -> ClapInstance {
    ClapInstance::load(&fixture().0, &id(variant), &HostInfo::default()).unwrap()
}

fn description(variant: &str) -> PluginDescription {
    scan_file(&fixture().0, false)
        .unwrap()
        .into_iter()
        .find(|description| description.id == id(variant))
        .unwrap()
}

fn remote_options() -> RemoteOptions {
    let mut options = RemoteOptions::new(env!("CARGO_BIN_EXE_nova-plugin-scanner"));
    // Blocks are given as long as the fixture takes: these tests time the pool, not the
    // helper's deadline.
    options.deadline = 100.0;
    options
}

fn remote(variant: &str) -> RemotePlugin {
    RemotePlugin::load(
        &description(variant),
        &HostInfo::default(),
        remote_options(),
    )
    .unwrap()
}

/// One block through `node`: the fixture's report (the first eight output samples).
fn report(node: &mut dyn Node) -> [f32; 8] {
    let mut outputs = vec![vec![0.0_f32; BLOCK]; 1];
    let (events_in, mut events_out) = (EventBuffer::default(), EventBuffer::default());
    let mut context =
        ProcessContext::new(BLOCK, &[], &mut outputs, &events_in, &mut events_out, None);
    node.process(&mut context);
    std::array::from_fn(|index| outputs[0][index])
}

/// Whether this machine has cores for a pool.
fn parallel() -> bool {
    std::thread::available_parallelism().map_or(1, usize::from) > 1
}

/// Five blocks of the checked variant: each accepted, every task run once with the right
/// result; across them, several threads and tasks overlapping in time.
fn check_tasks(node: &mut dyn Node, pool: bool) {
    let (mut threads, mut overlap) = (0.0_f32, 0.0_f32);
    for _ in 0..5 {
        let [accepted, right, distinct, most, ..] = report(node);
        assert_eq!(accepted, 1.0, "request accepted");
        assert_eq!(right, 1.0, "every task ran once with the right result");
        threads = threads.max(distinct);
        overlap = overlap.max(most);
    }
    if pool {
        assert!(threads >= 2.0, "tasks ran on {threads} thread(s)");
        assert!(overlap >= 2.0, "at most {overlap} task(s) ran at once");
    } else {
        assert_eq!((threads, overlap), (1.0, 1.0));
    }
}

#[test]
fn tasks_run_once_each_in_parallel_with_the_right_results_in_process() {
    let _one = in_process();
    let mut plugin = local("");
    let mut node = plugin.activate(SAMPLE_RATE, 1, BLOCK as u32).unwrap();
    let pool = nova_plugin_host::thread_pool_workers() > 0;
    assert_eq!(pool, parallel(), "a pool wherever there are cores for one");
    check_tasks(&mut node, pool);
}

#[test]
fn tasks_run_once_each_in_parallel_with_the_right_results_out_of_process() {
    let mut plugin = remote("");
    let mut node = HostedPlugin::activate(&mut plugin, SAMPLE_RATE, BLOCK as u32).unwrap();
    check_tasks(node.as_mut(), parallel());
    assert_eq!(plugin.dropouts(), (0, 0));
}

/// Four tasks each ask for two more, which run serially; each of those asks again and is
/// refused.
fn check_nesting(node: &mut dyn Node) {
    let [accepted, nested, refused, deeper, ..] = report(node);
    assert_eq!(accepted, 1.0);
    assert_eq!((nested, refused, deeper), (8.0, 8.0, 0.0));
}

#[test]
fn a_tasks_own_request_runs_serially_and_one_inside_that_is_refused() {
    {
        let _one = in_process();
        let mut plugin = local("nested");
        let mut node = plugin.activate(SAMPLE_RATE, 1, BLOCK as u32).unwrap();
        check_nesting(&mut node);
    }
    let mut plugin = remote("nested");
    let mut node = HostedPlugin::activate(&mut plugin, SAMPLE_RATE, BLOCK as u32).unwrap();
    check_nesting(node.as_mut());
}

fn release_stalled_task(binary: &Path) {
    // SAFETY: the fixture's test hook, in the library this process already loaded.
    let library = unsafe { libloading::Library::new(binary) }.unwrap();
    // SAFETY: the hook's signature, as the fixture declares it.
    let release: libloading::Symbol<unsafe extern "C" fn()> =
        unsafe { library.get(b"nova_pool_release\0") }.unwrap();
    // SAFETY: a plain call with no arguments.
    unsafe { release() };
}

#[test]
fn a_stalled_task_is_reported_and_the_pool_serves_again_once_it_returns() {
    let _one = in_process();
    let mut plugin = local("stall");
    plugin.set_stall_timeout(Duration::from_millis(50));
    let mut node = plugin.activate(SAMPLE_RATE, 1, BLOCK as u32).unwrap();
    let audio = std::thread::spawn(move || report(&mut node)[0]);
    let started = Instant::now();
    let stalled = loop {
        if let Some(fault) = plugin.poll().iter().find_map(|request| match request {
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
    // Meanwhile another plugin's request runs on its own thread, without waiting.
    let mut other = local("");
    let mut other_node = other.activate(SAMPLE_RATE, 1, BLOCK as u32).unwrap();
    check_tasks(&mut other_node, false);
    // Once the task returns, the request does, and the pool serves again.
    release_stalled_task(&fixture().1);
    assert_eq!(audio.join().unwrap(), 1.0);
    check_tasks(&mut other_node, parallel());
}

#[test]
fn a_stalled_task_out_of_process_stops_the_helper() {
    let mut options = remote_options();
    options.deadline = 1.0;
    options.hang_timeout = Duration::from_millis(500);
    options.on_crash = OnCrash::Silence;
    let mut plugin =
        RemotePlugin::load(&description("stall"), &HostInfo::default(), options).unwrap();
    let mut node = HostedPlugin::activate(&mut plugin, SAMPLE_RATE, BLOCK as u32).unwrap();
    report(node.as_mut());
    let started = Instant::now();
    let requests = loop {
        let requests = plugin.poll();
        if !requests.is_empty() {
            break requests;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "stall not detected"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        matches!(requests[..], [HostRequest::Crashed(_)]),
        "{requests:?}"
    );
}

/// Mean time per block of `variant` over eight blocks, after two to warm up.
fn time_blocks(variant: &str) -> Duration {
    let mut plugin = local(variant);
    let mut node = plugin.activate(SAMPLE_RATE, 1, BLOCK as u32).unwrap();
    for _ in 0..2 {
        report(&mut node);
    }
    let started = Instant::now();
    for _ in 0..8 {
        assert_eq!(report(&mut node)[0], 1.0);
    }
    started.elapsed() / 8
}

#[test]
fn splitting_work_across_the_pool_is_faster_than_running_it_serially() {
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    if cores < 4 {
        println!("skipped: {cores} cores");
        return;
    }
    let _one = in_process();
    let serial = time_blocks("serial");
    let pooled = time_blocks("bench");
    let speedup = serial.as_secs_f64() / pooled.as_secs_f64();
    println!(
        "16 tasks: {serial:?} serially, {pooled:?} across {} workers: {speedup:.2}x",
        nova_plugin_host::thread_pool_workers()
    );
    // Four cores could give 4x; 1.5x leaves room for a busy machine.
    assert!(speedup >= 1.5, "only {speedup:.2}x faster");
}

fn print_overhead(place: &str, [_, single, four, sixteen, asleep, ..]: [f32; 8]) {
    println!(
        "request_exec {place}: 1 task {single:.0} ns, 4 tasks {four:.0} ns, 16 tasks \
         {sixteen:.0} ns (workers awake), 4 tasks {asleep:.0} ns (workers asleep)"
    );
    assert!(single > 0.0 && four > 0.0 && sixteen > 0.0 && asleep > 0.0);
    // Far below a block; a loose bound that still catches a request waiting on a timeout.
    assert!(
        four < 500_000.0 && asleep < 2_000_000.0,
        "{four} ns, {asleep} ns"
    );
}

#[test]
fn request_exec_overhead() {
    {
        let _one = in_process();
        let mut plugin = local("overhead");
        let mut node = plugin.activate(SAMPLE_RATE, 1, BLOCK as u32).unwrap();
        print_overhead("in process", report(&mut node));
    }
    let mut plugin = remote("overhead");
    let mut node = HostedPlugin::activate(&mut plugin, SAMPLE_RATE, BLOCK as u32).unwrap();
    print_overhead("out of process", report(node.as_mut()));
}
