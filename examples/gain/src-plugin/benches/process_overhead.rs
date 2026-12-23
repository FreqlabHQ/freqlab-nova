//! Per-call cost of Nova's processing path, through the real CLAP entry.
//!
//! `cargo bench -p nova_gain --bench process_overhead` (release, fat LTO, like a shipped
//! plugin). Stereo noise through Nova Gain in 32-, 64- and 512-frame blocks, the same
//! buffers every call, in three modes: without automation, with a gain change at sample 0
//! of every block, and with one in the middle of every block. The mid-block change splits
//! 64- and 512-frame blocks in two. In a 32-frame block it falls closer to the start than
//! the default `Dsp::MIN_SEGMENT`, so it applies from sample 0 without a split.
//!
//! The fixed cost per call is fitted from the 32- and 512-frame times. Measured twice: on
//! a thread without flush-to-zero (this test host, like `nova_plugin_host`), then with it
//! set (as most DAWs run their audio threads). The numbers include this minimal host's own
//! few nanoseconds per call.
//!
//! `-- --profile <frames> [automated|mid-block] [--host-ftz]` instead runs 20 s of calls
//! at one block size, for a sampling profiler (`xctrace record --template 'Time Profiler'
//! --launch -- <bench binary> --profile 32`).

#![expect(clippy::print_stdout, reason = "a benchmark: its table is its output")]

use nova::plugin::testing::ClapTestHost;
use nova_gain::nova_generated::param;

/// Block sizes timed; the fixed cost per call is fitted from the first and the last.
const SIZES: [usize; 3] = [32, 64, 512];
const CALLS: usize = 20_000;
const ROUNDS: usize = 15;

#[derive(Clone, Copy)]
enum Mode {
    Steady,
    /// A gain value at sample 0 of every block.
    Automated,
    /// A gain value in the middle of every block.
    MidBlock,
}

impl Mode {
    fn automation(self, frames: usize) -> Option<(u32, u32)> {
        match self {
            Self::Steady => None,
            Self::Automated => Some((param::GAIN, 0)),
            Self::MidBlock => Some((param::GAIN, frames as u32 / 2)),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Steady => "steady",
            Self::Automated => "automated",
            Self::MidBlock => "mid-block",
        }
    }
}

/// Median nanoseconds per call at each of [`SIZES`], over [`ROUNDS`] rounds of [`CALLS`]
/// calls. The sizes take turns round by round, so a change in machine load touches them
/// all alike.
fn per_call(host: &mut ClapTestHost, mode: Mode) -> [f64; SIZES.len()] {
    let mut rounds = [[0.0; SIZES.len()]; ROUNDS];
    for &frames in &SIZES {
        host.time_process(frames, CALLS / 4, mode.automation(frames));
    }
    for round in &mut rounds {
        for (per_call, &frames) in round.iter_mut().zip(&SIZES) {
            let time = host.time_process(frames, CALLS, mode.automation(frames));
            *per_call = time.as_nanos() as f64 / CALLS as f64;
        }
    }
    std::array::from_fn(|size| {
        let mut times = rounds.map(|round| round[size]);
        times.sort_by(f64::total_cmp);
        times[ROUNDS / 2]
    })
}

/// Sets flush-to-zero on this thread, as most DAWs do on their audio threads.
fn set_host_flush_to_zero() {
    // SAFETY: only this thread's floating-point control register changes.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        let fpcr: u64;
        std::arch::asm!("mrs {}, fpcr", out(reg) fpcr);
        std::arch::asm!("msr fpcr, {}", in(reg) fpcr | 1 << 24);
    }
    // SAFETY: as above (MXCSR flush-to-zero and denormals-are-zero).
    #[cfg(target_arch = "x86_64")]
    unsafe {
        let mut csr: u32 = 0;
        std::arch::asm!("stmxcsr [{}]", in(reg) &mut csr);
        csr |= (1 << 15) | (1 << 6);
        std::arch::asm!("ldmxcsr [{}]", in(reg) &csr);
    }
}

fn report(host: &mut ClapTestHost) {
    for mode in [Mode::Steady, Mode::Automated, Mode::MidBlock] {
        let times = per_call(host, mode);
        let (small, large) = (times[0], times[SIZES.len() - 1]);
        let per_frame = (large - small) / (SIZES[SIZES.len() - 1] - SIZES[0]) as f64;
        let fixed = small - per_frame * SIZES[0] as f64;
        let cells: Vec<String> = SIZES
            .iter()
            .zip(times)
            .map(|(frames, time)| format!("{frames} frames {time:7.1}"))
            .collect();
        println!(
            "  {:<10} {}  fixed {fixed:6.1}  per frame {per_frame:5.2}",
            mode.name(),
            cells.join("  "),
        );
    }
}

fn main() {
    let mut host = nova::test_host!(nova_gain, 512);
    let args: Vec<String> = std::env::args().collect();
    if let Some(at) = args.iter().position(|arg| arg == "--profile") {
        let frames = args.get(at + 1).and_then(|f| f.parse().ok()).unwrap_or(32);
        let mode = if args.iter().any(|arg| arg == "automated") {
            Mode::Automated
        } else if args.iter().any(|arg| arg == "mid-block") {
            Mode::MidBlock
        } else {
            Mode::Steady
        };
        if args.iter().any(|arg| arg == "--host-ftz") {
            set_host_flush_to_zero();
        }
        let started = std::time::Instant::now();
        while started.elapsed().as_secs() < 20 {
            host.time_process(frames, 100_000, mode.automation(frames));
        }
        return;
    }
    println!("Nova Gain, CLAP, stereo, ns per process call (median of {ROUNDS} x {CALLS} calls)");
    println!("host thread without flush-to-zero (this test host, nova_plugin_host):");
    report(&mut host);
    set_host_flush_to_zero();
    println!("host thread with flush-to-zero (as most DAWs run their audio threads):");
    report(&mut host);
}
