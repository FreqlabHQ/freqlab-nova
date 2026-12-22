//! What hosting a plugin out of process costs per block: the same plugin timed in process
//! and through a helper, in real time (each block waits for its period).
//!
//! `cargo run --release -p nova_plugin_host --example remote_overhead -- <plugin.clap>
//! <plugin id> [blocks]` (build `nova-plugin-scanner` first: `cargo build --release -p
//! nova_plugin_host --bin nova-plugin-scanner`).

#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "a command-line example: the terminal is its output (stdout on Unix only)"
)]

#[cfg(unix)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::time::{Duration, Instant};

    use nova_graph::{EventBuffer, Node, ProcessContext};
    use nova_plugin_host::{
        ClapInstance, HostInfo, HostedPlugin, RemoteOptions, RemotePlugin, scan_file,
    };

    let mut args = std::env::args().skip(1);
    let (Some(path), Some(id)) = (args.next(), args.next()) else {
        eprintln!("usage: remote_overhead <plugin.clap> <plugin id> [blocks]");
        std::process::exit(2);
    };
    let blocks: usize = args
        .next()
        .and_then(|n| n.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(4000);
    let path = std::path::PathBuf::from(path);
    let description = scan_file(&path, false)?
        .into_iter()
        .find(|description| description.id == id)
        .ok_or("no plugin with that ID")?;
    // target/<profile>/examples/remote_overhead: the scanner is in target/<profile>.
    let exe = std::env::current_exe()?;
    let scanner = exe
        .parent()
        .and_then(|examples| examples.parent())
        .ok_or("the example isn't in a cargo target folder")?
        .join("nova-plugin-scanner");
    println!("wait/wake: {}", nova_plugin_host::ipc::wake_mechanism());
    println!("block  in-process median/p99  remote median/p99/max  added median/p99  late");
    for block in [64_usize, 128, 256, 512] {
        let sample_rate = 48_000.0;
        let period = Duration::from_secs_f64(block as f64 / sample_rate);
        let input = vec![vec![0.1_f32; block]; 2];
        let mut output = vec![vec![0.0_f32; block]; 2];
        let (events_in, mut events_out) = (EventBuffer::default(), EventBuffer::default());
        let mut time = |node: &mut dyn Node| {
            let mut times = Vec::with_capacity(blocks);
            let mut next = Instant::now();
            for _ in 0..blocks {
                next += period;
                let started = Instant::now();
                let mut context = ProcessContext::new(
                    block,
                    &input,
                    &mut output,
                    &events_in,
                    &mut events_out,
                    None,
                );
                node.process(&mut context);
                times.push(started.elapsed());
                events_out.clear();
                if let Some(rest) = next.checked_duration_since(Instant::now()) {
                    std::thread::sleep(rest);
                }
            }
            times.sort_unstable();
            times
        };
        let mut local = ClapInstance::load(&path, &id, &HostInfo::default())?;
        let mut local_node = local.activate(sample_rate, 1, block as u32)?;
        let local_times = time(&mut local_node);
        drop(local_node);

        let mut remote = RemotePlugin::load(
            &description,
            &HostInfo::default(),
            RemoteOptions::new(&scanner),
        )?;
        let mut remote_node = remote.activate(sample_rate, block as u32)?;
        let remote_times = time(remote_node.as_mut());
        let late = remote.dropouts();
        drop(remote_node);

        let at = |times: &[Duration], q: f64| times[((times.len() - 1) as f64 * q) as usize];
        let micros = |d: Duration| d.as_secs_f64() * 1e6;
        println!(
            "{block:5}  {:7.1} / {:7.1} µs   {:7.1} / {:7.1} / {:8.1} µs   {:6.1} / {:6.1} µs  {} late, {} skipped",
            micros(at(&local_times, 0.5)),
            micros(at(&local_times, 0.99)),
            micros(at(&remote_times, 0.5)),
            micros(at(&remote_times, 0.99)),
            micros(at(&remote_times, 1.0)),
            micros(at(&remote_times, 0.5)) - micros(at(&local_times, 0.5)),
            micros(at(&remote_times, 0.99)) - micros(at(&local_times, 0.99)),
            late.0,
            late.1,
        );
    }
    Ok(())
}

#[cfg(not(unix))]
fn main() {
    eprintln!("out-of-process hosting runs on Unix only");
}
