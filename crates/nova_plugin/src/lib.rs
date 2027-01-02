//! Freqlab Nova's plugin runtime: what a plugin's Rust code is written against. A project
//! reaches it as `nova::plugin` (the `nova` crate's `plugin` feature); the paths below are
//! the same there.
//!
//! A Nova plugin is a `plugin.toml` that declares it (parameters, audio and note ports,
//! signals, presets, the editor), a [`Dsp`] implementation, and an editor: a web page, the
//! plugin's own native view, or none. From those Nova builds the plugin in each format
//! (CLAP, VST3, AU v2, AUv3, AAX and a standalone app, each from its own backend, and a
//! web build) with parameter automation and gestures, versioned state, bypass with latency
//! compensation, signals for the editor, and the editor itself.
//!
//! # A first plugin
//!
//! A gain with one parameter, `gain`, declared in plugin.toml:
//!
//! ```
//! # mod nova_generated { pub mod param_index { pub const GAIN: usize = 0; } }
//! // src-plugin/src/lib.rs
//! use nova_generated::param_index;
//! use nova_plugin::{Block, Dsp, DspContext, db_to_gain};
//!
//! struct Gain;
//!
//! impl Dsp for Gain {
//!     type Sample = f32;
//!
//!     fn new(_context: &DspContext, _params: &[f32]) -> Self {
//!         Gain
//!     }
//!
//!     fn process(&mut self, block: &mut Block<'_>) {
//!         let gain = db_to_gain(block.param(param_index::GAIN));
//!         block.for_each_channel(|_, samples| samples.iter_mut().for_each(|s| *s *= gain));
//!     }
//! }
//! ```
//!
//! The crate's build script calls `nova_build::nova_plugin_build()`, which generates
//! `nova_generated` (parameter indices, the plugin's info) from plugin.toml. Two macros at
//! the crate root include it and export the plugin:
//!
//! ```ignore
//! nova_plugin::include_generated!();
//! nova_plugin::export_plugin!(Gain);
//! ```
//!
//! # Where to look
//!
//! - **Processing**: [`Dsp`] (start here; its docs list which thread runs each method),
//!   [`DspContext`] (fixed for one activation) and [`Block`] (audio, parameters, events
//!   and everything the DSP sends back). [`Transport`] is the host's playhead.
//! - **Talking to the editor**: [`Message`] and [`message_tag`] for small messages both
//!   ways, [`Dsp::message_bytes`] and [`Reply`] for binary ones.
//! - **Plugin data**: [`DataMap`], the JSON object the editor edits and the state saves;
//!   [`Dsp::prepare_data`] turns it into a [`Data`] for the audio thread.
//! - **Main-thread work**: [`MainThread`] and [`MainContext`] (timers, file watching).
//! - **Instruments**: [`poly`] ([`Polyphony`], [`Voice`]) handles voices for you; the
//!   pieces it is built from are [`voices`], [`expression`] and [`NoteBuffer`].
//! - **MIDI**: [`events`] ([`Event`]) and [`midi`] (controller numbers, MIDI 2.0,
//!   MIDI-CI, MIDI files).
//! - **DSP building blocks**: [`nova_dsp`] (filters, delays, dynamics, FFT...),
//!   [`params`] and the smoothers ([`Smoother`], [`Ramp`]).
//! - **Testing**: [`offline::OfflineRunner`] runs the DSP without a host; [`testing`]
//!   has the in-process CLAP test host (the `testing` feature).
//! - **Debugging**: [`debug`] has real-time-safe logging and assertions.
//!
//! # Features
//!
//! None are on by default: `nova_plugin` alone is the headless runtime (DSP, parameters,
//! state, every plugin format), with no GUI code compiled or linked.
//!
//! - `editor`: the WebView editor, for plugin.toml's web `[ui] option`s (`dom`,
//!   `r3f-hybrid`, `r3f-full`).
//! - `native-editor`: the plugin's own native editor, for `[ui] option = "native"`
//!   (`native_editor`): a child view in the host's window drawn with any toolkit.
//! - `audio-io`: decoding audio files and resampling (`nova_plugin::audio_io`).
//! - `audio-io-opus`, `audio-io-vorbis-encoder`, `audio-io-mp3-encoder`: Ogg Opus reading
//!   and writing, Ogg Vorbis writing and MP3 writing on top of `audio-io`.
//! - `graph`: the plugin's `Dsp` as a node of a `nova_graph` processor graph
//!   (`graph::DspNode`; native targets).
//! - `osc`: Open Sound Control over UDP (`nova_plugin::osc`); off by default, since a
//!   plugin that uses it opens a socket.
//! - `testing`: the CLAP test host, for `[dev-dependencies]` only.

#![cfg_attr(docsrs, feature(doc_cfg))]
#![cfg_attr(
    test,
    allow(
        clippy::undocumented_unsafe_blocks,
        reason = "the tests call the unsafe entry points on values they have just built; which tests are built depends on the features"
    )
)]

