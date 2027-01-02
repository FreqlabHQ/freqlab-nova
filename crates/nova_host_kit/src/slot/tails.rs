//! Tails: a plugin that rings on (a reverb, a delay, an instrument's releases) is heard
//! out when its chain is swapped out or unloaded, and when it is bypassed (see `bypass`),
//! and the host is told the plugin's tail for when its transport stops.
//!
//! A released chain keeps running with its input cut: the plugin hears silence (and a
//! release for each note it still holds), and what it still plays goes on to the output
//! beside whatever replaced it. It ends
//!
//! - for a plugin that reports its tail: once that long has passed and its output is
//!   silent, or [`OVERRUN`] later if it isn't;
//! - for one whose tail is the host's estimate (it reports none, or its format can't: an
//!   LV2), or an endless one: as [`TailWatch`] says, once its output has stayed silent for
//!   [`SILENCE_WINDOW_SECONDS`](nova_plugin_host::SILENCE_WINDOW_SECONDS), or the estimate
//!   ([`default_tail`]) has passed;
//! - at once when its output was silent when released and stayed so.
//!
//! Silent is [`is_silent`](nova_plugin_host::is_silent)'s, as everywhere in the host.
//! Time is the audio's: what the plugin has processed since, so an offline render faster
//! or slower than real time hears the same tail. A plugin that reports no tail at all
//! ([`Tail::None`]) isn't heard out.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use nova_graph::NodeId;
use nova_plugin_host::{Tail, TailWatch, default_tail};

use super::{Active, Chain, Retiring, Slot};
use crate::plugin::LoadedPlugin;

/// How long past its reported tail a plugin still sounding is heard before it fades out.
pub const OVERRUN: Duration = Duration::from_secs(1);
/// How long the output must be silent, past a reported tail, for it to be over.
const QUIET_HOLD: Duration = Duration::from_millis(50);
/// The longest tail that is honoured.
const MAX_TAIL: Duration = Duration::from_secs(30);

/// How a released plugin rings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Ring {
    /// For the tail it reports.
    Reported(Duration),
    /// For the host's estimate, as the watch (new when released) says.
    Estimated(TailWatch),
}

impl Ring {
    /// The ring for a plugin's tail (`None`: not reported), `estimate` when the host made
    /// it up, at `sample_rate`; `None` for a plugin with no tail, which isn't heard out. An
    /// endless tail is heard out as an estimate: a released plugin doesn't ring for good.
    pub(crate) fn of(tail: Option<Tail>, estimate: bool, sample_rate: f64) -> Option<Self> {
        let rate = sample_rate.max(1.0);
        let max = (MAX_TAIL.as_secs_f64() * rate) as u32;
        match tail {
            Some(Tail::None) => None,
            Some(Tail::Samples(samples)) if !estimate => Some(Self::Reported(
                Duration::from_secs_f64(f64::from(samples) / rate).min(MAX_TAIL),
            )),
            Some(Tail::Samples(samples)) => Some(Self::Estimated(TailWatch::new(
                Some(Tail::Samples(samples.min(max))),
                true,
                rate,
            ))),
            Some(Tail::Infinite) | None => Some(Self::Estimated(TailWatch::new(None, true, rate))),
        }
    }

    /// Whether the ring is over, `played` frames after the release, with the output silent
    /// for the last `silent` frames, at `sample_rate`.
    pub(crate) fn is_over(self, played: u64, silent: u64, sample_rate: f64) -> bool {
        let time = |frames: u64| self::frames(frames, sample_rate);
        let (elapsed, quiet) = (time(played), time(silent));
        if quiet >= elapsed + QUIET_HOLD {
            // Silent when released, and ever since.
            return true;
        }
        match self {
            Self::Reported(tail) => {
                (elapsed >= tail && quiet >= QUIET_HOLD) || elapsed >= tail + OVERRUN
            }
            Self::Estimated(mut watch) => {
                // The watch as it stands now: the input quiet since the release (it is
                // cut), the output silent for the last `silent` frames of that.
                let silent = silent.min(played);
                let count = |frames: u64| usize::try_from(frames).unwrap_or(usize::MAX);
                watch.observe(count(played - silent), true, false);
                watch.observe(count(silent), true, true);
                !watch.ringing()
            }
        }
    }
}

/// The samples told to the host for a plugin's tail (`None`: not reported): the estimate
/// ([`default_tail`]) for one that reports none.
pub(crate) fn host_tail(tail: Option<Tail>, sample_rate: f64) -> u32 {
    tail.unwrap_or_else(|| default_tail(sample_rate))
        .clap_frames()
}

/// How `plugin` rings at `sample_rate` (see [`Ring::of`]).
pub(super) fn ring_of(plugin: &LoadedPlugin, sample_rate: f64) -> Option<Ring> {
    Ring::of(
        plugin.tail(sample_rate),
        plugin.tail_is_estimate(),
        sample_rate,
    )
}

/// What the plugin has processed and how long its output has been silent, in frames, as
/// the audio thread measures them after each block ([`record`](Self::record)).
#[derive(Debug, Default)]
pub struct QuietMeter {
    quiet: AtomicU64,
    processed: AtomicU64,
}

impl QuietMeter {
    /// `[audio-thread]` A block of `frames`, `silent` when every sample of its output was
    /// ([`is_silent`](nova_plugin_host::is_silent)).
    pub fn record(&self, frames: usize, silent: bool) {
        self.processed.fetch_add(frames as u64, Ordering::Relaxed);
        if silent {
            self.quiet.fetch_add(frames as u64, Ordering::Relaxed);
        } else {
            self.quiet.store(0, Ordering::Relaxed);
        }
    }

