//! What a hosted plugin's processor catches it doing wrong, reported from the audio thread
//! to the main thread without allocating or locking.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// A fault the host caught in a plugin's processing, reported by `poll` as
/// [`HostRequest::Fault`](crate::HostRequest::Fault).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum PluginFault {
    /// Blocks whose output held NaN or infinite samples since the last report. Each was
    /// silenced, so the values never reached the rest of the graph.
    NonFiniteOutput {
        /// How many blocks were silenced.
        blocks: u32,
    },
    /// The plugin wrote past the end of a buffer it was given (caught by guard samples
    /// after each channel). Its memory may be damaged, so the processor no longer calls
    /// it: the output stays silent until the plugin is activated again.
    BufferOverrun {
        /// True for an output buffer, false for an input buffer.
        output: bool,
        /// The overrun channel's index, counted over every port on that side.
        channel: u32,
    },
    /// One `process` call has been running for at least this long, timed from the first
    /// `poll` that found it running. In process the audio thread is stuck inside the
    /// plugin and can't be freed; out of process the host stops the plugin's process
    /// instead.
    ProcessStalled {
        /// How long it has been running, in milliseconds.
        millis: u64,
    },
}

impl std::fmt::Display for PluginFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NonFiniteOutput { blocks } => write!(
                f,
                "the plugin output NaN or infinite samples in {blocks} block(s), silenced"
            ),
            Self::BufferOverrun { output, channel } => write!(
                f,
                "the plugin wrote past the end of {} channel {channel}; it is no longer called",
                if *output { "output" } else { "input" }
            ),
            Self::ProcessStalled { millis } => {
                write!(
                    f,
                    "the plugin's process call has been running for {millis} ms"
                )
            }
        }
    }
}

/// How long a process call may run before `poll` reports it as stalled, unless the
/// application sets another limit. A stall is noticed by the first `poll` after that.
pub const DEFAULT_STALL_TIMEOUT: Duration = Duration::from_secs(1);

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// Shared between a plugin's processor (which records) and its instance (which reports).
pub(crate) struct FaultState {
    non_finite: AtomicU32,
    non_finite_reported: AtomicU32,
    /// `1 + channel`, with bit 31 set for an output; 0 when none happened.
    overrun: AtomicU32,
    overrun_reported: AtomicBool,
    /// Process calls entered and left, counted by the audio thread: odd while one runs.
    /// The audio thread reads no clock; the main thread times a call that stays running
    /// across its polls.
    process_calls: AtomicU64,
    /// Main thread: the running call (an odd count) its polls are timing, 0 for none,
    /// and the nanoseconds after [`epoch`] when a poll first saw it.
    watched_call: AtomicU64,
    watched_since: AtomicU64,
    stall_reported: AtomicBool,
}

impl FaultState {
    pub(crate) fn new() -> Self {
        Self {
            non_finite: AtomicU32::new(0),
            non_finite_reported: AtomicU32::new(0),
            overrun: AtomicU32::new(0),
            overrun_reported: AtomicBool::new(false),
            process_calls: AtomicU64::new(0),
            watched_call: AtomicU64::new(0),
            watched_since: AtomicU64::new(0),
            stall_reported: AtomicBool::new(false),
        }
    }

    /// Audio thread: a process call starts or ends. One processor's calls never overlap,
    /// so the count has a single writer and needs no read-modify-write.
    fn toggle_process(&self) {
        let calls = self.process_calls.load(Ordering::Relaxed);
        self.process_calls
            .store(calls.wrapping_add(1), Ordering::Release);
    }

    /// Audio thread: runs one call into the plugin's processing, counted for the stall
    /// report.
    pub(crate) fn during_process<R>(&self, call: impl FnOnce() -> R) -> R {
        self.toggle_process();
        let result = call();
        self.toggle_process();
        result
    }