#[cfg(not(target_family = "wasm"))]
mod bundle;
pub mod data;
pub mod debug;
mod denormals;
#[cfg(all(not(target_family = "wasm"), feature = "editor"))]
mod editor;
mod engine;
mod plugin_dsp;
#[cfg(target_os = "linux")]
mod run_loop_driver;
// Built without the `editor` feature: no WebView code at all, only what the entry needs.
#[cfg(all(not(target_family = "wasm"), not(feature = "editor")))]
#[path = "editor_off.rs"]
mod editor;
#[cfg(not(target_family = "wasm"))]
mod entry;
pub mod events;
pub mod expression;
#[cfg(all(feature = "graph", not(target_family = "wasm")))]
pub mod graph;
#[cfg(not(target_family = "wasm"))]
mod gui;
mod hot;
mod info;
mod load;
mod main_thread;
pub mod midi;
#[cfg(not(target_family = "wasm"))]
mod midi_ci;
mod midi_map;
#[cfg(all(feature = "native-editor", not(target_family = "wasm")))]
pub mod native_editor;
mod note_buffer;
pub mod offline;
#[cfg(all(
    any(feature = "editor", feature = "native-editor"),
    not(target_family = "wasm")
))]
pub mod param_menu;
#[cfg(not(target_family = "wasm"))]
pub mod paths;
mod payload;
pub mod poly;
#[cfg(not(target_family = "wasm"))]
mod processor;
#[cfg(all(debug_assertions, not(target_family = "wasm")))]
mod recorder;
mod sample;
#[cfg(not(target_family = "wasm"))]
mod shared;
mod shared_resource;
#[cfg(not(target_family = "wasm"))]
pub mod threads;
#[cfg(not(target_family = "wasm"))]
mod user_presets;
pub mod voices;
pub mod web;

pub use data::{Data, DataMap};
pub use denormals::FlushToZero;
pub use main_thread::{HostAutomation, MAIN_TO_EDITOR_CAPACITY, MainContext, MainThread};
pub use midi_map::{MidiAssignment, MidiMapEntry, controller_name};
/// A MIDI controller as plugin.toml's `[[midi_map]]` and MIDI learn name them.
pub use nova_plugin_api::MidiController;
/// The host's track ([`MainContext::track`]).
pub use nova_plugin_api::TrackInfo;
/// A transport request to the host ([`Block::request_transport`]).
pub use nova_plugin_api::TransportRequest;
/// Context menus: what one was opened on, and the items a plugin adds
/// ([`MainThread::context_menu`]).
pub use nova_plugin_api::{ContextMenuItem, ContextMenuTarget};
pub use payload::{MAX_PAYLOAD_BYTES, Reply};
pub use plugin_dsp::{
    Block, ChoiceParam, Chord, CurveKind, DEFAULT_EVENT_CAPACITY, Dsp, DspContext, FrameRate,
    KeyName, Message, NoteEnd, NoteModifier, ParamState, PitchSet, PluginFormat, RemotePage,
    SYSEX_POOL_BYTES, Tail, Timecode, Transport, message_tag,
};

#[cfg(not(target_family = "wasm"))]
pub use bundle::{BundledPlugin, NovaBundle};
#[cfg(not(target_family = "wasm"))]
pub use editor::{DEFAULT_DEV_URL, UiSource};
#[cfg(not(target_family = "wasm"))]
pub use entry::NovaEntry;
pub use events::{Event, EventKind, NoteExpression};
pub use expression::{
    Expression, LegacyMpe, Mpe, MpeZone, NoteExpressions, Tracking, TrackingModes,
};
pub use info::{
    BusConfig, BusDecl, BusDirection, ChannelLayout, ChannelType, IoConfig, LayoutKind, PluginInfo,
    PluginKind, Preset, SignalDecl, SignalKind, UiInfo, UiKeyboard, UiOption,
};
#[cfg(all(feature = "native-editor", not(target_family = "wasm")))]
pub use native_editor::{
    CEditor, Editor, EditorContext, EditorHandle, EditorWindow, LogicalSize, ParentWindow,
    ProcessingFault, raw_window_handle,
};
pub use note_buffer::NoteBuffer;
/// Loading audio files and resampling them (the `audio-io` feature).
#[cfg(feature = "audio-io")]
pub use nova_audio_io as audio_io;
/// DSP building blocks: filters (biquad, SVF, ladder, Linkwitz-Riley, FIR design),
/// delays, oscillators and wavetables, envelopes, dynamics (compressor, gate, limiter),
/// chorus, phaser, reverb, FFT/STFT, oversampling, convolution, a dry/wet mixer.
/// Optional: any Rust DSP crate works on `Block`'s slices.
pub use nova_dsp as dsp;
/// Open Sound Control over UDP (the `osc` feature, off by default). Using it makes the
/// plugin open a socket, on 127.0.0.1 unless the plugin chooses another address; Nova
/// itself makes no network calls.
#[cfg(feature = "osc")]
pub use nova_osc as osc;
pub use nova_params as params;
pub use nova_params::{Declick, LogRamp, Ramp, Smoother, Switch};
pub use poly::{NoteFilter, NoteRelease, NoteStart, Polyphony, Voice, VoiceMode};
pub use sample::{Precision, Sample};
pub use shared_resource::SharedResource;
pub use voices::{Allocation, StealPolicy, VoiceAllocator, VoiceId};

/// Decibels to linear gain. `-inf` (or anything below -144 dB) is silence.
pub use nova_dsp::level::db_to_gain;

