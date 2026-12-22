//! A soak test: a graph processing on its own audio thread for a long time while the main
//! thread makes random edits, loads and unloads plugins (in process, and out of process
//! with helpers killed now and then), and polls them; then everything is dropped and the
//! host's heap must be back where it started.
//!
//! By default it runs for one second (a smoke test). `NOVA_SOAK_SECS=600 cargo test -p
//! nova_plugin_host --test soak -- --nocapture` runs ten minutes; `NOVA_SOAK_SEED` picks
//! the random sequence (printed at the start).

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

use std::alloc::{GlobalAlloc, Layout};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use nova_alloc_check::{CheckingAllocator, assert_no_alloc};
use nova_graph::{EventBuffer, Graph, GraphConfig, NodeId};
#[cfg(unix)]
use nova_plugin_host::HostedPlugin;
use nova_plugin_host::{ClapInstance, HostInfo};

/// Nova's checking allocator (no allocation on the audio thread) that also counts the
/// bytes the host holds.
struct Counting;

static LIVE: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LIVE.fetch_add(layout.size() as isize, Ordering::Relaxed);
        unsafe { CheckingAllocator.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size() as isize, Ordering::Relaxed);
        unsafe { CheckingAllocator.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        LIVE.fetch_add(size as isize - layout.size() as isize, Ordering::Relaxed);
        unsafe { CheckingAllocator.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const BLOCK: usize = 128;
const RATE: f64 = 48_000.0;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

enum Hosted {
    Local(Box<ClapInstance>),
    #[cfg(unix)]
    Remote(nova_plugin_host::RemotePlugin),
}

impl Hosted {
    fn poll(&mut self) {
        match self {
            Self::Local(plugin) => drop(plugin.poll()),
            #[cfg(unix)]
            Self::Remote(plugin) => drop(plugin.poll()),
        }
    }
}

fn run(fixture: &Path, seconds: f64, seed: u64) -> (u64, u64) {
    let mut rng = Rng(seed);
    let (mut graph, mut processor) = Graph::new(GraphConfig::new(RATE, BLOCK));
    let stop = Arc::new(AtomicBool::new(false));
    let blocks = Arc::new(AtomicU64::new(0));
    let audio = {
        let (stop, blocks) = (stop.clone(), blocks.clone());
        std::thread::spawn(move || {
            let inputs = vec![vec![0.25_f32; BLOCK]; 2];
            let mut outputs = vec![vec![0.0_f32; BLOCK]; 2];
            let (events_in, mut events_out) = (EventBuffer::default(), EventBuffer::default());
            let period = Duration::from_secs_f64(BLOCK as f64 / RATE);
            while !stop.load(Ordering::Relaxed) {
                assert_no_alloc(|| {
                    events_out.clear();
                    processor.process_block(
                        BLOCK,
                        &inputs,
                        &mut outputs,
                        (&events_in, &mut events_out),
                        None,
                    );
                });
                assert!(outputs.iter().flatten().all(|x| x.is_finite()));
                blocks.fetch_add(1, Ordering::Relaxed);
                std::thread::sleep(period / 4);
            }
            processor
        })
    };
    let mut nodes: Vec<(NodeId, Hosted)> = Vec::new();
    let mut edits = 0_u64;
    let started = Instant::now();
    while started.elapsed().as_secs_f64() < seconds {
        match rng.below(10) {
            0..=2 if nodes.len() < 12 => {
                let id = common::misbehave_id("good");
                let (node, hosted) = if cfg!(unix) && rng.below(4) == 0 {
                    #[cfg(unix)]
                    {
                        let description = nova_plugin_host::scan_file(fixture, false)
                            .unwrap()
                            .into_iter()
                            .find(|d| d.id == id)
                            .unwrap();
                        let mut options = nova_plugin_host::RemoteOptions::new(env!(
                            "CARGO_BIN_EXE_nova-plugin-scanner"
                        ));
                        options.deadline = 4.0;
                        let mut plugin = nova_plugin_host::RemotePlugin::load(
                            &description,
                            &HostInfo::default(),
                            options,
                        )
                        .unwrap();
                        let node = plugin.activate(RATE, BLOCK as u32).unwrap();
                        (node, Hosted::Remote(plugin))
                    }
                    #[cfg(not(unix))]
                    unreachable!()
                } else {
                    let mut plugin =
                        ClapInstance::load(fixture, &id, &HostInfo::default()).unwrap();
                    plugin.set_param(0, rng.below(3) as f64 * 0.5).unwrap();
                    let node: Box<dyn nova_graph::Node> =
                        Box::new(plugin.activate(RATE, 1, BLOCK as u32).unwrap());
                    (node, Hosted::Local(Box::new(plugin)))
                };
                let id = graph.add_boxed(node);
                let from = nodes
                    .get(rng.below(nodes.len() + 1))
                    .map_or(NodeId::INPUT, |(id, _)| *id);
                graph.connect_audio(from, id).unwrap();
                graph.connect_audio(id, NodeId::OUTPUT).unwrap();
                nodes.push((id, hosted));
            }
            3..=4 if !nodes.is_empty() => {
                let (id, hosted) = nodes.swap_remove(rng.below(nodes.len()));
                graph.remove_node(id).unwrap();
                graph.commit();
                // The audio thread hands the node back at its next block; then the plugin
                // can go.
                std::thread::sleep(Duration::from_millis(5));
                graph.poll();
                drop(hosted);
            }
            5 if !nodes.is_empty() => {
                let (id, _) = nodes[rng.below(nodes.len())];
                graph.set_bypassed(id, rng.below(2) == 0);
            }
            #[cfg(unix)]
            6 => {
                if let Some((_, Hosted::Remote(plugin))) = nodes
                    .iter_mut()
                    .find(|(_, hosted)| matches!(hosted, Hosted::Remote(_)))
                {
                    plugin.kill();
                }
            }
            _ => {}
        }
        graph.commit();
        for (_, hosted) in &mut nodes {
            hosted.poll();
        }
        edits += 1;
        std::thread::sleep(Duration::from_millis(2));
    }
    stop.store(true, Ordering::Relaxed);
    let processor = audio.join().unwrap();
    for (id, _) in &nodes {
        graph.remove_node(*id).unwrap();
    }
    graph.commit();
    drop(processor);
    drop(graph);
    drop(nodes);
    (edits, blocks.load(Ordering::Relaxed))
}

#[test]
fn long_runs_of_edits_loads_and_crashes_keep_the_audio_thread_running_and_leave_no_memory_behind() {
    let seconds = std::env::var("NOVA_SOAK_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1.0);
    let seed = std::env::var("NOVA_SOAK_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0x5eed);
    eprintln!("soak: {seconds} s, NOVA_SOAK_SEED={seed}");
    let dir = common::scratch("soak");
    let (fixture, _) = common::misbehaving(&dir);
    // A short warm-up run first: one-time allocations (loaded libraries, the wake
    // functions, logging) belong to the baseline.
    run(&fixture, 0.2, seed ^ 1);
    let before = LIVE.load(Ordering::Relaxed);
    let (edits, blocks) = run(&fixture, seconds, seed);
    let grown = LIVE.load(Ordering::Relaxed) - before;
    eprintln!("soak: {edits} edits over {blocks} blocks; host heap grew by {grown} bytes");
    assert!(blocks > 0 && edits > 0);
    assert!(grown < 64 * 1024, "the host kept {grown} bytes");
}
