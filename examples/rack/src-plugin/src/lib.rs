//! A plugin that hosts another plugin (which may be a rack itself).
//!
//! The child (a CLAP file and plugin ID) and the child's own state live in the rack's
//! state (see `state`); the child runs as a node of a `nova_graph` graph on the rack's
//! audio thread, gets the host's transport, and its latency and tail are the rack's. When
//! the child asks for a restart (a new latency), the rack asks its own host and reports the
//! new latency from its next activation; a tail change is passed up from the rack's audio
//! thread, as CLAP requires. The rack's Macro parameter drives one child parameter; its
//! editor is the child's, embedded in the rack's window. Loads go through
//! `nova::hosting::load_nested`, so a rack that is told to load itself endlessly stops at
//! the recursion guard's limits and says so in its Nesting Status parameter.
//!
//! # Why this isn't a `Dsp`
//!
//! It is built on `nova_plugin_api`, the plugin core `nova_plugin` itself sits on, with
//! `nova::export_entry!` for its entry, and plugin.toml and `nova_build` as usual for
//! its parameters and descriptors. A `Dsp` can't host a plugin, because the runtime
//! doesn't give it:
//!
//! - **A main-thread object tied to the DSP**: `Dsp::new` runs per activation with no
//!   link to the instance's `MainThread`, which can only send `Copy` messages; a hosted
//!   plugin's main-thread half (`ClapInstance`, `!Send`) can't be handed to the DSP that
//!   runs its processor, nor polled by the instance that owns it.
//! - **A save hook**: the state is parameters plus the plugin data, written by the editor;
//!   nothing lets plugin code put the child's current state into the blob when the host
//!   saves.
//! - **A native parent view**: the editor is a WebView; there is no `NSView`/`HWND` for a
//!   child editor to embed into, inside or beside it.
//! - **The plugin's `clap_host`**: the adapter hides it, so a Nova plugin can't read its
//!   host's hosting chain (`nova::hosting::nesting`) across binaries.

nova::include_generated!();

mod gui;
mod params;
mod processor;
mod rack;
pub mod state;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use nova::host_kit::Idler;
use nova::plugin_api::{
    ActivateContext, ActivateResult, AudioPortFlags, AudioPortInfo, AudioPortType,
    InactiveProcessor, LogConfig, PluginAudioPortsExtension, PluginDescriptor, PluginEntry,
    PluginError, PluginFactory, PluginGuiExtension, PluginInstance, PluginInstanceContext,
    PluginLatencyExtension, PluginParamsQuery, PluginResult, PluginStateExtension,
    PluginTailExtension, PreparedStateSave, State,
};

use crate::processor::{InactiveRack, RackProcessor};
use crate::rack::Shared;

#[cfg(debug_assertions)]
#[global_allocator]
static ALLOCATOR: nova::alloc_check::CheckingAllocator = nova::alloc_check::CheckingAllocator;

nova::include_descriptors!();

/// How often the rack serves its child's main-thread side (Nova's own idle rate): the
/// adapter offers products no timer, and a hosted plugin's callbacks, timers and editor
/// edits only run when the rack polls it.
const IDLE: Duration = Duration::from_millis(50);

struct RackEntry {
    log: LogConfig,
}

static ENTRY: RackEntry = RackEntry {
    log: LogConfig::new(nova_generated::PLUGIN.name, nova::dev_log_directory!()),
};

impl PluginEntry for RackEntry {
    fn log_config(&'static self) -> Option<&'static LogConfig> {
        Some(&self.log)
    }

    fn plugin_factory(&self) -> Option<&dyn PluginFactory> {
        Some(self)
    }
}

impl PluginFactory for RackEntry {
    fn plugin_count(&self) -> u32 {
        descriptors::PLUGIN_DESCRIPTORS.len() as u32
    }

    fn plugin_descriptor(&self, index: u32) -> Option<PluginDescriptor> {
        descriptors::PLUGIN_DESCRIPTORS.get(index as usize).copied()
    }

    fn create_plugin(
        &self,
        plugin_id: &str,
        context: PluginInstanceContext,
    ) -> Option<Box<dyn PluginInstance>> {
        (plugin_id == nova_generated::PLUGIN.id).then(|| {
            #[cfg(debug_assertions)]
            nova::alloc_check::init_from_env();
            Box::new(RackInstance::new(&context)) as Box<dyn PluginInstance>
        })
    }
}

/// Asks the host for main-thread callbacks while the rack lives.
fn start_idler(shared: &Arc<Shared>) -> Idler {
    let shared = Arc::downgrade(shared);
    Idler::start(IDLE, move || {
        shared.upgrade()?.request_callback();
        Some(IDLE)
    })
}

struct RackInstance {
    shared: Arc<Shared>,
    idler: Idler,
}

impl RackInstance {
    fn new(context: &PluginInstanceContext) -> Self {
        let shared = Arc::new(Shared::new(context));
        let idler = start_idler(&shared);
        Self { shared, idler }
    }
}

impl PluginInstance for RackInstance {
    // The hosted plugins are created and activated by the main-thread side.
    fn activation_needs_main_thread(&self) -> bool {
        true
    }