/// The `log` crate: `nova_plugin::log::info!` and friends write to the plugin's log file
/// from threads that may allocate. On the audio thread use [`nova_log!`], [`nova_warn!`]
/// and [`nova_error!`] (see [`debug`]).
pub use log;
/// Runs `f` with allocation allowed again inside `process`, where debug builds otherwise
/// abort on one: for a rare exception, such as growing a buffer the first time an unusual
/// host setting appears. It only silences the check; release builds run `f` unchecked.
pub use nova_alloc_check::permit_alloc;
/// A bounded, lock-free, single-producer single-consumer queue for a plugin's own
/// threads: a `MainThread` or task feeding the DSP, or the DSP feeding a worker. `push`
/// and `pop` never allocate, lock or block; a full queue refuses the push (`try_push`
/// hands the value back, so the audio thread never drops one that frees memory). Allocate
/// it in `Dsp::new` and share it in an `Arc`.
pub use nova_sync::SpscRing;

/// Helpers for plugin tests. The test hosts and `test_host!` need the `testing` feature
/// (enable it in `[dev-dependencies]`).
pub mod testing {
    /// A native editor's context without a host or a window, for unit tests of its logic.
    #[cfg(all(
        feature = "testing",
        feature = "native-editor",
        not(target_family = "wasm")
    ))]
    pub use crate::native_editor::EditorTestHost;
    /// The CLAP bindings the test host speaks: its constants and structs, for a test that
    /// checks a flag or reads an extension.
    #[cfg(feature = "testing")]
    pub use clap_sys;
    #[cfg(feature = "testing")]
    pub use nova_clap_host::{
        ClapTestHost, DiscoveredLocation, DiscoveredPreset, GuiProbe, HostCalls, MainLoopCalls,
        ParamInfo, TestEvent, TestOutput, TestTransport,
    };
    /// The plugin core the format backends drive, for tests that drive it directly
    /// ([`NativeTestHost`]).
    #[cfg(feature = "testing")]
    pub use nova_plugin_api as core;
    #[cfg(feature = "testing")]
    pub use nova_plugin_api::testing::{NativeHostCalls, NativeOutput, NativeTestHost};

    /// Debug builds: how many DSP hot reloads this process has loaded.
    #[cfg(all(debug_assertions, not(target_family = "wasm")))]
    pub fn hot_reloads() -> u32 {
        crate::hot::reloads()
    }

    /// Runs `processor` for `blocks` blocks of `frames` frames, with every sample of its
    /// `channels` input channels at `input` and `events` in the first block, and returns
    /// each output channel's samples. Every block runs under [`assert_no_alloc`].
    #[cfg(all(feature = "graph", not(target_family = "wasm")))]
    pub fn run_graph(
        processor: &mut nova_graph::GraphProcessor,
        (channels, frames): (usize, usize),
        input: f32,
        blocks: usize,
        events: &[nova_graph::Event],
    ) -> Vec<Vec<f32>> {
        let input = vec![vec![input; frames]; channels];
        let mut output = vec![vec![0.0; frames]; channels];
        let mut all = vec![Vec::with_capacity(blocks * frames); channels];
        let mut events_in = nova_graph::EventBuffer::default();
        let mut events_out = nova_graph::EventBuffer::default();
        for block in 0..blocks {
            events_in.clear();
            if block == 0 {
                for event in events {
                    events_in.push(*event);
                }
            }
            events_out.clear();
            assert_no_alloc(|| {
                processor.process_block(
                    frames,
                    &input,
                    &mut output,
                    (&events_in, &mut events_out),
                    None,
                );
            });
            for (to, from) in all.iter_mut().zip(&output) {
                to.extend_from_slice(from);
            }
        }
        all
    }

    /// Runs `f`, aborting (with a backtrace) if it allocates. The check needs the allocator
    /// `export_plugin!` installs in debug builds; release builds run `f` unchecked, so
    /// tests can call it either way.
    pub fn assert_no_alloc<T>(f: impl FnOnce() -> T) -> T {
        nova_alloc_check::assert_no_alloc(f)
    }

    /// How many [`nova_debug_assert!`](crate::nova_debug_assert)s (and its `_eq`, `_ne`
    /// and `_failure` forms) have failed in this process: they log and count instead of
    /// panicking, so a test compares the count before and after the code it runs. Tests in
    /// one binary share the count.
    pub fn debug_assert_failures() -> u64 {
        crate::debug::debug_assert_failures()
    }

    /// The largest absolute sample.
    pub fn peak(samples: &[f32]) -> f32 {
        nova_dsp::buffer::peak(samples)
    }

    /// Root mean square level (0 for no samples).
    pub fn rms(samples: &[f32]) -> f32 {
        nova_dsp::buffer::rms(samples)
    }

    /// One saved state a release of the plugin wrote, loaded by the current code
    /// ([`released_states`]).
    #[derive(Debug)]
    pub struct ReleasedState {
        /// The state version of the fixture's file name.
        pub version: u32,
        /// The parameter values it loads to.
        pub params: crate::params::ParamStore,
        /// The whole chunk after migration: `editor`, `extra` (the plugin data) and the
        /// rest.
        pub chunk: crate::params::state::StateChunk,
    }

    /// Loads the state fixture of every released state version, 1 up to plugin.toml
    /// `state.version`, through the plugin's migrations, the way a host's saved session
    /// loads: `<manifest_dir>/tests/state/v<N>.json`, each saved by the release that wrote
    /// version N. Add the fixture before bumping `state.version`.
    ///
    /// ```ignore
    /// for state in released_states::<MyDsp>(&nova_generated::PLUGIN, env!("CARGO_MANIFEST_DIR")) {
    ///     assert_eq!(state.params.get(nova_generated::param::GAIN), Some(-6.0));
    /// }
    /// ```
    ///
    /// # Panics
    ///
    /// When a version's fixture is missing or doesn't load.
    pub fn released_states<D: crate::Dsp>(
        info: &'static crate::PluginInfo,
        manifest_dir: &str,
    ) -> Vec<ReleasedState> {
        (1..=info.state_version)
            .map(|version| {
                let path = format!("{manifest_dir}/tests/state/v{version}.json");
                let bytes = std::fs::read(&path)
                    .unwrap_or_else(|error| panic!("missing state fixture {path}: {error}"));
                let chunk = crate::params::state::parse(
                    &bytes,
                    info.id,
                    info.state_version,
                    &D::migrate_state,
                )
                .unwrap_or_else(|error| panic!("released state {path} must load: {error}"));
                let params = crate::params::ParamStore::new(info.params);
                crate::params::state::apply_params(&params, &chunk);
                ReleasedState {
                    version,
                    params,
                    chunk,
                }
            })
            .collect()
    }

    /// The plugin crate's CLAP entry, as [`ClapTestHost::new`] and
    /// [`ClapTestHost::wrapped`] take it: `nova_plugin::clap_entry!(my_plugin)`. Hides the
    /// `extern` declaration; [`test_host!`] is the usual way in.
    #[cfg(feature = "testing")]
    #[macro_export]
    macro_rules! clap_entry {
        ($crate_name:ident) => {{
            // Links the plugin crate, which defines get_clap_entry, even when the test
            // names nothing else of it.
            extern crate $crate_name as _;
            unsafe extern "C" {
                fn get_clap_entry() -> usize;
            }
            // SAFETY: the plugin crate's exported function, which takes no arguments and
            // returns the address of its static entry.
            unsafe { get_clap_entry() }
        }};
    }
    #[cfg(feature = "testing")]
    pub use clap_entry;

    /// A [`ClapTestHost`] for the plugin crate `$crate_name`, through its real CLAP entry,
    /// activated at 48 kHz with blocks of up to 512 (or `max_block`) samples:
    /// `let mut host = nova_plugin::test_host!(my_plugin);`. Hides the `extern` declaration
    /// and the `unsafe` the entry needs. `test_host!(my_plugin, inactive)` leaves it
    /// inactive, for what a host does before activating.
    ///
    /// For one plugin of a bundle (plugin.toml `[bundle]`, [`export_plugins!`]), name it
    /// by its module: `test_host!(my_bundle::trim)`, or `test_host!(my_bundle::trim, 256)`.
    ///
    /// [`export_plugins!`]: crate::export_plugins
    #[cfg(feature = "testing")]
    #[macro_export]
    macro_rules! test_host {
        (@inactive $crate_name:ident, $id:expr) => {{
            let entry = $crate::clap_entry!($crate_name);
            // SAFETY: `clap_entry!` gives the plugin crate's static CLAP entry.
            unsafe { $crate::testing::ClapTestHost::new(entry, $id) }
        }};
        (@active $crate_name:ident, $id:expr, $max_block:expr) => {{
            let mut host = $crate::test_host!(@inactive $crate_name, $id);
            host.activate(48_000.0, 1, $max_block);
            host
        }};
        ($crate_name:ident :: $plugin:ident) => {
            $crate::test_host!($crate_name::$plugin, 512)
        };
        ($crate_name:ident :: $plugin:ident, inactive) => {
            $crate::test_host!(@inactive $crate_name, $crate_name::nova_generated::$plugin::PLUGIN.id)
        };
        ($crate_name:ident :: $plugin:ident, $max_block:expr) => {
            $crate::test_host!(
                @active $crate_name,
                $crate_name::nova_generated::$plugin::PLUGIN.id,
                $max_block
            )
        };
        ($crate_name:ident) => {
            $crate::test_host!($crate_name, 512)
        };
        ($crate_name:ident, inactive) => {
            $crate::test_host!(@inactive $crate_name, $crate_name::nova_generated::PLUGIN.id)
        };
        ($crate_name:ident, $max_block:expr) => {
            $crate::test_host!(@active $crate_name, $crate_name::nova_generated::PLUGIN.id, $max_block)
        };
    }
    #[cfg(feature = "testing")]
    pub use test_host;
}