    /// The frames the output has been silent for.
    pub fn silent_frames(&self) -> u64 {
        self.quiet.load(Ordering::Relaxed)
    }

    /// How long the output has been silent, at `sample_rate`.
    pub fn quiet_for(&self, sample_rate: f64) -> Duration {
        frames(self.silent_frames(), sample_rate)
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
            meter.processed().saturating_sub(self.since),
            meter.silent_frames(),
            sample_rate,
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
    /// The tail the host is told for the hosted plugin, in samples at `sample_rate` (the
    /// estimate, [`default_tail`], for one that reports none); 0 without one.
    pub fn tail(&self, sample_rate: f64) -> u32 {
        self.current.as_ref().map_or(0, |current| {
            host_tail(current.plugin.tail(sample_rate), sample_rate)
        })
    }

    /// Takes `chain`, the current plugin's, out: heard out with its input cut when the
    /// plugin rings on, removed at once otherwise. Either way the notes it holds are
    /// released. The plugin's main-thread half goes with it (its editor closes now).
    pub(super) fn release(&mut self, active: &mut Active, chain: Chain) {
        self.bypass_ring = None;
        if let Some(gate) = chain.note_gate() {
            gate.close();
        }
        let Some(current) = self.current.take() else {
            active.remove_nodes(chain.nodes);
            return;
        };
        let mut plugin = current.plugin;
        plugin.close_editor();
        // A crashed plugin plays nothing more.
        let ring = ring_of(&plugin, active.sample_rate).filter(|_| self.crash.is_none());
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
    use nova_plugin_host::{DEFAULT_TAIL_SECONDS, SILENCE_WINDOW_SECONDS};

    use super::*;

    const RATE: f64 = 48_000.0;

    /// Frames in `ms` milliseconds at [`RATE`].
    fn ms(ms: u64) -> u64 {
        ms * 48
    }

    fn seconds(seconds: f64) -> u64 {
        (seconds * RATE) as u64
    }

    #[test]
    fn a_reported_tail_is_heard_out_then_until_silent() {
        let reverb = Ring::of(Some(Tail::Samples(48_000)), false, RATE).unwrap();
        assert_eq!(reverb, Ring::Reported(Duration::from_secs(1)));
        // Sounding: until its tail, then up to the overrun.
        assert!(!reverb.is_over(ms(500), 0, RATE));
        assert!(!reverb.is_over(ms(1_200), 0, RATE));
        assert!(reverb.is_over(ms(2_000), 0, RATE));
        // Silent past its tail: over; silent in a gap before it: not.
        assert!(reverb.is_over(ms(1_100), ms(60), RATE));
        assert!(!reverb.is_over(ms(800), ms(300), RATE));
        // Silent since before the release: nothing to hear out.
        assert!(reverb.is_over(ms(100), ms(400), RATE));
        assert_eq!(Ring::of(Some(Tail::None), false, RATE), None);
        assert_eq!(Ring::of(Some(Tail::None), true, RATE), None);
        // An absurd tail is capped.
        assert_eq!(
            Ring::of(Some(Tail::Samples(u32::MAX - 1)), false, RATE),
            Some(Ring::Reported(MAX_TAIL))
        );
    }

    #[test]
    fn an_estimated_unknown_or_endless_tail_ends_as_the_tail_watch_says() {
        let window = seconds(SILENCE_WINDOW_SECONDS);
        let estimate = seconds(DEFAULT_TAIL_SECONDS);
        for (tail, estimated) in [
            (None, false),
            (Some(Tail::Infinite), false),
            (Some(Tail::Infinite), true),
            // An LV2's: the default, as the plugin host's estimate.
            (Some(default_tail(RATE)), true),
        ] {
            let ring = Ring::of(tail, estimated, RATE).unwrap();
            assert!(matches!(ring, Ring::Estimated(_)), "{tail:?}");
            assert!(!ring.is_over(ms(900), window - 1, RATE), "a delay's gap");
            assert!(ring.is_over(ms(900), window, RATE), "{tail:?}");
            assert!(!ring.is_over(estimate - 1, 0, RATE), "{tail:?}");
            assert!(ring.is_over(estimate, 0, RATE), "{tail:?}");
        }
        // A short estimate ends at its length even while sounding.
        let short = Ring::of(Some(Tail::Samples(4_800)), true, RATE).unwrap();
        assert!(!short.is_over(4_799, 0, RATE));
        assert!(short.is_over(4_800, 0, RATE));
    }

    #[test]
    fn the_host_is_told_the_estimate_for_a_plugin_that_reports_none() {
        assert_eq!(host_tail(None, RATE), seconds(DEFAULT_TAIL_SECONDS) as u32);
        assert_eq!(host_tail(Some(Tail::None), RATE), 0);
        assert_eq!(host_tail(Some(Tail::Samples(300)), RATE), 300);
        assert_eq!(host_tail(Some(Tail::Infinite), RATE), i32::MAX as u32);
    }

    #[test]
    fn the_meter_counts_silent_frames_and_starts_again_at_a_sound() {
        let meter = QuietMeter::default();
        meter.record(24_000, false);
        let ring = Ring::of(None, false, RATE).unwrap();
        let ringing = Ringing::start(ring, &meter);
        meter.record(12_000, true);
        meter.record(12_000, true);
        assert_eq!(meter.quiet_for(RATE), Duration::from_millis(500));
        assert_eq!(
            meter.played_since(ringing.since, RATE),
            Duration::from_millis(500)
        );
        assert!(ringing.is_over(&meter, RATE));
        meter.record(256, false);
        assert_eq!(meter.quiet_for(RATE), Duration::ZERO);
        assert!(!ringing.is_over(&meter, RATE));
    }
}
