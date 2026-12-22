//! A minimal in-process CLAP host for plugin integration tests. It panics where a test
//! should fail (see [`ClapTestHost`]) and applies none of the limits and output checks
//! untrusted plugins need; products and tools host plugins with `nova_plugin_host`.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test harness: a plugin without what a test drives fails the test by panicking"
)]

mod host;

pub use host::{
    ClapTestHost, DiscoveredLocation, DiscoveredPreset, GuiProbe, HostCalls, MainLoopCalls,
    ParamInfo, PortsConfig, TestEvent, TestOutput, TestTransport,
};