#[doc(hidden)]
pub mod __private {
    /// This crate, for code generated into a plugin crate (`include_generated!`).
    pub use crate as runtime;
    #[cfg(all(debug_assertions, not(target_family = "wasm")))]
    pub use crate::hot::{
        ErasedDsp, Guarded as HotGuarded, HotConfig, fingerprint as hot_fingerprint,
    };
    #[cfg(all(not(target_family = "wasm"), feature = "aax"))]
    pub use nova_aax;
    #[cfg(debug_assertions)]
    pub use nova_alloc_check::CheckingAllocator;
    #[cfg(target_os = "macos")]
    pub use nova_auv2;
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub use nova_auv3;
    pub use nova_clap_adapter;
    #[cfg(not(target_family = "wasm"))]
    pub use nova_lv2;
    pub use nova_plugin_api;
    pub use nova_plugin_api::layout::{ChannelLayout, IoConfig, LayoutKind};
    pub use nova_plugin_api::{
        AaxAuxOutput, AaxChannelMaps, AaxDescriptor, AaxMeterConfig, AaxStemConfig, Auv2Descriptor,
        Keyswitch, Lv2Descriptor, Lv2Variant, NoteName, PluginDescriptor, PluginFeature,
        PresetDescriptor, RemoteControlsPage, Vst3Descriptor,
    };
    #[cfg(all(not(target_family = "wasm"), feature = "standalone"))]
    pub use nova_standalone;
    #[cfg(not(target_family = "wasm"))]
    pub use nova_vst3;
}

