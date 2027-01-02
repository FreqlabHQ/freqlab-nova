//! A rack's shared state without a host or an editor, for the rack's unit tests.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use nova_plugin_api::{
    DetectedHost, GuiSize, HostAudioPorts, HostContext, HostFamily, HostGui, HostLifecycle,
    HostNotePorts, HostParams, HostRunLoop, HostState, LoadedFormat, NotePortsRescanFlags,
    PluginError, PluginInstanceContext, PluginResult, SystemContext,
};

use nova_plugin_host::HostInfo;

use super::shared::Shared;
use nova_plugin_api::layout::{BusDecl, BusDirection, ChannelLayout, IoConfig};

use super::{RackAudio, RackKind, RackNetwork, RackSpec, UiSource};
use crate::plugin::Isolation;
use crate::slot::LatencyMode;

pub(crate) const BYPASS: u32 = 1;
pub(crate) const MACROS: [u32; 2] = [10, 11];

/// A stereo sidechain.
static SIDECHAIN: [BusDecl; 1] = [BusDecl {
    key: "sidechain",
    name: "Sidechain",
    direction: BusDirection::Input,
    channels: 2,
    layout: &ChannelLayout::STEREO,
    default_active: true,
}];

/// An effect rack with two macros that hosts in process (no helper to build or start).
pub(crate) static SPEC: RackSpec = RackSpec {
    plugin_id: "com.freqlab.test.rack-unit",
    name: "Rack Unit",
    kind: RackKind::Effect,
    audio: RackAudio::new(&[IoConfig::STEREO], &SIDECHAIN),
    macro_ids: &MACROS,
    bypass_id: BYPASS,
    ui: UiSource::DevServer("http://127.0.0.1:1"),
    editor_helper: &[],
    product: "Nova Rack Unit Test",
    setup: None,
    network: RackNetwork::OFFLINE,
    isolation: Isolation::InProcess,
    latency: LatencyMode::Exact,
};

/// The same rack with an editor that may reach a store.
pub(crate) static ONLINE_SPEC: RackSpec = RackSpec {
    network: RackNetwork {
        connect: &["https://store.example"],
        images: &[],
    },
    ..SPEC
};

/// What the rack asked of its host, counted.
#[derive(Default)]
pub(crate) struct Host {
    pub(crate) callbacks: AtomicU32,
    pub(crate) restarts: AtomicU32,
    pub(crate) dirty: AtomicU32,
    pub(crate) flushes: AtomicU32,
}

impl Host {
    pub(crate) fn count(counter: &AtomicU32) -> u32 {
        counter.load(Ordering::Acquire)
    }
}

impl HostParams for Host {
    fn request_flush(&self) {
        self.flushes.fetch_add(1, Ordering::AcqRel);
    }
}

impl HostState for Host {
    fn mark_dirty(&self) {
        self.dirty.fetch_add(1, Ordering::AcqRel);
    }
}

impl HostAudioPorts for Host {}

impl HostNotePorts for Host {
    fn rescan(&self, _flags: NotePortsRescanFlags) {}
}

impl HostLifecycle for Host {
    fn request_restart(&self) {
        self.restarts.fetch_add(1, Ordering::AcqRel);
    }

    fn request_process(&self) {}

    fn request_callback(&self) {
        self.callbacks.fetch_add(1, Ordering::AcqRel);
    }
}

impl HostGui for Host {
    fn request_resize(&self, _size: GuiSize) -> PluginResult<()> {
        Err(PluginError::Message("no window".into()))
    }
}

impl HostRunLoop for Host {}

/// A rack of `spec` whose main thread is the calling one, keeping its files in a fresh
/// folder named after `test`, and its host.
pub(crate) fn rack(spec: &'static RackSpec, test: &str) -> (Arc<Shared>, Arc<Host>, PathBuf) {
    let host = Arc::new(Host::default());
    let (host_context, _) = HostContext::new(
        DetectedHost {
            family: HostFamily::Unknown,
            display_name: "Rack unit tests".into(),
            process_name: "rack-unit-tests".into(),
            process_path: String::new(),
            version: None,
        },
        LoadedFormat::Clap,
        SystemContext::detect(),
    );
    let context = PluginInstanceContext {
        host_params: host.clone(),
        host_state: host.clone(),
        host_audio_ports: host.clone(),
        host_note_ports: host.clone(),
        host_lifecycle: host.clone(),
        host_gui: host.clone(),
        host_run_loop: host.clone(),
        host_context,
        format: LoadedFormat::Clap,
        processor_fault: Arc::default(),
    };
    let data = crate::testing::scratch(test);
    let host_info = HostInfo {
        name: spec.name.into(),
        ..HostInfo::default()
    };
    let shared = Arc::new(Shared::with_data(
        spec,
        host_info,
        &context,
        Some(data.clone()),
    ));
    (shared, host, data)
}