    fn initialize_processor(&mut self) -> PluginResult<Box<dyn InactiveProcessor>> {
        Ok(Box::new(InactiveRack(self.shared.clone())))
    }

    fn activate(
        &mut self,
        mut context: ActivateContext,
        _processor: Box<dyn InactiveProcessor>,
    ) -> PluginResult<ActivateResult> {
        let (graph, map, latency) = self
            .shared
            .with_main(|main, shared| {
                main.activate(
                    shared,
                    context.sample_rate,
                    context.min_frames_count,
                    context.max_frames_count,
                )
            })
            .ok_or(PluginError::Message("activate off the main thread".into()))?;
        let previous = self.shared.child_latency.swap(latency, Ordering::AcqRel);
        self.shared.active.store(true, Ordering::Release);
        let processor = RackProcessor::new(
            self.shared.clone(),
            graph,
            map,
            context.host_tail.take(),
            context.max_frames_count as usize,
        );
        let mut result = ActivateResult::new(Box::new(processor));
        // The adapter turns this into latency.changed while the host is activating us.
        result.notifications.latency_changed = previous != latency;
        Ok(result)
    }

    fn deactivate(
        &mut self,
        processor: Box<dyn nova::plugin_api::ActiveProcessor>,
    ) -> PluginResult<Box<dyn InactiveProcessor>> {
        self.shared.active.store(false, Ordering::Release);
        // Here, on the main thread: the child's processor goes with it, which deactivates
        // the child.
        drop(processor);
        self.shared.deactivated();
        self.initialize_processor()
    }

    fn destroy(&mut self) {
        self.idler.stop();
    }

    fn on_main_thread(&mut self) {
        self.shared.on_main_thread();
    }

    fn audio_ports(&self) -> Option<Arc<dyn PluginAudioPortsExtension>> {
        Some(Arc::new(StereoPorts))
    }

    fn params(&self) -> Arc<dyn PluginParamsQuery> {
        Arc::new(params::RackParams(self.shared.clone()))
    }

    fn state(&self) -> Option<Arc<dyn PluginStateExtension>> {
        Some(Arc::new(RackState(self.shared.clone())))
    }

    fn gui(&self) -> Option<Arc<dyn PluginGuiExtension>> {
        Some(Arc::new(gui::RackGui(self.shared.clone())))
    }

    fn latency(&self) -> Option<Arc<dyn PluginLatencyExtension>> {
        Some(Arc::new(RackLatency(self.shared.clone())))
    }

    fn tail(&self) -> Option<Arc<dyn PluginTailExtension>> {
        Some(Arc::new(RackTail(self.shared.clone())))
    }
}

struct StereoPorts;

impl PluginAudioPortsExtension for StereoPorts {
    fn audio_port_count(&self, _is_input: bool) -> u32 {
        1
    }

    fn audio_port_info(&self, index: u32, is_input: bool) -> Option<AudioPortInfo> {
        (index == 0).then(|| AudioPortInfo {
            id: 0,
            name: if is_input { "Input" } else { "Output" }.into(),
            flags: AudioPortFlags {
                is_main: true,
                ..AudioPortFlags::default()
            },
            channel_count: 2,
            port_type: AudioPortType::Stereo,
            in_place_pair: Some(0),
            default_active: true,
        })
    }
}

struct RackState(Arc<Shared>);

impl PluginStateExtension for RackState {
    fn save_state(&self) -> PluginResult<PreparedStateSave> {
        let bytes = self
            .0
            .save()
            .map_err(|error| PluginError::Message(error.into()))?;
        Ok(PreparedStateSave::new(State { bytes }))
    }

    fn restore_state(&self, state: State) -> PluginResult<()> {
        self.0
            .restore(state.bytes)
            .map_err(|error| PluginError::Message(error.into()))
    }
}

struct RackLatency(Arc<Shared>);

impl PluginLatencyExtension for RackLatency {
    fn latency_frames(&self) -> u32 {
        self.0.child_latency.load(Ordering::Acquire)
    }
}

/// The child's tail is the rack's.
struct RackTail(Arc<Shared>);

impl PluginTailExtension for RackTail {
    fn tail_frames(&self) -> u32 {
        self.0.tail.load(Ordering::Acquire)
    }
}

// CLAP, or the native VST3 or AU when `nova build` builds that.
nova::export_entry! {
    entry: &crate::ENTRY,
}
