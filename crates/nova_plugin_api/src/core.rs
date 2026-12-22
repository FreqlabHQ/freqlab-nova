use std::sync::Arc;

use crate::{
    ActiveProcessor, HostAudioPorts, HostGui, HostLifecycle, HostNotePorts, HostParams,
    HostRunLoop, HostState, HostTail, InactiveProcessor, PluginAudioPortsExtension,
    PluginConfigurableAudioPortsExtension, PluginGuiExtension, PluginLatencyExtension,
    PluginNotePortsExtension, PluginParamsQuery, PluginPosixFdSupportExtension,
    PluginRenderExtension, PluginResult, PluginStateExtension, PluginTailExtension,
    PluginTimerSupportExtension, ProcessorFault,
};
use nova_host_context::{HostContext, LoadedFormat};

/// What `activate` gets: the processing setup the backend negotiated with the host.
pub struct ActivateContext {
    /// In Hz.
    pub sample_rate: f64,
    /// The smallest block the host promises to send; 1 when it promises nothing.
    pub min_frames_count: u32,
    /// The largest block the host will send.
    pub max_frames_count: u32,
    /// Realtime, prefetch or offline rendering, when the format says so at activation
    /// (VST3 `setupProcessing`, AU `OfflineRender`). `None` where it arrives separately
    /// (CLAP's render extension, through [`crate::PluginRenderExtension`]).
    pub process_mode: Option<ProcessMode>,
    /// The sample type every port uses, when the format fixes it at activation (VST3
    /// `symbolicSampleSize`, AU stream formats). `None` where each block says (CLAP).
    pub sample_format: Option<SampleFormat>,
    /// For telling the host, from the audio thread, that the tail length changed; `None`
    /// when the host or format has no such call.
    pub host_tail: Option<Box<dyn HostTail>>,
}

impl std::fmt::Debug for ActivateContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActivateContext")
            .field("sample_rate", &self.sample_rate)
            .field("min_frames_count", &self.min_frames_count)
            .field("max_frames_count", &self.max_frames_count)
            .field("process_mode", &self.process_mode)
            .field("sample_format", &self.sample_format)
            .field("host_tail", &self.host_tail.is_some())
            .finish()
    }
}

/// How the host will run `process`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProcessMode {
    /// In time with the audio device.
    Realtime,
    /// Ahead of time, as fast as possible, but the result is played live (VST3
    /// `kPrefetch`).
    Prefetch,
    /// Faster or slower than realtime, for a bounce or export.
    Offline,
}

/// The sample type of a port's buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SampleFormat {
    /// 32-bit float (CLAP `data32`, VST3 `kSample32`).
    F32,
    /// 64-bit float (CLAP `data64`, VST3 `kSample64`).
    F64,
}

/// What `activate` returns.
pub struct ActivateResult {
    /// The processor the backend calls on the audio thread until `deactivate`.
    pub processor: Box<dyn ActiveProcessor>,
    /// What the backend must tell the host about this activation.
    pub notifications: ActivateNotifications,
}

impl std::fmt::Debug for ActivateResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActivateResult")
            .field("notifications", &self.notifications)
            .finish_non_exhaustive()
    }
}

impl ActivateResult {
    /// A processor with nothing to tell the host.
    pub fn new(processor: Box<dyn ActiveProcessor>) -> Self {
        Self {
            processor,
            notifications: ActivateNotifications::default(),
        }
    }
}

/// What changed with an activation that the host must hear of.
#[derive(Debug, Clone, Copy, Default)]
pub struct ActivateNotifications {
    /// The latency changed with this activation. Each backend tells the host where its
    /// format allows: CLAP `latency.changed` during the activate call, VST3
    /// `restartComponent(kLatencyChanged)` and the AU `Latency` property afterwards, on the
    /// main thread.
    pub latency_changed: bool,
}

/// Per-instance environment a backend passes to the plugin when it creates an instance.
///
/// Holds only proxies the plugin can keep safely, no format pointers. The proxies are
/// inert until [`PluginInstance::host_extensions_ready`].
#[derive(Clone)]
pub struct PluginInstanceContext {
    /// Parameter requests: a flush, a rescan, forgetting automation.
    pub host_params: Arc<dyn HostParams>,
    /// Marks the project dirty and reports the plugin's own preset loads.
    pub host_state: Arc<dyn HostState>,
    /// Tells the host the audio ports changed.
    pub host_audio_ports: Arc<dyn HostAudioPorts>,
    /// Tells the host the note ports changed, and says which dialects the host speaks.
    pub host_note_ports: Arc<dyn HostNotePorts>,
    /// Restart, process and main-thread callback requests; callable from any thread.
    pub host_lifecycle: Arc<dyn HostLifecycle>,
    /// The editor's requests to the host window (resize, show, context menus), and the
    /// track the plugin is on.
    pub host_gui: Arc<dyn HostGui>,
    /// Timers and file descriptors on the host's run loop (Linux).
    pub host_run_loop: Arc<dyn HostRunLoop>,
    /// Which host this is and what system it runs on, as far as it can be told.
    pub host_context: HostContext,
    /// The format the host loaded the plugin as.
    pub format: LoadedFormat,
    /// The backend's latch for a processor that panicked; the editor reads it.
    pub processor_fault: Arc<ProcessorFault>,
}

