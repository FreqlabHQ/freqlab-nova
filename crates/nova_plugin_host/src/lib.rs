//! Hosting CLAP, VST3, AU and LV2 plugins: finding and scanning them, keeping the list,
//! and running instances, real-time safe.
//!
//! - **Finding plugins**: [`default_search_paths`] (the CLAP spec's folders plus
//!   `CLAP_PATH`), [`all_search_paths`] (VST3, LV2 and AU folders too) and
//!   [`find_plugins`].
//! - **Scanning**: [`OutOfProcessScanner`] scans each file in a child process with a time
//!   limit, so a plugin that crashes or hangs takes down the child, not the host;
//!   [`InProcessScanner`] for trusted files (with a dead man's pedal for crash recovery).
//! - **The plugin list**: [`KnownPluginList`] caches descriptions on disk, rescans only
//!   changed files, and blocks files that crashed or hung a scan.
//! - **Instances**: [`ClapInstance`] (main thread) creates the plugin, reads and sets
//!   parameters, saves and loads state, reports ports, latency and tail, embeds the
//!   editor, and runs the plugin's main-thread callbacks and timers ([`ClapInstance::poll`]).
//!   [`ClapInstance::activate`] returns a [`ClapProcessor`] for the audio thread,
//!   which processes without allocating and is a [`nova_graph::Node`], so hosted plugins
//!   drop straight into a [`nova_graph::Graph`].
//!
//! ```no_run
//! use nova_plugin_host::{HostInfo, KnownPluginList, OutOfProcessScanner, ClapInstance};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let mut list = KnownPluginList::load("plugins.json".as_ref())?;
//! let scanner = OutOfProcessScanner::new("nova-plugin-scanner");
//! list.scan(&scanner, &nova_plugin_host::default_search_paths(), |_, _, _| {});
//! list.save("plugins.json".as_ref())?;
//!
//! let reverb = list.find("com.example.reverb").ok_or("not installed")?;
//! let mut instance = ClapInstance::load(&reverb.path, &reverb.id, &HostInfo::default())?;
//! let processor = instance.activate(48_000.0, 1, 512)?;
//! // Hand `processor` to the audio thread, or add it to a graph.
//! # drop(processor);
//! # Ok(())
//! # }
//! ```
//!
//! - **Other formats**: `vst3` hosts VST3 plugins through the vendored VST3 SDK's
//!   hosting helpers (feature `vst3`), `au` hosts Audio Unit v2 plugins
//!   through AudioToolbox (macOS). [`create_instance`] makes any of them from a
//!   [`PluginDescription`] behind one [`HostedPlugin`] interface, and scanning, the plugin
//!   list and the graph treat all three alike.

#![cfg_attr(docsrs, feature(doc_cfg))]

#[cfg(target_os = "macos")]
pub mod au;
mod description;
#[cfg(target_os = "macos")]
pub mod editor_window;
#[cfg(windows)]
#[path = "editor_window_win.rs"]
pub mod editor_window;
mod error;
mod events;
mod extensions;
mod fault;
mod files;
mod format;
mod gui;
mod host;
mod host_ext;
mod instance;
mod io;
#[cfg(any(unix, windows))]
pub use nova_ipc as ipc;
mod known;
mod library;
mod limits;
pub mod lv2;
pub mod nesting;
mod params;
mod paths;
mod plugin_log;
mod plugin_presets;
mod presets;
mod processor;
mod quirks;
mod realtime;
#[cfg(any(unix, windows))]
pub mod remote;
mod scan;
mod strings;
mod tail;
#[cfg(any(unix, windows))]
mod thread_pool;
mod threads;
#[cfg(feature = "vst3")]
pub mod vst3;

pub use description::{
    Category, NotePorts, PluginDescription, PluginFormat, PortSummary, modified_time,
};
pub use error::{CrashInfo, HostError, Misbehavior, ScanError, os_status_text};
pub use extensions::{
    AudioPortsConfig, AutomationState, MenuChoice, MenuItem, NoteName, PopupMenu, PortLayout,
    PortRequest, PortShape, PortShapes, RemoteControlsPage, StateContext, VoiceInfo,
};
pub use fault::{DEFAULT_STALL_TIMEOUT, PluginFault};
pub use format::{FormatInstance, HostedPlugin, InProcessPlugin, create_instance};
pub use gui::{GuiApi, GuiResizeHints};
pub use host::{ContextMenuTarget, HostInfo, HostRequest, TrackInfo, TransportRequest};
pub use instance::{AudioPortInfo, ClapInstance, NotePortInfo, Tail};
pub use io::Precision;
pub use known::{KnownPluginList, ScanFailure, ScanReport, SortOrder};
pub use library::{ClapDescriptor, ClapLibrary, binary_path};
pub use limits::{
    MAX_BLOCK, MAX_CHANNELS, MAX_LATENCY_SECONDS, MAX_PORT_CHANNELS, MAX_PORTS, MAX_SAMPLE_RATE,
};
pub use nesting::{HostingChain, NestingLimits, RecursionError, load_nested};
/// The ambisonic configurations a [`PortLayout`] converts to and from.
pub use nova_speakers::{AmbisonicConfig, AmbisonicNormalization, AmbisonicOrdering};
pub use params::ParamInfo;
pub use paths::{
    all_search_paths, clap_path, default_search_paths, find_plugins, vst3_search_paths,
};
pub use plugin_presets::{
    MAX_PRESET_FILE, PluginPreset, PresetRef, preset_files, read_preset_file,
};
pub use presets::{DeclaredLocation, Preset, PresetDiscovery, PresetLocation};
pub use processor::{ClapProcessor, ProcessStatus};
#[cfg(any(unix, windows))]
pub use remote::{BlockBudget, OnCrash, REMOTE_ARG, RemoteOptions, RemotePlugin, RemoteProcessor};
pub use scan::{
    DEFAULT_SCAN_TIMEOUT, InProcessScanner, OutOfProcessScanner, SCAN_ARG, ScanControl, Scanner,
    helper_main, helper_main_from, scan_file,
};
pub use tail::{
    DEFAULT_TAIL_SECONDS, SILENCE_WINDOW_SECONDS, SILENT_LEVEL, TailWatch, default_tail, is_silent,
};
#[cfg(any(unix, windows))]
pub use thread_pool::{set_thread_pool_workgroup, thread_pool_workers};
pub use threads::{ThreadRule, ThreadViolation};
