//! Which layout and bus set the host chose, and which ports it has active.

use std::sync::atomic::{AtomicU32, AtomicU64};

pub(crate) struct PortSelection {
    /// Index into `info.layouts`: the main bus layout the host chose.
    pub(crate) layout: AtomicU32,
    /// Index into `info.bus_configs` (CLAP audio-ports-config): which extra buses have
    /// ports. Changes only while inactive.
    pub(crate) bus_config: AtomicU32,
    /// A bus set the main-thread side asked for (`MainContext::request_bus_config`):
    /// index + 1, 0 for none. Applied while inactive, with a port rescan.
    pub(crate) bus_config_request: AtomicU32,
    /// Which audio ports the host has active (CLAP audio-ports-activation), one bit per
    /// port index: `[inputs, outputs]`. All active until the host says otherwise.
    pub(crate) active: [AtomicU64; 2],
}

impl PortSelection {
    pub(crate) fn new() -> Self {
        Self {
            layout: AtomicU32::new(0),
            bus_config: AtomicU32::new(0),
            bus_config_request: AtomicU32::new(0),
            active: [AtomicU64::new(u64::MAX), AtomicU64::new(u64::MAX)],
        }
    }
}