impl std::fmt::Debug for PluginInstanceContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginInstanceContext")
            .field("host_context", &self.host_context)
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

/// One plugin instance: its processor lifecycle and its capabilities.
///
/// Keep capability state out of the instance itself: `activate` and `deactivate` take
/// `&mut self`, while the host queries parameters, state and the editor concurrently. Give
/// each capability its own thread-safe store and return it as an `Arc<dyn ...>`.
///
/// The capability getters (`audio_ports` through `latency`) are each called once while the
/// backend initializes the instance, before the host can reach any of them, and are
/// `[non-realtime]`. What they return is frozen for the life of the instance; `None` means
/// the plugin doesn't have it, and the backend hides the format's equivalent.
///
/// A backend whose format splits one plugin into several host objects (VST3's processor
/// and controller) creates one instance and shares it: the capabilities are separate
/// `Arc`s so each object can hold the ones it answers for.
pub trait PluginInstance: Send + 'static {
    /// Initializes the processor lifecycle in its inactive state.
    ///
    /// The backend calls this once while initializing the instance, and again after
    /// `activate` fails, since `activate` consumes the inactive processor. Return a fresh
    /// inactive processor each time; it may receive `flush_params` until then.
    /// `[non-realtime]`
    ///
    /// # Errors
    ///
    /// When the processor can't be built. While the instance is being created the backend
    /// then destroys it and tells the host creation failed; after a failed activation it
    /// logs the error and the instance stays without a processor, so later activations
    /// fail.
    fn initialize_processor(&mut self) -> PluginResult<Box<dyn InactiveProcessor>>;

    /// Prepares to process (CLAP `activate`, VST3 `setActive(true)`, AU
    /// `AudioUnitInitialize`). On error the backend keeps no processor and calls
    /// `initialize_processor` again. `[non-realtime]`
    ///
    /// # Errors
    ///
    /// When the plugin can't run with this setup (a sample rate or block size it doesn't
    /// support, a resource it can't get). The backend logs it and fails the host's
    /// activation (CLAP `activate` returns false).
    fn activate(
        &mut self,
        context: ActivateContext,
        processor: Box<dyn InactiveProcessor>,
    ) -> PluginResult<ActivateResult>;

    /// Stops processing (CLAP `deactivate`, VST3 `setActive(false)`, AU
    /// `AudioUnitUninitialize`), and before destruction. `[non-realtime]`
    ///
    /// # Errors
    ///
    /// When `processor` isn't one this instance made, or its state can't be recovered.
    /// The backend logs it; the active processor is gone either way and the plugin counts
    /// as inactive.
    fn deactivate(
        &mut self,
        processor: Box<dyn ActiveProcessor>,
    ) -> PluginResult<Box<dyn InactiveProcessor>>;

    /// Whether [`activate`](Self::activate) and [`deactivate`](Self::deactivate) must run
    /// on the host's main thread: the plugin builds or tears down something only that
    /// thread may touch (a plugin that hosts other plugins, say). A backend whose format
    /// lets the host activate from another thread (an AU host may initialise a unit from
    /// any thread) reads this once, before the first activation, and moves both calls to
    /// the main thread when it is true; both are then `[main-thread]`. False by default.
    /// `[non-realtime & thread-safe]`
    fn activation_needs_main_thread(&self) -> bool {
        false
    }

    /// Called only when the host destroys the plugin, after processor teardown.
    /// The plugin is inactive, and the backend drops the instance as soon as this returns.
    ///
    /// Not interchangeable with [`Drop`], which also runs when initialization is rolled
    /// back or a panic unwinds, on whichever thread releases the owner. Put ordered
    /// teardown of a fully initialized instance here, especially work that waits for
    /// another thread or closes thread-affine resources; keep `Drop` as the unconditional
    /// fallback that releases owned resources. `[non-realtime]`
    fn destroy(&mut self) {}

    /// The main-thread callback asked for with `HostLifecycle::request_callback` (CLAP
    /// `on_main_thread`; the run loop elsewhere). `[main-thread]`
    fn on_main_thread(&mut self) {}

    /// Called once the backend has frozen the capabilities and the `Host*` proxies in
    /// [`PluginInstanceContext`] are live (they are inert while the instance is being
    /// constructed). Register host timers and fds here. `[main-thread]`
    fn host_extensions_ready(&mut self) {}

    /// The audio ports (buses).
    fn audio_ports(&self) -> Option<Arc<dyn PluginAudioPortsExtension>> {
        None
    }

    /// Port layouts the host asks for (CLAP configurable-audio-ports, VST3
    /// `setBusArrangements`, AU stream formats and channel layouts).
    fn configurable_audio_ports(&self) -> Option<Arc<dyn PluginConfigurableAudioPortsExtension>> {
        None
    }

    /// Note and MIDI ports (VST3 event buses).
    fn note_ports(&self) -> Option<Arc<dyn PluginNotePortsExtension>> {
        None
    }

    /// The parameter query surface. Plugins without parameters return one whose count is zero.
    fn params(&self) -> Arc<dyn PluginParamsQuery>;

    /// Saving and restoring the plugin's state.
    fn state(&self) -> Option<Arc<dyn PluginStateExtension>> {
        None
    }

    /// The editor.
    fn gui(&self) -> Option<Arc<dyn PluginGuiExtension>> {
        None
    }

    /// Realtime or offline rendering.
    fn render(&self) -> Option<Arc<dyn PluginRenderExtension>> {
        None
    }

    /// The host's automation mode (VST3 `IAutomationState`).
    fn automation_state(&self) -> Option<Arc<dyn crate::PluginAutomationStateExtension>> {
        None
    }

    /// Track changes (CLAP track-info, VST3 `IInfoListener`, AU `ContextName`).
    fn track_info(&self) -> Option<Arc<dyn crate::PluginTrackInfoExtension>> {
        None
    }

    /// Surround and ambisonic channel layouts of the ports.
    fn surround(&self) -> Option<Arc<dyn crate::PluginSurroundExtension>> {
        None
    }

    /// Key names (a drum map).
    fn note_name(&self) -> Option<Arc<dyn crate::PluginNoteNameExtension>> {
        None
    }

    /// Pages of parameters for hardware controllers.
    fn remote_controls(&self) -> Option<Arc<dyn crate::PluginRemoteControlsExtension>> {
        None
    }

    /// The host switching ports on and off (VST3 `activateBus`).
    fn audio_ports_activation(
        &self,
    ) -> Option<Arc<dyn crate::PluginAudioPortsActivationExtension>> {
        None
    }

    /// Named port configurations the host can pick from (VST3 bus sets, AU element
    /// counts).
    fn audio_ports_config(&self) -> Option<Arc<dyn crate::PluginAudioPortsConfigExtension>> {
        None
    }

    /// Which parameters the host has mapped or automated.
    fn param_indication(&self) -> Option<Arc<dyn crate::PluginParamIndicationExtension>> {
        None
    }

    /// Voice count, for hosts that modulate per voice.
    fn voice_info(&self) -> Option<Arc<dyn crate::PluginVoiceInfoExtension>> {
        None
    }

    /// Loading a preset the host picked.
    fn preset_load(&self) -> Option<Arc<dyn crate::PluginPresetLoadExtension>> {
        None
    }

    /// How long the output rings after the input stops.
    fn tail(&self) -> Option<Arc<dyn PluginTailExtension>> {
        None
    }

    /// Timers registered on the host's run loop (Linux).
    fn timer_support(&self) -> Option<Arc<dyn PluginTimerSupportExtension>> {
        None
    }

    /// File descriptors registered on the host's run loop (Linux).
    fn posix_fd_support(&self) -> Option<Arc<dyn PluginPosixFdSupportExtension>> {
        None
    }

    /// MIDI controllers mapped to parameters.
    fn midi_mapping(&self) -> Option<Arc<dyn crate::PluginMidiMappingExtension>> {
        None
    }

    /// Live MIDI learn.
    fn midi_learn(&self) -> Option<Arc<dyn crate::PluginMidiLearnExtension>> {
        None
    }

    /// The instrument's articulation key switches.
    fn keyswitches(&self) -> Option<Arc<dyn crate::PluginKeyswitchExtension>> {
        None
    }

    /// Told the audio device's workgroup, for plugins with render threads of their own
    /// (macOS and iOS).
    fn audio_workgroup(&self) -> Option<Arc<dyn crate::PluginAudioWorkgroupExtension>> {
        None
    }

    /// Items the plugin adds to the host's context menus.
    fn context_menu(&self) -> Option<Arc<dyn crate::PluginContextMenuExtension>> {
        None
    }

    /// The plugin's latency. Return one even for zero latency: some formats (notably AAX
    /// through clap-wrapper) read it during activation.
    fn latency(&self) -> Option<Arc<dyn PluginLatencyExtension>> {
        None
    }
}
