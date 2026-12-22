//! The slot's fixed buses and its latency reporting, and the arithmetic of buses as
//! channel counts.

use std::time::Duration;

use nova_plugin_host::PortShape;
use serde::{Deserialize, Serialize};

/// How the slot reports latency to its own host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "mode")]
pub enum LatencyMode {
    /// The hosted plugin's latency, exactly: a swap to a plugin with another latency asks
    /// the host to restart (CLAP reports latency only at activation).
    #[default]
    Exact,
    /// Exact, but the restart is asked for only once the host's transport stops (a host
    /// that reads latency again only at the next playback start would otherwise play out
    /// of step meanwhile; restarting mid-phrase also drops an instrument's notes).
    ExactWhenStopped,
    /// Always `samples`, padding the hosted plugin's latency up to it, so swaps never need
    /// a restart. A plugin with more latency than the budget raises it (and restarts).
    Fixed {
        /// The latency reported, in samples.
        samples: u32,
    },
}

/// The slot's fixed buses (channels per bus, main first) and behaviour.
#[derive(Debug, Clone)]
pub struct SlotConfig {
    /// The input buses, main first: what the hosted plugin's are asked to match, and the
    /// default mix's starting point.
    pub inputs: Vec<PortShape>,
    /// The output buses, main first.
    pub outputs: Vec<PortShape>,
    /// How long a swap, a reload or a bypass fades over.
    pub crossfade: Duration,
    /// How latency is reported to the host.
    pub latency: LatencyMode,
}

impl SlotConfig {
    /// Buses known only by their channel counts ([`PortShape::of_channels`]), main first.
    pub fn buses(inputs: &[u32], outputs: &[u32]) -> (Vec<PortShape>, Vec<PortShape>) {
        let shapes = |buses: &[u32]| buses.iter().map(|&c| PortShape::of_channels(c)).collect();
        (shapes(inputs), shapes(outputs))
    }

    pub(super) fn input_channels(&self) -> u32 {
        channels(&self.inputs)
    }

    pub(super) fn output_channels(&self) -> u32 {
        channels(&self.outputs)
    }
}

/// The channels of `buses` together.
pub(super) fn channels(buses: &[PortShape]) -> u32 {
    buses.iter().map(|bus| bus.channels).sum()
}

/// Channels per bus.
pub(super) fn counts(buses: &[PortShape]) -> Vec<u32> {
    buses.iter().map(|bus| bus.channels).collect()
}

/// The buses a plugin reported, if they add up to `total` channels (its node's); else one
/// bus of them all.
pub(super) fn bus_list(reported: &[PortShape], total: u32) -> Vec<PortShape> {
    match reported {
        _ if channels(reported) == total => reported.to_vec(),
        _ if total == 0 => Vec::new(),
        _ => vec![PortShape::of_channels(total)],
    }
}