    pub(crate) fn non_finite_block(&self) {
        self.non_finite.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn overrun(&self, output: bool, channel: usize) {
        let code = (1 + channel as u32) | if output { 1 << 31 } else { 0 };
        let _ = self
            .overrun
            .compare_exchange(0, code, Ordering::AcqRel, Ordering::Relaxed);
    }

    /// The faults to report since the last call.
    fn take(&self, stall_timeout: Duration, into: &mut Vec<PluginFault>) {
        let count = self.non_finite.load(Ordering::Relaxed);
        let reported = self.non_finite_reported.swap(count, Ordering::Relaxed);
        if count > reported {
            into.push(PluginFault::NonFiniteOutput {
                blocks: count - reported,
            });
        }
        let overrun = self.overrun.load(Ordering::Acquire);
        if overrun != 0 && !self.overrun_reported.swap(true, Ordering::Relaxed) {
            into.push(PluginFault::BufferOverrun {
                output: overrun & (1 << 31) != 0,
                channel: (overrun & !(1 << 31)) - 1,
            });
        }
        let calls = self.process_calls.load(Ordering::Acquire);
        if calls.is_multiple_of(2) {
            self.watched_call.store(0, Ordering::Relaxed);
            return;
        }
        let now = epoch().elapsed().as_nanos().min(u64::MAX as u128) as u64;
        if self.watched_call.swap(calls, Ordering::Relaxed) != calls {
            // A call this poll is the first to see running.
            self.watched_since.store(now, Ordering::Relaxed);
            self.stall_reported.store(false, Ordering::Relaxed);
            return;
        }
        let since = self.watched_since.load(Ordering::Relaxed);
        let running = Duration::from_nanos(now.saturating_sub(since));
        if running >= stall_timeout && !self.stall_reported.swap(true, Ordering::Relaxed) {
            into.push(PluginFault::ProcessStalled {
                millis: crate::error::millis(running),
            });
        }
    }

    /// Main thread: the faults since the last call as requests for the host, logged under
    /// the plugin's name. Every format's `poll` reports through here.
    pub(crate) fn report(
        &self,
        plugin: &str,
        stall_timeout: Duration,
        requests: &mut Vec<crate::HostRequest>,
    ) {
        let mut faults = Vec::new();
        self.take(stall_timeout, &mut faults);
        for fault in faults {
            log::warn!(target: "nova_plugin_host::faults", "{plugin}: {fault}");
            requests.push(crate::HostRequest::Fault(fault));
        }
    }

    /// Whether the plugin overran a buffer (its processor then stops calling it).
    pub(crate) fn overran(&self) -> bool {
        self.overrun.load(Ordering::Acquire) != 0
    }

    /// A new activation gives the plugin fresh buffers.
    pub(crate) fn reset_overrun(&self) {
        self.overrun.store(0, Ordering::Release);
        self.overrun_reported.store(false, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn faults_are_reported_once_each() {
        let state = FaultState::new();
        let mut faults = Vec::new();
        state.non_finite_block();
        state.non_finite_block();
        state.overrun(true, 3);
        state.overrun(false, 0);
        state.take(DEFAULT_STALL_TIMEOUT, &mut faults);
        assert_eq!(
            faults,
            [
                PluginFault::NonFiniteOutput { blocks: 2 },
                PluginFault::BufferOverrun {
                    output: true,
                    channel: 3
                }
            ]
        );
        faults.clear();
        state.take(DEFAULT_STALL_TIMEOUT, &mut faults);
        assert!(faults.is_empty());
        state.reset_overrun();
        assert!(!state.overran());
    }

    #[test]
    fn calls_that_each_return_between_polls_are_not_a_stall() {
        let state = FaultState::new();
        let mut faults = Vec::new();
        state.toggle_process();
        state.take(Duration::from_millis(1), &mut faults);
        state.toggle_process();
        state.toggle_process();
        std::thread::sleep(Duration::from_millis(5));
        state.take(Duration::from_millis(1), &mut faults);
        assert!(
            faults.is_empty(),
            "another call is running, not the one first seen"
        );
    }

    #[test]
    fn a_process_call_that_runs_too_long_is_reported_once() {
        let state = FaultState::new();
        let mut faults = Vec::new();
        state.toggle_process();
        state.take(Duration::from_millis(1), &mut faults);
        assert!(
            faults.is_empty(),
            "the first poll to see a call starts timing it"
        );
        std::thread::sleep(Duration::from_millis(5));
        state.take(Duration::from_millis(1), &mut faults);
        state.take(Duration::from_millis(1), &mut faults);
        assert!(matches!(faults[..], [PluginFault::ProcessStalled { millis }] if millis >= 1));
        state.toggle_process();
        faults.clear();
        state.take(Duration::from_millis(1), &mut faults);
        assert!(faults.is_empty());
    }
}
