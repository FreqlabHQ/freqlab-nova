//! Tails: a plugin that rings on (a reverb, a delay) is heard out when its chain is
//! swapped out or unloaded, and when it is bypassed (see `bypass`), and the host is told
//! the plugin's tail for when its transport stops.
//!
//! A released chain keeps running with its input cut: the plugin hears silence, and what
//! it still plays goes on to the output beside whatever replaced it. It ends
//!
//! - for a plugin that reports its tail: once that long has passed and its output is
//!   quiet, or [`OVERRUN`] later if it isn't;
//! - for one that reports none, or an endless one (an LV2, one out of process): once its
//!   output has been quiet for [`UNKNOWN_HOLD`], or [`DEFAULT_TAIL`] and [`OVERRUN`] after
//!   the release if it never is;
//! - at once when its output was quiet when released and stayed so.
//!
//! Time is the audio's: what the plugin has processed since, so an offline render faster
//! or slower than real time hears the same tail. A plugin that reports no tail at all
//! ([`Tail::None`]) isn't heard out.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use nova_graph::NodeId;
use nova_plugin_host::Tail;

use super::{Active, Chain, Retiring, Slot};
use crate::plugin::LoadedPlugin;

/// How long a plugin that reports no tail is taken to ring, at most, when its output never
/// goes quiet, and what the host is told for it.
pub const DEFAULT_TAIL: Duration = Duration::from_secs(2);
/// How long past its tail a plugin still sounding is heard before it fades out.
pub const OVERRUN: Duration = Duration::from_secs(1);
/// How long the output of a plugin that reports no tail must be quiet for its tail to be
/// over: longer than the gaps between a delay's echoes.
pub const UNKNOWN_HOLD: Duration = Duration::from_millis(500);
/// How long the output must be quiet, past a reported tail, for it to be over.
const QUIET_HOLD: Duration = Duration::from_millis(50);
/// The longest reported tail that is honoured.
const MAX_TAIL: Duration = Duration::from_secs(30);
/// Quiet: every sample below -90 dBFS.
const QUIET_LEVEL: f32 = 3.2e-5;

/// How a released plugin rings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Ring {
    /// For the tail it reports.
    Reported(Duration),
    /// Until its output is quiet: it reports no tail, or an endless one.
    Unknown,
}

impl Ring {
    /// The ring for a plugin's tail (`None`: not known) at `sample_rate`; `None` for a
    /// plugin with no tail, which isn't heard out.
    pub(crate) fn of(tail: Option<Tail>, sample_rate: f64) -> Option<Self> {
        match tail {
            Some(Tail::None) => None,
            Some(Tail::Samples(samples)) => Some(Self::Reported(
                Duration::from_secs_f64(f64::from(samples) / sample_rate.max(1.0)).min(MAX_TAIL),
            )),
            Some(Tail::Infinite) | None => Some(Self::Unknown),
        }
    }

    /// Whether the ring is over, `elapsed` after the release, with the output quiet for
    /// the last `quiet`.
    pub(crate) fn is_over(self, elapsed: Duration, quiet: Duration) -> bool {
        if quiet >= elapsed + QUIET_HOLD {
            // Quiet when released, and ever since.
            return true;
        }
        match self {
            Self::Reported(tail) => {
                (elapsed >= tail && quiet >= QUIET_HOLD) || elapsed >= tail + OVERRUN
            }
            Self::Unknown => quiet >= UNKNOWN_HOLD || elapsed >= DEFAULT_TAIL + OVERRUN,
        }
    }
}

/// The samples told to the host for a plugin's tail (`None`: not known): [`DEFAULT_TAIL`]
/// for one that reports none.
pub(crate) fn host_tail(tail: Option<Tail>, sample_rate: f64) -> u32 {
    match tail {
        Some(tail) => tail.clap_frames(),
        None => (DEFAULT_TAIL.as_secs_f64() * sample_rate).round() as u32,
    }
}