/// Includes the Rust bindings generated from plugin.toml as `mod nova_generated`
/// (`PARAMS`, `param::*` IDs, `param_index::*`, `SIGNALS`, `PLUGIN`).
///
/// The bindings name this crate through `crate::__nova_plugin`, set here, so they work
/// whatever the plugin crate calls it (`nova_plugin`, or the `nova` facade's `plugin`).
#[macro_export]
macro_rules! include_generated {
    () => {
        #[doc(hidden)]
        use $crate::__private::runtime as __nova_plugin;
        include!(concat!(env!("OUT_DIR"), "/nova_generated.rs"));
    };
}

/// Includes the product descriptors generated from plugin.toml as `mod descriptors`
/// (`PLUGIN_DESCRIPTORS` and each format's own), or as a module of the name given: for a
/// crate that makes its own entry ([`export_entry!`]). [`export_plugin!`] includes them
/// itself.
#[macro_export]
macro_rules! include_descriptors {
    () => {
        $crate::include_descriptors!(descriptors);
    };
    ($module:ident) => {
        #[allow(
            dead_code,
            unused_imports,
            unreachable_pub,
            reason = "the generated descriptors cover every format; a build reads its own"
        )]
        mod $module {
            use $crate::__private::{
                AaxAuxOutput, AaxChannelMaps, AaxDescriptor, AaxMeterConfig, AaxStemConfig,
                Auv2Descriptor, ChannelLayout, IoConfig, LayoutKind, Lv2Descriptor, Lv2Variant,
                PluginDescriptor, PluginFeature, Vst3Descriptor,
            };
            include!(concat!(env!("OUT_DIR"), "/nova_plugin_descriptors.rs"));
        }
    };
}

/// Where a debug build writes its log file, for a `LogConfig`: the `.log` folder beside
/// the plugin crate. `None` in a release build, which logs to the user's log folder and
/// must not carry the developer's source path in its binary.
#[macro_export]
macro_rules! dev_log_directory {
    () => {{
        #[cfg(debug_assertions)]
        const DIRECTORY: Option<&str> = Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../.log"));
        #[cfg(not(debug_assertions))]
        const DIRECTORY: Option<&str> = None;
        DIRECTORY
    }};
}

/// Exports the plugin entry for a [`Dsp`] type: CLAP, or the native VST3 module or AU
/// component or the standalone app when `nova build` builds that format (`--cfg
/// nova_format_vst3`, `nova_format_au`, `nova_format_standalone`). Call once, at the crate
/// root, after [`include_generated!`]. Debug builds install `nova_alloc_check`'s allocator;
/// release builds set no global allocator.
#[allow(
    clippy::crate_in_macro_def,
    reason = "`crate::nova_generated` names the plugin crate's generated module on purpose; whether the lint fires depends on the target's branch of the macro"
)]
#[macro_export]
macro_rules! export_plugin {
    ($dsp:ty) => {
        #[cfg(not(target_family = "wasm"))]
        $crate::__export_native!($dsp);
        #[cfg(target_family = "wasm")]
        $crate::__export_web!($dsp);
    };
}

/// What every native export needs besides its entry: the checking allocator in debug
/// builds, the generated descriptors, and where the editor and its helper come from.
#[doc(hidden)]
#[macro_export]
macro_rules! __export_common {
    () => {
        #[cfg(debug_assertions)]
        #[global_allocator]
        static __NOVA_ALLOCATOR: $crate::__private::CheckingAllocator =
            $crate::__private::CheckingAllocator;

        $crate::include_descriptors!(__nova_products);

        #[cfg(not(debug_assertions))]
        const __NOVA_UI: $crate::UiSource =
            $crate::UiSource::Bundle(include_bytes!(concat!(env!("OUT_DIR"), "/nova_ui.zip")));
        #[cfg(debug_assertions)]
        const __NOVA_UI: $crate::UiSource = $crate::UiSource::DevServer($crate::DEFAULT_DEV_URL);

        const __NOVA_DEV_LOG_DIRECTORY: Option<&str> = $crate::dev_log_directory!();

        // Linux: the editor helper `nova build` embedded (an empty file otherwise).
        const __NOVA_EDITOR_HELPER: &[u8] =
            include_bytes!(concat!(env!("OUT_DIR"), "/nova-webview-helper"));
    };
}

