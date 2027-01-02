//! Three racks from `nova_host_kit`'s rack runtime (an effect, an instrument and a MIDI
//! effect) sharing one UI (`src-gui`).
//!
//! Everything the racks do (browser, swaps, hot reload, crash isolation, macros, routing,
//! diagnostics, state) is the kit's; this crate names the plugins, their parameter IDs and
//! their UI. A product's rack adds its own plugin sources, gate, output policy and badge in
//! a `setup` function.

nova::include_generated!();

use nova::host_kit::plugin::Isolation;
use nova::host_kit::rack::{RackAudio, RackEntry, RackKind, RackNetwork, RackSpec, UiSource};
use nova::host_kit::slot::LatencyMode;
use nova::plugin_api::LogConfig;

#[cfg(debug_assertions)]
#[global_allocator]
static ALLOCATOR: nova::alloc_check::CheckingAllocator = nova::alloc_check::CheckingAllocator;

nova::include_descriptors!();

#[cfg(not(debug_assertions))]
const UI: UiSource = UiSource::Bundle(include_bytes!(concat!(env!("OUT_DIR"), "/nova_ui.zip")));
#[cfg(debug_assertions)]
const UI: UiSource = UiSource::DevServer("http://127.0.0.1:5173/");

/// Linux: the editor's WebView helper `nova build` embedded (an empty file otherwise).
const EDITOR_HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/nova-webview-helper"));

/// Plugin lists, favourites and shadow copies live in this folder of the user's
/// application data (shared by every rack).
const PRODUCT: &str = "Nova Dev Rack";

static SPECS: [RackSpec; 3] = [
    RackSpec {
        plugin_id: nova_generated::fx::PLUGIN.id,
        name: nova_generated::fx::PLUGIN.name,
        kind: RackKind::Effect,
        // Any input layout with any output layout: mono in to 5.1 out, 7.1.4 in to stereo.
        audio: RackAudio::new(nova_generated::fx::IO_CONFIGS, nova_generated::fx::BUSES)
            .with_any_pair(),
        macro_ids: &nova_generated::fx::param::MACRO,
        bypass_id: nova_generated::fx::param::BYPASS,
        ui: UI,
        editor_helper: EDITOR_HELPER,
        product: PRODUCT,
        setup: None,
        network: RackNetwork::OFFLINE,
        isolation: Isolation::OutOfProcess,
        latency: LatencyMode::Exact,
    },
    RackSpec {
        plugin_id: nova_generated::instrument::PLUGIN.id,
        name: nova_generated::instrument::PLUGIN.name,
        kind: RackKind::Instrument,
        audio: RackAudio::new(
            nova_generated::instrument::IO_CONFIGS,
            nova_generated::instrument::BUSES,
        ),
        macro_ids: &nova_generated::instrument::param::MACRO,
        bypass_id: nova_generated::instrument::param::BYPASS,
        ui: UI,
        editor_helper: EDITOR_HELPER,
        product: PRODUCT,
        setup: None,
        network: RackNetwork::OFFLINE,
        isolation: Isolation::OutOfProcess,
        // A restart mid-phrase would cut the notes playing: new latency waits for a stop.
        latency: LatencyMode::ExactWhenStopped,
    },
    RackSpec {
        plugin_id: nova_generated::midi_fx::PLUGIN.id,
        name: nova_generated::midi_fx::PLUGIN.name,
        kind: RackKind::NoteEffect,
        audio: RackAudio::NONE,
        macro_ids: &nova_generated::midi_fx::param::MACRO,
        bypass_id: nova_generated::midi_fx::param::BYPASS,
        ui: UI,
        editor_helper: EDITOR_HELPER,
        product: PRODUCT,
        setup: None,
        network: RackNetwork::OFFLINE,
        isolation: Isolation::OutOfProcess,
        // As the instrument rack: new latency waits for a stop.
        latency: LatencyMode::ExactWhenStopped,
    },
];

static ENTRY: RackEntry = RackEntry::new(
    descriptors::PLUGIN_DESCRIPTORS,
    &SPECS,
    LogConfig::new(PRODUCT, nova::dev_log_directory!()),
);

// CLAP, or the native VST3 or AU when `nova build` builds that.
nova::export_entry! {
    entry: &crate::ENTRY,
}