/// What the plugin has processed and how long its output has been quiet, in frames, as
/// the audio thread measures them after each block ([`record`](Self::record)).
#[derive(Debug, Default)]
pub struct QuietMeter {
    quiet: AtomicU64,
    processed: AtomicU64,
}

impl QuietMeter {
    /// `[audio-thread]` A block of `frames` whose loudest sample was `peak`.
    pub fn record(&self, frames: usize, peak: f32) {
        self.processed.fetch_add(frames as u64, Ordering::Relaxed);
        if peak < QUIET_LEVEL {
            self.quiet.fetch_add(frames as u64, Ordering::Relaxed);
        } else {
            self.quiet.store(0, Ordering::Relaxed);
        }
    }

    /// How long the output has been quiet, at `sample_rate`.
    pub fn quiet_for(&self, sample_rate: f64) -> Duration {
        frames(self.quiet.load(Ordering::Relaxed), sample_rate)
    }

    /// The frames processed so far.
    pub fn processed(&self) -> u64 {
        self.processed.load(Ordering::Relaxed)
    }

    /// How long the plugin has played since it had processed `since` frames, at
    /// `sample_rate`.
    pub fn played_since(&self, since: u64, sample_rate: f64) -> Duration {
        frames(self.processed().saturating_sub(since), sample_rate)
    }
}

fn frames(frames: u64, sample_rate: f64) -> Duration {
    Duration::from_secs_f64(frames as f64 / sample_rate.max(1.0))
}

/// A ring and where it started.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Ringing {
    pub(crate) ring: Ring,
    /// The frames the plugin had processed when released.
    pub(crate) since: u64,
}

impl Ringing {
    /// A ring starting now, on `meter`'s count.
    pub(crate) fn start(ring: Ring, meter: &QuietMeter) -> Self {
        Self {
            ring,
            since: meter.processed(),
        }
    }

    /// Whether it is over, as `meter` measured the plugin at `sample_rate`.
    pub(crate) fn is_over(&self, meter: &QuietMeter, sample_rate: f64) -> bool {
        self.ring.is_over(
            meter.played_since(self.since, sample_rate),
            meter.quiet_for(sample_rate),
        )
    }
}

/// A chain released with its input cut, heard out until its ring is over.
pub(super) struct Tailing {
    chain: Chain,
    plugin: LoadedPlugin,
    ringing: Ringing,
}

impl Slot {
    /// The tail the host is told for the hosted plugin, in samples at `sample_rate`
    /// ([`DEFAULT_TAIL`] for one that reports none); 0 without one.
    pub fn tail(&self, sample_rate: f64) -> u32 {
        self.current.as_ref().map_or(0, |current| {
            host_tail(current.plugin.tail(sample_rate), sample_rate)
        })
    }

    /// Takes `chain`, the current plugin's, out: heard out with its input cut when the
    /// plugin rings on, removed at once otherwise. The plugin's main-thread half goes with
    /// it (its editor closes now).
    pub(super) fn release(&mut self, active: &mut Active, chain: Chain) {
        self.bypass_ring = None;
        let Some(current) = self.current.take() else {
            active.remove_nodes(chain.nodes);
            return;
        };
        let mut plugin = current.plugin;
        plugin.close_editor();
        // A crashed plugin plays nothing more.
        let ring = Ring::of(plugin.tail(active.sample_rate), active.sample_rate)
            .filter(|_| self.crash.is_none());
        let Some(ring) = ring else {
            let node = chain.plugin();
            active.remove_nodes(chain.nodes);
            self.retiring.push(Retiring {
                _plugin: plugin,
                node: Some(node),
            });
            return;
        };
        let cut: Vec<_> = active
            .graph
            .connections()
            .filter(|c| c.source.node == NodeId::INPUT && chain.nodes.contains(&c.destination.node))
            .copied()
            .collect();
        for connection in &cut {
            active.graph.disconnect(connection);
        }
        let ringing = Ringing::start(ring, &chain.quiet);
        self.tailing.push(Tailing {
            chain,
            plugin,
            ringing,
        });
    }