/// The plugin entry (`export_plugin!` on native targets).
#[doc(hidden)]
#[allow(
    clippy::crate_in_macro_def,
    reason = "`crate::nova_generated` names the plugin crate's generated module on purpose; whether the lint fires depends on the target's branch of the macro"
)]
#[macro_export]
macro_rules! __export_native {
    ($dsp:ty) => {
        $crate::__export_common!();

        // Debug builds: DSP hot reload. The plugin watches its own library in cargo's
        // target directory and builds its DSP from a rebuilt one through these symbols.
        #[cfg(debug_assertions)]
        static __NOVA_HOT: $crate::__private::HotConfig = $crate::__private::HotConfig {
            profile_dir: env!("NOVA_HOT_PROFILE_DIR"),
            crate_name: env!("CARGO_CRATE_NAME"),
            fingerprint: env!("NOVA_HOT_FINGERPRINT"),
        };

        static __NOVA_ENTRY: $crate::NovaEntry<$dsp> = {
            let entry = $crate::NovaEntry::new(
                __nova_products::PLUGIN_DESCRIPTORS,
                &crate::nova_generated::PLUGIN,
                __NOVA_UI,
                __NOVA_DEV_LOG_DIRECTORY,
            )
            .editor_helper(__NOVA_EDITOR_HELPER);
            #[cfg(debug_assertions)]
            let entry = entry.hot_reload(&__NOVA_HOT);
            entry
        };

        #[cfg(debug_assertions)]
        #[doc(hidden)]
        #[unsafe(no_mangle)]
        pub fn __nova_hot_new(
            context: &$crate::DspContext,
            params: &[f32],
        ) -> Box<dyn $crate::__private::ErasedDsp<<$dsp as $crate::Dsp>::Sample>> {
            // Guarded: the reloaded library checks its own allocations.
            Box::new($crate::__private::HotGuarded::new(
                <$dsp as $crate::Dsp>::new(context, params),
            ))
        }

        #[cfg(debug_assertions)]
        #[doc(hidden)]
        #[unsafe(no_mangle)]
        pub fn __nova_hot_fingerprint() -> u64 {
            $crate::__private::hot_fingerprint::<<$dsp as $crate::Dsp>::Sample>(env!(
                "NOVA_HOT_FINGERPRINT"
            ))
        }

        /// The plugin's entry as the format-neutral core sees it, for
        /// `nova_plugin::testing::NativeTestHost`.
        #[doc(hidden)]
        pub fn __nova_plugin_entry() -> &'static dyn $crate::__private::nova_plugin_api::PluginEntry
        {
            &__NOVA_ENTRY
        }

        // The macros wrap the entry in a module, so name the static by its path.
        $crate::export_entry! {
            entry: &crate::__NOVA_ENTRY,
        }
    };
}

/// Exports one CLAP entry for several plugins built from one crate (plugin.toml
/// `[bundle]`): each plugin's module name, from the bundle's `plugins` list, with its
/// [`Dsp`] type. Call once, at the crate root, after [`include_generated!`]:
///
/// ```ignore
/// nova_plugin::include_generated!();
/// nova_plugin::export_plugins!(trim => Trim, balance => Balance);
/// ```
///
/// Hosts list the plugins in plugin.toml's order, whatever order they are named in here;
/// the build's VST3, AU and AAX bundles list every one. Debug builds install
/// `nova_alloc_check`'s allocator as [`export_plugin!`] does, but don't hot-reload the DSP
/// (that needs one DSP per library). The web build takes one plugin per crate.
#[allow(
    clippy::crate_in_macro_def,
    reason = "`crate::nova_generated` names the plugin crate's generated module on purpose; whether the lint fires depends on the target's branch of the macro"
)]
#[macro_export]
macro_rules! export_plugins {
    ($($module:ident => $dsp:ty),+ $(,)?) => {
        #[cfg(target_family = "wasm")]
        compile_error!("export_plugins!: the web build (`nova web`) takes one plugin per crate");

        #[cfg(not(target_family = "wasm"))]
        $crate::__export_common!();

        // Each plugin's entry is a static inside its own block, so the DSP types are named
        // as the crate root sees them.
        #[cfg(not(target_family = "wasm"))]
        static __NOVA_BUNDLE: $crate::NovaBundle = $crate::NovaBundle::new(
            &[$({
                static ENTRY: $crate::NovaEntry<$dsp> = $crate::NovaEntry::new(
                    __nova_products::$module::DESCRIPTORS,
                    &crate::nova_generated::$module::PLUGIN,
                    __NOVA_UI,
                    __NOVA_DEV_LOG_DIRECTORY,
                )
                .editor_helper(__NOVA_EDITOR_HELPER);
                &ENTRY
            }),+],
            __nova_products::BUNDLE_NAME,
            __NOVA_DEV_LOG_DIRECTORY,
        );

        /// The bundle's entry as the format-neutral core sees it, for
        /// `nova_plugin::testing::NativeTestHost`.
        #[cfg(not(target_family = "wasm"))]
        #[doc(hidden)]
        pub fn __nova_plugin_entry()
        -> &'static dyn $crate::__private::nova_plugin_api::PluginEntry {
            &__NOVA_BUNDLE
        }

        #[cfg(not(target_family = "wasm"))]
        $crate::export_entry! {
            entry: &crate::__NOVA_BUNDLE,
        }
    };
}

