//! Building blocks for plugins and applications that host other plugins: racks,
//! multi-effects, test hosts, a host that follows builds from another app, a store's
//! try-before-you-buy browser.
//!
//! `nova_plugin_host` loads plugins of every format, in process or in a helper process;
//! `nova_graph` runs them. This crate is what a product around them needs:
//!
//! - [`catalog`]: the browser's model: the cached out-of-process scan, favourites and
//!   recent picks, search and filters, a background rescan.
//! - [`source`]: where plugins come from ([`source::PluginSource`]): the scanned
//!   plugins, a bundle watched for new builds, or a product's own source.
//! - [`binding`]: what a slot follows (one identity from one source), and its states:
//!   live, reloading, standby, placeholder.
//! - [`changes`]: what changed between two builds of a hosted plugin.
//! - [`copies`]: copies of plugin bundles, each deleted only by the instance that made it.
//! - [`slot`]: one hosted plugin behind fixed buses: swaps and hot reloads with a
//!   crossfade, latency reporting (exact or a fixed budget), crash and missing-plugin
//!   handling, bypass.
//! - [`matrix`]: channel mapping between the host's buses and the plugin's.
//! - [`dialect`]: notes in any dialect, translated to those a hosted build takes.
//! - [`macros`]: a fixed bank of macro parameters with stable IDs, mapped to the hosted
//!   plugin's parameters, and each hosted plugin's mapping remembered for a swap back.
//! - [`rematch`]: finding parameters again in a new build, never by ID alone.
//! - [`plugin`]: a hosted plugin in either isolation mode, with its editor.
//! - [`sizing`]: editor size maths (the host's strip plus the plugin's editor).
//! - [`watch`]: watching a bundle for new builds; finding `nova build` outputs.
//! - [`hooks`]: a load gate and an output policy a product can add.
//! - [`diagnostics`]: processing load, timings and an event log.
//! - [`snapshot`]: the hosting state, kept when the plugin is missing, bounded on decode.
//! - [`trust`]: what this machine's user approved (bundles outside the plugin folders,
//!   in-process hosting), kept out of projects.
//! - [`main_cell`]: a main-thread-only value (a hosted instance) inside a plugin's
//!   `Send + Sync` state.
//! - `transport` (feature `plugin-api`): the plugin API's host transport as a graph's.
//! - `rack` (feature `rack`): the Nova Dev Rack's plugin runtime on `nova_plugin_api`,
//!   with a WebView editor; a product makes its own rack from it.
//!
//! The types a host starts from ([`Slot`], [`LoadedPlugin`], [`Catalog`], [`MacroBank`],
//! [`HostSnapshot`] and a few more) are re-exported at the crate root.

#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod binding;
pub mod catalog;
pub mod changes;
pub mod copies;
pub mod diagnostics;
pub mod dialect;
mod held;
pub mod helper;
pub mod hooks;
pub mod idler;
mod lock;
pub mod macros;
pub mod main_cell;
pub mod matrix;
pub mod midi_learn;
pub mod plugin;
#[cfg(feature = "rack")]
pub mod rack;
pub mod rematch;
pub mod sizing;
pub mod slot;
pub mod slot_graph;
pub mod snapshot;
pub mod source;
#[cfg(feature = "plugin-api")]
pub mod transport;
pub mod trust;
pub mod user_presets;
pub mod watch;

pub use binding::{Binding, SlotState};
pub use catalog::{Catalog, CatalogConfig, CatalogEntry};
pub use hooks::{FixedHosting, HostingPolicy, LoadGate, OutputPolicy};
pub use idler::Idler;
pub use macros::MacroBank;
pub use main_cell::MainCell;
pub use matrix::ChannelMatrix;
pub use plugin::{EditorWindow, Isolation, LoadOptions, LoadedPlugin};
pub use slot::{LatencyMode, Slot, SlotConfig, SlotError, SlotEvent, StartState};
pub use slot_graph::{SlotGraph, SlotGraphConfig, SlotGraphEvent, SlotId};
pub use snapshot::HostSnapshot;
pub use source::{PluginSource, SourceEvent};

/// Keeps this code loaded while a thread of its own may still run: inside a plugin (the
/// rack) a host may unload the library first. In an application it is never unloaded.
#[cfg_attr(
    not(any(unix, windows)),
    allow(
        dead_code,
        reason = "background loads are out of process, on Unix and Windows"
    )
)]
pub(crate) fn keep_code_loaded() {
    #[cfg(feature = "rack")]
    nova_format_runtime::keep_library_loaded();
}

#[cfg(test)]
mod testing;