    /// Takes out the released chains whose ring is over (main thread, at each poll).
    pub(super) fn finish_tails(&mut self) {
        let Some(mut active) = self.active.take() else {
            self.tailing.clear();
            return;
        };
        let rate = active.sample_rate;
        let (over, ringing): (Vec<_>, Vec<_>) = std::mem::take(&mut self.tailing)
            .into_iter()
            .partition(|tailing| tailing.ringing.is_over(&tailing.chain.quiet, rate));
        self.tailing = ringing;
        if !over.is_empty() {
            for tailing in over {
                let node = tailing.chain.plugin();
                active.remove_nodes(tailing.chain.nodes);
                self.retiring.push(Retiring {
                    _plugin: tailing.plugin,
                    node: Some(node),
                });
            }
            let latency = active.graph.commit();
            self.check_latency(&mut active, latency);
        }
        self.active = Some(active);
    }

    /// Whether a released plugin is still heard out.
    pub fn is_tailing(&self) -> bool {
        !self.tailing.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    #[test]
    fn a_reported_tail_is_heard_out_then_until_quiet_and_an_unknown_one_until_quiet() {
        let reverb = Ring::of(Some(Tail::Samples(48_000)), 48_000.0).unwrap();
        assert_eq!(reverb, Ring::Reported(Duration::from_secs(1)));
        // Sounding: until its tail, then up to the overrun.
        assert!(!reverb.is_over(MS(500), MS(0)));
        assert!(!reverb.is_over(MS(1_200), MS(0)));
        assert!(reverb.is_over(MS(2_000), MS(0)));
        // Quiet past its tail: over; quiet in a gap before it: not.
        assert!(reverb.is_over(MS(1_100), MS(60)));
        assert!(!reverb.is_over(MS(800), MS(300)));
        // Quiet since before the release: nothing to hear out.
        assert!(reverb.is_over(MS(100), MS(400)));

        for unknown in [None, Some(Tail::Infinite)] {
            let ring = Ring::of(unknown, 48_000.0).unwrap();
            assert_eq!(ring, Ring::Unknown);
            assert!(!ring.is_over(MS(900), MS(400)), "a delay's gap");
            assert!(ring.is_over(MS(900), UNKNOWN_HOLD));
            assert!(!ring.is_over(DEFAULT_TAIL, MS(0)));
            assert!(ring.is_over(DEFAULT_TAIL + OVERRUN, MS(0)));
        }
        assert_eq!(Ring::of(Some(Tail::None), 48_000.0), None);
        // An absurd tail is capped.
        assert_eq!(
            Ring::of(Some(Tail::Samples(u32::MAX - 1)), 48_000.0),
            Some(Ring::Reported(MAX_TAIL))
        );
    }

    #[test]
    fn the_host_is_told_a_default_tail_for_a_plugin_that_reports_none() {
        assert_eq!(host_tail(None, 48_000.0), 96_000);
        assert_eq!(host_tail(Some(Tail::None), 48_000.0), 0);
        assert_eq!(host_tail(Some(Tail::Samples(300)), 48_000.0), 300);
        assert_eq!(host_tail(Some(Tail::Infinite), 48_000.0), i32::MAX as u32);
    }

    #[test]
    fn the_meter_counts_quiet_frames_and_starts_again_at_a_sound() {
        let meter = QuietMeter::default();
        meter.record(24_000, 0.5);
        let ringing = Ringing::start(Ring::Unknown, &meter);
        meter.record(12_000, 0.0);
        meter.record(12_000, 1e-6);
        assert_eq!(meter.quiet_for(48_000.0), MS(500));
        assert_eq!(meter.played_since(ringing.since, 48_000.0), MS(500));
        assert!(ringing.is_over(&meter, 48_000.0));
        meter.record(256, 0.5);
        assert_eq!(meter.quiet_for(48_000.0), Duration::ZERO);
        assert!(!ringing.is_over(&meter, 48_000.0));
    }
}