/// Exports `entry` (a `&'static dyn PluginEntry`) for the format this build is for: CLAP
/// (which the clap-wrapper formats link too), the native VST3, AU, AAX or LV2, the AUv3
/// app extension's `fn main`, or the native standalone app's, when `nova build` builds
/// that (`--cfg nova_format_vst3`, `nova_format_au`, `nova_format_auv3`,
/// `nova_format_aax`, `nova_format_lv2`, `nova_format_standalone`). [`export_plugin!`] and [`export_plugins!`] call it; a plugin
/// with an entry of its own (a rack built on nova_host_kit) calls it once at the crate root:
///
/// ```ignore
/// nova_plugin::export_entry! { entry: &crate::ENTRY }
/// ```
#[macro_export]
macro_rules! export_entry {
    (entry: $entry:expr $(,)?) => {
        #[cfg(not(any(
            nova_format_vst3,
            nova_format_au,
            nova_format_auv3,
            nova_format_aax,
            nova_format_lv2,
            nova_format_standalone
        )))]
        $crate::__private::nova_clap_adapter::export_clap_entry! {
            entry: $entry,
        }
        // The crate is compiled as a program: `main` must be at its root, where this
        // macro is called. `nova build` names the plugin and its audio-input choice.
        #[cfg(nova_format_standalone)]
        fn main() -> ::std::process::ExitCode {
            $crate::__private::nova_standalone::run(
                $entry,
                $crate::__private::nova_standalone::StandaloneConfig {
                    plugin_id: ::core::option_env!("NOVA_STANDALONE_PLUGIN_ID"),
                    audio_input: ::core::matches!(
                        ::core::option_env!("NOVA_STANDALONE_AUDIO_INPUT"),
                        ::core::option::Option::Some("1")
                    ),
                },
            )
        }
        #[cfg(nova_format_vst3)]
        $crate::__private::nova_vst3::export_vst3_entry! {
            entry: $entry,
        }
        #[cfg(nova_format_lv2)]
        $crate::__private::nova_lv2::export_lv2_entry! {
            entry: $entry,
        }
        #[cfg(all(target_os = "macos", nova_format_au))]
        $crate::__private::nova_auv2::export_au_entry! {
            entry: $entry,
        }
        // The native AAX backend: `nova build` turns on the `aax` feature with the cfg.
        #[cfg(nova_format_aax)]
        $crate::__private::nova_aax::export_aax_entry! {
            entry: $entry,
        }
        // A program too: the extension's `main` (and, on iOS, the container app's).
        #[cfg(all(any(target_os = "macos", target_os = "ios"), nova_format_auv3))]
        $crate::__private::nova_auv3::export_auv3_entry! {
            entry: $entry,
        }
    };
}

