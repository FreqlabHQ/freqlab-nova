//! Freqlab Nova in one dependency.
//!
//! Each feature turns on one of Nova's crates and re-exports it as a module, so a project
//! depends on `nova` alone and picks what it needs, or takes everything with `full`. The
//! crates stay usable on their own; this crate has no code of its own.
//!
//! | Feature | Module | Crate |
//! | --- | --- | --- |
//! | `plugin` (default) | [`plugin`], [`prelude`], the plugin macros | `nova_plugin`, headless |
//! | `editor` | | `nova_plugin`'s WebView editor |
//! | `native-editor` | `plugin::native_editor` | `nova_plugin`'s native editor |
//! | `testing` | `plugin::testing`, `test_host!` | the in-process CLAP test host |
//! | `plugin-api` | `plugin_api` | `nova_plugin_api`, the core under `plugin` |
//! | `alloc-check` | `alloc_check` | `nova_alloc_check` |
//! | `dsp` | `dsp` | `nova_dsp` |
//! | `midi` | `midi` | `nova_midi` |
//! | `params` | `params` | `nova_params` |
//! | `signal` | `signal` | `nova_signal` |
//! | `osc` | `osc` | `nova_osc` (and `plugin::osc`) |
//! | `audio-io` | `audio_io` | `nova_audio_io` (and `plugin::audio_io`) |
//! | `audio-io-opus`, `audio-io-vorbis-encoder`, `audio-io-mp3-encoder` | | one codec each; `audio-io-codecs` is all three |
//! | `graph` | `graph` | `nova_graph` (and `plugin::graph::DspNode`, a plugin's DSP as a node) |
//! | `hosting`, `hosting-vst3` | `hosting` | `nova_plugin_host` |
//! | `host-kit` | `host_kit` | `nova_host_kit` |
//! | `rack` | `host_kit::rack` | everything a rack plugin names |
//! | `build` | `build` | `nova_build`, for a build script |
//! | `full` | all of the above but `testing` and `build` | |
//!
//! `standalone`, `standalone-asio` and `aax` are `nova build`'s: it turns them on for the
//! builds that need them, and a plugin crate doesn't list them.
//!
//! A plugin crate asks for the editor it has, the test host for its tests and the build
//! step for its build script:
//!
//! ```toml
//! [dependencies]
//! nova = { workspace = true, features = ["editor"] }
//!
//! [dev-dependencies]
//! nova = { workspace = true, features = ["testing"] }
//!
//! [build-dependencies]
//! nova = { workspace = true, features = ["build"] }
//! ```
//!
//! It then writes `nova::include_generated!()`, `impl nova::prelude::Dsp for ...` and
//! `nova::export_plugin!(...)`, and its build script calls
//! `nova::build::nova_plugin_build()`.

#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![no_std]

#[cfg(feature = "alloc-check")]
pub use nova_alloc_check as alloc_check;
#[cfg(feature = "audio-io")]
pub use nova_audio_io as audio_io;
#[cfg(feature = "build")]
pub use nova_build as build;
#[cfg(feature = "dsp")]
pub use nova_dsp as dsp;
#[cfg(feature = "graph")]
pub use nova_graph as graph;
#[cfg(feature = "host-kit")]
pub use nova_host_kit as host_kit;
#[cfg(feature = "midi")]
pub use nova_midi as midi;
#[cfg(feature = "osc")]
pub use nova_osc as osc;
#[cfg(feature = "params")]
pub use nova_params as params;
#[cfg(feature = "plugin")]
pub use nova_plugin as plugin;
#[cfg(feature = "plugin-api")]
pub use nova_plugin_api as plugin_api;
#[cfg(feature = "hosting")]
pub use nova_plugin_host as hosting;
#[cfg(feature = "signal")]
pub use nova_signal as signal;

/// The test host's macros.
#[cfg(feature = "testing")]
pub use nova_plugin::{clap_entry, test_host};
/// The plugin macros, at the crate root as in `nova_plugin`.
#[cfg(feature = "plugin")]
pub use nova_plugin::{
    dev_log_directory, export_entry, export_plugin, export_plugins, include_descriptors,
    include_generated, nova_dbg, nova_debug_assert, nova_debug_assert_eq,
    nova_debug_assert_failure, nova_debug_assert_ne, nova_error, nova_log, nova_trace, nova_warn,
};

/// What most plugins name: the DSP trait and its context and block, messages, the main
/// thread's side, smoothing, and the native editor's types with `native-editor`.
#[cfg(feature = "plugin")]
pub mod prelude {
    pub use nova_plugin::{
        Block, DataMap, Dsp, DspContext, Event, EventKind, MainContext, MainThread, Message,
        ParamState, PluginFormat, Precision, Ramp, Sample, Smoother, Tail, Transport, db_to_gain,
        message_tag,
    };

    #[cfg(all(feature = "native-editor", not(target_family = "wasm")))]
    pub use nova_plugin::{
        Editor, EditorContext, EditorHandle, EditorWindow, LogicalSize, ParentWindow,
    };
}