/// The web build's exports (`export_plugin!` on WebAssembly): a C ABI over
/// [`web::WebRunner`] for the AudioWorklet. Handles index a [`web::Handles`] table.
#[doc(hidden)]
#[allow(
    clippy::crate_in_macro_def,
    reason = "`crate::nova_generated` names the plugin crate's generated module on purpose; whether the lint fires depends on the target's branch of the macro"
)]
#[macro_export]
macro_rules! __export_web {
    ($dsp:ty) => {
        #[allow(
            unreachable_pub,
            clippy::missing_safety_doc,
            reason = "the module's functions are the web build's exports, called from JavaScript"
        )]
        mod __nova_web {
            // The DSP type is named as the plugin crate's root sees it.
            use super::*;
            use $crate::web::WebRunner;
            type Runner = WebRunner<$dsp>;

            thread_local! {
                // The worklet calls from its one thread.
                static RUNNERS: std::cell::RefCell<$crate::web::Handles<Runner>> =
                    std::cell::RefCell::new($crate::web::Handles::default());
            }

            /// Runs `f` on the runner for `handle`, or returns `missing` for a handle that
            /// isn't live (zero, stale or never issued).
            fn with<R>(handle: u32, missing: R, f: impl FnOnce(&mut Runner) -> R) -> R {
                RUNNERS.with(|runners| match runners.borrow_mut().get_mut(handle) {
                    Some(runner) => f(runner),
                    None => missing,
                })
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn nova_web_abi() -> u32 {
                $crate::web::ABI_VERSION
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nova_web_create(sample_rate: f64, channels: u32) -> u32 {
                let runner = Runner::new(
                    &crate::nova_generated::PLUGIN,
                    sample_rate,
                    channels as usize,
                );
                RUNNERS.with(|runners| runners.borrow_mut().insert(runner))
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nova_web_destroy(handle: u32) {
                let runner = RUNNERS.with(|runners| runners.borrow_mut().remove(handle));
                drop(runner);
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nova_web_channels(handle: u32) -> u32 {
                with(handle, 0, |runner| runner.channel_count() as u32)
            }
            /// The channel's buffer (stable for the runner's life), or null.
            #[unsafe(no_mangle)]
            pub extern "C" fn nova_web_channel(handle: u32, index: u32) -> *mut f32 {
                with(handle, std::ptr::null_mut(), |runner| {
                    runner
                        .channel(index as usize)
                        .map_or(std::ptr::null_mut(), |channel| channel.as_mut_ptr())
                })
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nova_web_process(handle: u32, frames: u32) {
                with(handle, (), |runner| runner.process(frames as usize));
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nova_web_set_param(handle: u32, id: u32, plain: f64) -> u32 {
                with(handle, 0, |runner| runner.set_param(id, plain) as u32)
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nova_web_midi(handle: u32, status: u32, data1: u32, data2: u32) {
                with(handle, (), |runner| {
                    runner.send_midi(status as u8, data1 as u8, data2 as u8)
                });
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nova_web_message(
                handle: u32,
                tag: u32,
                values: *const f32,
                count: u32,
            ) {
                let count = (count as usize).min(8);
                let values = if values.is_null()
                    || count == 0
                    || (values as usize) % std::mem::align_of::<f32>() != 0
                {
                    &[][..]
                } else {
                    // SAFETY: an aligned, non-null buffer the worklet allocated with
                    // nova_web_alloc, holding `count` (at most 8) floats.
                    unsafe { std::slice::from_raw_parts(values, count) }
                };
                with(handle, (), |runner| runner.send_message(tag, values));
            }
            /// Where the worklet writes `len` bytes of plugin data JSON before
            /// nova_web_set_data, or 0 for a handle that isn't live. Valid until the next
            /// call that can allocate.
            #[unsafe(no_mangle)]
            pub extern "C" fn nova_web_data_buffer(handle: u32, len: u32) -> usize {
                with(handle, 0, |runner| {
                    runner.data_buffer(len as usize).as_mut_ptr() as usize
                })
            }
            /// Applies the data written to nova_web_data_buffer (prepare_data runs). 1 on
            /// success, 0 if it wasn't a JSON object.
            #[unsafe(no_mangle)]
            pub extern "C" fn nova_web_set_data(handle: u32) -> u32 {
                with(handle, 0, |runner| u32::from(runner.set_data_json()))
            }
            /// Where the worklet writes a binary message of `len` bytes before
            /// nova_web_send_bytes, or 0 (write nothing) for more than MAX_PAYLOAD_BYTES
            /// or a handle that isn't live. Valid until the next call that can allocate.
            #[unsafe(no_mangle)]
            pub extern "C" fn nova_web_bytes_buffer(handle: u32, len: u32) -> usize {
                with(handle, 0, |runner| {
                    runner
                        .bytes_buffer(len as usize)
                        .map_or(0, |buffer| buffer.as_mut_ptr() as usize)
                })
            }
            /// Delivers the message written to nova_web_bytes_buffer to
            /// Dsp::message_bytes; `id` non-zero makes it a request whose answer comes back
            /// in the events. 1 if delivered.
            #[unsafe(no_mangle)]
            pub extern "C" fn nova_web_send_bytes(handle: u32, tag: u32, id: u32) -> u32 {
                with(handle, 0, |runner| u32::from(runner.send_bytes(tag, id)))
            }
            /// The pointer of a new signal batch, or 0; its length is nova_web_batch_len.
            #[unsafe(no_mangle)]
            pub extern "C" fn nova_web_batch(handle: u32) -> usize {
                with(handle, 0, |runner| {
                    runner
                        .take_batch()
                        .map_or(0, |batch| batch.as_ptr() as usize)
                })
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nova_web_batch_len(handle: u32) -> u32 {
                with(handle, 0, |runner| runner.batch_len() as u32)
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nova_web_events(handle: u32) -> usize {
                with(handle, 0, |runner| runner.events().as_ptr() as usize)
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nova_web_events_len(handle: u32) -> u32 {
                with(handle, 0, |runner| runner.events().len() as u32)
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nova_web_clear_events(handle: u32) {
                with(handle, (), |runner| runner.clear_events());
            }
            /// Scratch memory for the worklet (message values), aligned for f32. Never
            /// freed: the worklet allocates once.
            #[unsafe(no_mangle)]
            pub extern "C" fn nova_web_alloc(bytes: u32) -> *mut f32 {
                let floats = (bytes as usize).div_ceil(std::mem::size_of::<f32>());
                Box::leak(vec![0_f32; floats].into_boxed_slice()).as_mut_ptr()
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::db_to_gain;

    #[test]
    fn db_to_gain_matches_reference_points() {
        assert_eq!(db_to_gain(0.0), 1.0);
        assert!((db_to_gain(-6.0206) - 0.5).abs() < 1e-4);
        assert_eq!(db_to_gain(-200.0), 0.0);
    }

    #[test]
    fn only_a_debug_build_names_the_developers_log_folder() {
        let directory: Option<&str> = crate::dev_log_directory!();
        if cfg!(debug_assertions) {
            let expected = concat!(env!("CARGO_MANIFEST_DIR"), "/../.log");
            assert_eq!(directory, Some(expected));
        } else {
            assert_eq!(directory, None);
        }
    }
}
