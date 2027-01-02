//! The entry, factory and instance for a Nova plugin, as every format backend drives them
//! (`nova_plugin_api`'s `PluginEntry`, `PluginFactory` and `PluginInstance`).

use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova_plugin_api::{
    ActivateContext, ActivateResult, ActiveProcessor, InactiveProcessor, LogConfig,
    PluginAudioPortsExtension, PluginConfigurableAudioPortsExtension, PluginDescriptor,
    PluginEntry, PluginFactory, PluginGuiExtension, PluginInstance, PluginInstanceContext,
    PluginLatencyExtension, PluginNotePortsExtension, PluginParamsQuery, PluginRenderExtension,
    PluginResult, PluginStateExtension, PluginTailExtension,
};

use crate::editor::UiSource;
use crate::info::PluginInfo;
use crate::plugin_dsp::Dsp;
use crate::processor::{InactiveNovaProcessor, NovaProcessor};
use crate::shared::{
    AudioPorts, LatencyExtension, NotePorts, ParamsExtension, PresetLoadExtension, RenderExtension,
    Shared, StateExtension, TailExtension,
};

/// Entry and factory. Built by [`crate::export_plugin!`] as a `static`.
pub struct NovaEntry<D: Dsp> {
    pub(crate) descriptors: &'static [PluginDescriptor],
    pub(crate) info: &'static PluginInfo,
    ui: UiSource,
    /// Linux: the editor helper program `nova build` embedded (empty otherwise).
    editor_helper: &'static [u8],
    log: LogConfig,
    /// Where the plugin's own library is rebuilt, for DSP hot reload.
    #[cfg(debug_assertions)]
    hot: Option<&'static crate::hot::HotConfig>,
    _dsp: PhantomData<fn() -> D>,
}

impl<D: Dsp> std::fmt::Debug for NovaEntry<D> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NovaEntry")
            .field("plugin", &self.info.id)
            .finish_non_exhaustive()
    }
}

impl<D: Dsp> NovaEntry<D> {
    /// Enables DSP hot reload (`export_plugin!` sets it).
    #[cfg(debug_assertions)]
    pub const fn hot_reload(mut self, config: &'static crate::hot::HotConfig) -> Self {
        self.hot = Some(config);
        self
    }

    /// The editor helper program embedded in this binary: on Linux the WebView runs in it;
    /// empty elsewhere.
    pub const fn editor_helper(mut self, program: &'static [u8]) -> Self {
        self.editor_helper = program;
        self
    }

    /// The entry for one plugin: its descriptors and plugin.toml info (both generated),
    /// where its editor comes from, and the directory a debug build's log file goes in
    /// (`None` in release builds, which log to the user's log folder).
    pub const fn new(
        descriptors: &'static [PluginDescriptor],
        info: &'static PluginInfo,
        ui: UiSource,
        dev_log_directory: Option<&'static str>,
    ) -> Self {
        Self {
            descriptors,
            info,
            ui,
            editor_helper: &[],
            log: LogConfig::new(info.name, dev_log_directory),
            #[cfg(debug_assertions)]
            hot: None,
            _dsp: PhantomData,
        }
    }
}

/// How long `clap_entry.deinit` waits for background threads. Long, because the
/// alternative (returning while one runs) lets the host unload running code.
pub(crate) const DEINIT_WORKER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// The host is about to unload the library: wait for background workers still running a
/// long `prepare_data` or `run_task` (their plugins are gone) and, in debug builds, for
/// the reload and recording watchers to return, so no code from this library runs after
/// it's unloaded. Every product's threads are counted together, so a bundle of plugins
/// waits the same way.
pub(crate) fn wait_for_workers_before_unload() {
    if !crate::data::LIVE_THREADS.wait(DEINIT_WORKER_TIMEOUT) {
        log::error!(
            "background threads still running {} s after the last plugin closed; the host may crash if it unloads the library now",
            DEINIT_WORKER_TIMEOUT.as_secs()
        );
    }
}

impl<D: Dsp> PluginEntry for NovaEntry<D> {
    fn log_config(&'static self) -> Option<&'static LogConfig> {
        Some(&self.log)
    }

    fn deinit(&self) {
        wait_for_workers_before_unload();
    }

    fn plugin_factory(&self) -> Option<&dyn PluginFactory> {
        Some(self)
    }

    fn presets(&self) -> &'static [nova_plugin_api::PresetDescriptor] {
        self.info.preset_descriptors
    }

    fn editor_size(&self, plugin_id: &str) -> Option<nova_plugin_api::GuiSize> {
        (plugin_id == self.info.id)
            .then(|| self.info.editor_size())
            .flatten()
    }

    fn user_presets(&self) -> Option<nova_plugin_api::UserPresetLocation> {
        let dir = crate::user_presets::dir(self.info)?;
        // Only an existing folder: preset discovery requires declared locations to exist
        // (clap-validator fails otherwise), and scanning shouldn't create folders. Saving
        // the first user preset creates it, and the host sees it on its next index.
        if !dir.is_dir() {
            return None;
        }
        Some(nova_plugin_api::UserPresetLocation {
            plugin_id: self.info.id.to_string(),
            name: "User Presets".to_string(),
            path: dir.display().to_string(),
            extension: crate::user_presets::EXTENSION.to_string(),
        })
    }

    fn preset_file(&self, path: &str) -> Option<nova_plugin_api::PresetFileInfo> {
        let file = crate::user_presets::header(self.info, std::path::Path::new(path)).ok()?;
        Some(nova_plugin_api::PresetFileInfo {
            name: file.name,
            category: file.category,
            description: String::new(),
        })
    }
}

impl<D: Dsp> PluginFactory for NovaEntry<D> {
    fn plugin_count(&self) -> u32 {
        self.descriptors.len() as u32
    }

    fn plugin_descriptor(&self, index: u32) -> Option<PluginDescriptor> {
        self.descriptors.get(index as usize).copied()
    }

    fn create_plugin(
        &self,
        plugin_id: &str,
        context: PluginInstanceContext,
    ) -> Option<Box<dyn PluginInstance>> {
        let descriptor = *self.descriptors.iter().find(|d| d.id == plugin_id)?;
        log::debug!("creating {} ({})", descriptor.name, descriptor.id);
        // Debug builds: NOVA_ALLOC_CHECK=report logs audio-thread allocations instead of
        // aborting, so a debug build can be tried in a DAW.
        #[cfg(debug_assertions)]
        nova_alloc_check::init_from_env();
        let instance =
            NovaInstance::<D>::new(self.info, descriptor, context, self.ui, self.editor_helper);
        #[cfg(debug_assertions)]
        if let Some(config) = self.hot {
            crate::hot::register::<D::Sample>(&instance.shared, config);
        }
        Some(Box::new(instance))
    }
}

pub(crate) struct NovaInstance<D: Dsp> {
    shared: Arc<Shared>,
    params: Arc<ParamsExtension>,
    state: Arc<StateExtension>,
    latency: Arc<LatencyExtension>,
    tail: Arc<TailExtension>,
    render: Arc<RenderExtension>,
    ports: Arc<AudioPorts>,
    note_ports: Option<Arc<NotePorts>>,
    host_note_ports: Arc<dyn nova_plugin_api::HostNotePorts>,
    /// None without an editor (`[ui] option = "none"`): the host shows its generic one.
    gui: Option<Arc<dyn PluginGuiExtension>>,
    /// A restart was asked for to apply a requested bus set.
    bus_config_restart_asked: bool,
    /// Linux: the host drives Nova's run loop through this instance.
    #[cfg(target_os = "linux")]
    run_loop: Arc<crate::run_loop_driver::RunLoopDriver>,
    _dsp: PhantomData<fn() -> D>,
}

impl<D: Dsp> NovaInstance<D> {
    fn new(
        info: &'static PluginInfo,
        descriptor: PluginDescriptor,
        context: PluginInstanceContext,
        ui: UiSource,
        editor_helper: &'static [u8],
    ) -> Self {
        let shared = Shared::new(
            info,
            crate::shared::HostHandles {
                params: context.host_params.clone(),
                state: context.host_state.clone(),
                lifecycle: context.host_lifecycle.clone(),
                gui: Some(context.host_gui.clone()),
                audio_ports: Some(context.host_audio_ports.clone()),
                note_ports: Some(context.host_note_ports.clone()),
                #[cfg(any(feature = "editor", feature = "native-editor"))]
                fault: context.processor_fault.clone(),
            },
            crate::shared::PluginConstants::of::<D>(context.format.into()),
        );
        let main = D::main_thread();
        // A learn the audio thread completes is saved and announced on the main thread.
        if main.is_some() || shared.info.midi_learn {
            // The worker asks the host for main-thread callbacks (about 20 a second) from
            // now on, active or not.
            shared
                .main_thread
                .idle_wanted
                .store(true, Ordering::Relaxed);
            shared.pipeline.worker.note_task();
            shared.start_worker();
        }
        *shared.main_thread.plugin.lock() = main;
        Self {
            bus_config_restart_asked: false,
            params: Arc::new(ParamsExtension(shared.clone())),
            state: Arc::new(StateExtension {
                shared: shared.clone(),
            }),
            latency: Arc::new(LatencyExtension(shared.clone())),
            tail: Arc::new(TailExtension(shared.clone())),
            render: Arc::new(RenderExtension(shared.clone())),
            ports: {
                let ports = AudioPorts(shared.clone());
                // Buses the default bus set leaves out have no port and start inactive.
                if let Some(config) = info.bus_config(0) {
                    ports.reset_activation(config);
                }
                Arc::new(ports)
            },
            note_ports: (info.midi_input || info.midi_output).then(|| Arc::new(NotePorts(info))),
            host_note_ports: context.host_note_ports.clone(),
            #[cfg(target_os = "linux")]
            run_loop: Arc::new(crate::run_loop_driver::RunLoopDriver::new(
                context.host_run_loop.clone(),
                context.host_lifecycle.clone(),
            )),
            gui: crate::gui::create::<D>(shared.clone(), descriptor, &context, ui, editor_helper),
            shared,
            _dsp: PhantomData,
        }
    }

    /// `[main-thread]` Applies `MainContext::request_bus_config`: while inactive, selects
    /// the set and asks the host to re-read the ports; while active, asks for a restart
    /// (once) and waits for `deactivate`.
    fn apply_bus_config_request(&mut self) {
        use nova_plugin_api::{AudioPortsRescanFlags, PluginAudioPortsConfigExtension};
        const RESCAN_LIST: AudioPortsRescanFlags = AudioPortsRescanFlags::LIST;
        let request = self.shared.ports.bus_config_request.load(Ordering::Acquire);
        let Some(index) = request.checked_sub(1) else {
            return;
        };
        if index == self.shared.ports.bus_config.load(Ordering::Acquire) {
            self.shared
                .ports
                .bus_config_request
                .store(0, Ordering::Release);
            return;
        }
        if self.shared.active.sample_rate.load(Ordering::Acquire) != 0 {
            if !self.bus_config_restart_asked {
                self.bus_config_restart_asked = true;
                self.shared.host.lifecycle.request_restart();
            }
            return;
        }
        // Without a host that can take a new port list (an initialized AU, a standalone),
        // the request waits: the ports must not change under a host that won't follow.
        let Some(host) = self.shared.host.audio_ports.as_ref() else {
            return;
        };
        if !host.is_rescan_flag_supported(RESCAN_LIST) {
            return;
        }
        self.shared
            .ports
            .bus_config_request
            .store(0, Ordering::Release);
        self.bus_config_restart_asked = false;
        if self.ports.select(index) {
            host.rescan(RESCAN_LIST);
        }
    }
}

impl<D: Dsp> PluginInstance for NovaInstance<D> {
    fn activation_needs_main_thread(&self) -> bool {
        D::ACTIVATE_ON_MAIN_THREAD
    }

    #[cfg(target_os = "linux")]
    fn host_extensions_ready(&mut self) {
        self.run_loop.attach();
    }

    #[cfg(target_os = "linux")]
    fn destroy(&mut self) {
        self.run_loop.detach();
    }

    #[cfg(target_os = "linux")]
    fn timer_support(&self) -> Option<Arc<dyn nova_plugin_api::PluginTimerSupportExtension>> {
        Some(self.run_loop.clone())
    }

    #[cfg(target_os = "linux")]
    fn posix_fd_support(&self) -> Option<Arc<dyn nova_plugin_api::PluginPosixFdSupportExtension>> {
        Some(self.run_loop.clone())
    }

    fn on_main_thread(&mut self) {
        // Linux: run-loop work that came in without the host's fd or timer.
        #[cfg(target_os = "linux")]
        self.run_loop.dispatch();
        self.shared
            .main_thread
            .callback_pending
            .store(false, Ordering::Release);
        if self.shared.pipeline.worker.tasks_used() {
            // The DSP queued its first task (the audio thread can't start or wake a
            // thread): start the worker, or wake it from an idle sleep.
            self.shared.start_worker();
            self.shared.pipeline.worker.wake();
        }
        self.shared.host.send_transport_requests();
        self.shared.run_main_thread();
        // After the main-thread side, which may have asked for it.
        if self.shared.host_info_stale.load(Ordering::Acquire) {
            self.shared.refresh_host_info();
        }
        self.shared.apply_ci_property_set();
        self.shared.save_midi_map_changes();
        self.apply_bus_config_request();
        self.shared.host.flush_dirty();
    }

    fn initialize_processor(&mut self) -> PluginResult<Box<dyn InactiveProcessor>> {
        Ok(Box::new(InactiveNovaProcessor(self.shared.clone())))
    }

    fn activate(
        &mut self,
        context: ActivateContext,
        _processor: Box<dyn InactiveProcessor>,
    ) -> PluginResult<ActivateResult> {
        let previous_latency = self.shared.active.latency.load(Ordering::Acquire);
        self.shared
            .host
            .min_block
            .store(context.min_frames_count, Ordering::Release);
        // Main thread: whether `Block::send_ump` packets can go out as MIDI 2.0. Asked only
        // with a note output: CLAP hosts (and clap-validator) refuse note-port queries
        // from a plugin without note ports.
        let midi2 = self.shared.info.midi_output
            && self
                .host_note_ports
                .supported_dialects()
                .contains(nova_plugin_api::NoteDialects::MIDI2);
        self.shared.host.midi2.store(midi2, Ordering::Release);
        if let Some(support) = D::MIDI_CI {
            // Set up once (the MUID and profile states last for the instance); reports
            // go out as MIDI 2.0 when the host took it at the first activation.
            let ci = self.shared.midi.ci.get_or_init(|| {
                let protocol = if midi2 {
                    crate::midi::state::Protocol::Midi2
                } else {
                    crate::midi::state::Protocol::Midi1
                };
                crate::midi_ci::CiShared::new(*support.config(), protocol, support.hooks)
            });
            log::debug!("MIDI-CI responder MUID {:#09x}", ci.muid().value());
            ci.announce_profiles();
            // Replies within the worker's poll.
            self.shared.pipeline.worker.note_task();
        }
        let processor: Box<dyn ActiveProcessor> = Box::new(NovaProcessor::<D>::new(
            self.shared.clone(),
            context.sample_rate,
            context.max_frames_count,
            context.host_tail,
        ));
        // The new processor received freshly prepared data in `new`; later changes go
        // through the hand-off, and start the worker when they come.
        self.shared.pipeline.handoff.clear_pending();
        if self.shared.pipeline.worker.tasks_used() {
            self.shared.start_worker();
        }
        #[cfg(debug_assertions)]
        crate::recorder::start(&self.shared);
        self.shared
            .active
            .sample_rate
            .store(context.sample_rate.to_bits(), Ordering::Release);
        let latency = self.shared.active.latency.load(Ordering::Acquire);
        log::debug!(
            "activated {}: sample_rate={}, max_block={}, latency={latency}",
            self.shared.info.id,
            context.sample_rate,
            context.max_frames_count
        );
        let mut result = ActivateResult::new(processor);
        result.notifications.latency_changed = latency != previous_latency;
        Ok(result)
    }

    fn deactivate(
        &mut self,
        processor: Box<dyn ActiveProcessor>,
    ) -> PluginResult<Box<dyn InactiveProcessor>> {
        self.shared.active.sample_rate.store(0, Ordering::Release);
        // Dropping the processor (and its data) here, on the main thread.
        drop(processor);
        self.shared.pipeline.handoff.collect();
        self.shared.pipeline.handoff.clear_pending();
        // Task results belong to the old activation too.
        self.shared.pipeline.task_results.clear();
        self.shared.pipeline.task_backlog.lock().clear();
        self.shared.pipeline.task_retired.clear();
        // A bus set asked for while active: inactive now, so the ports may change.
        self.apply_bus_config_request();
        self.initialize_processor()
    }

    fn audio_ports(&self) -> Option<Arc<dyn PluginAudioPortsExtension>> {
        Some(self.ports.clone())
    }

    fn configurable_audio_ports(&self) -> Option<Arc<dyn PluginConfigurableAudioPortsExtension>> {
        Some(self.ports.clone())
    }

    fn surround(&self) -> Option<Arc<dyn nova_plugin_api::PluginSurroundExtension>> {
        let info = self.shared.info;
        let beyond_stereo = info
            .io_configs
            .iter()
            .flat_map(|config| config.input.into_iter().chain([config.output]))
            .chain(info.buses.iter().map(|bus| bus.layout))
            .any(|layout| {
                matches!(
                    layout.kind,
                    crate::LayoutKind::Surround(_) | crate::LayoutKind::Ambisonic(_)
                )
            });
        beyond_stereo
            .then(|| self.ports.clone() as Arc<dyn nova_plugin_api::PluginSurroundExtension>)
    }

    fn note_ports(&self) -> Option<Arc<dyn PluginNotePortsExtension>> {
        self.note_ports
            .clone()
            .map(|ports| ports as Arc<dyn PluginNotePortsExtension>)
    }

    fn params(&self) -> Arc<dyn PluginParamsQuery> {
        self.params.clone()
    }

    fn state(&self) -> Option<Arc<dyn PluginStateExtension>> {
        Some(self.state.clone())
    }

    fn gui(&self) -> Option<Arc<dyn PluginGuiExtension>> {
        self.gui.clone()
    }

    fn automation_state(&self) -> Option<Arc<dyn nova_plugin_api::PluginAutomationStateExtension>> {
        // Always: only wrappers whose format has an automation mode (VST3) ask.
        Some(Arc::new(crate::shared::HostAutomationExtension(
            self.shared.clone(),
        )))
    }

    fn track_info(&self) -> Option<Arc<dyn nova_plugin_api::PluginTrackInfoExtension>> {
        Some(Arc::new(crate::shared::TrackInfoExtension(
            self.shared.clone(),
        )))
    }

    fn remote_controls(&self) -> Option<Arc<dyn nova_plugin_api::PluginRemoteControlsExtension>> {
        let follows_state = self.shared.constants.remote_pages.is_some();
        (follows_state || !self.shared.info.remote_pages.is_empty()).then(|| {
            Arc::new(crate::shared::RemoteControlsExtension(self.shared.clone()))
                as Arc<dyn nova_plugin_api::PluginRemoteControlsExtension>
        })
    }

    fn midi_mapping(&self) -> Option<Arc<dyn nova_plugin_api::PluginMidiMappingExtension>> {
        self.shared.midi.map.is_enabled().then(|| {
            Arc::new(crate::shared::MidiMappingExtension(self.shared.clone()))
                as Arc<dyn nova_plugin_api::PluginMidiMappingExtension>
        })
    }

    fn midi_learn(&self) -> Option<Arc<dyn nova_plugin_api::PluginMidiLearnExtension>> {
        self.shared.info.midi_learn.then(|| {
            Arc::new(crate::shared::MidiLearnExtension(self.shared.clone()))
                as Arc<dyn nova_plugin_api::PluginMidiLearnExtension>
        })
    }

    fn context_menu(&self) -> Option<Arc<dyn nova_plugin_api::PluginContextMenuExtension>> {
        // A plugin's main-thread side may add items; MIDI learn adds its own.
        (self.shared.info.midi_learn || self.shared.main_thread.plugin.lock().is_some()).then(
            || {
                Arc::new(crate::shared::ContextMenuExtension(self.shared.clone()))
                    as Arc<dyn nova_plugin_api::PluginContextMenuExtension>
            },
        )
    }

    fn audio_workgroup(&self) -> Option<Arc<dyn nova_plugin_api::PluginAudioWorkgroupExtension>> {
        Some(Arc::new(crate::shared::AudioWorkgroupExtension(
            self.shared.clone(),
        )))
    }

    fn keyswitches(&self) -> Option<Arc<dyn nova_plugin_api::PluginKeyswitchExtension>> {
        (!self.shared.info.keyswitches.is_empty()).then(|| {
            Arc::new(crate::shared::KeyswitchExtension(self.shared.info))
                as Arc<dyn nova_plugin_api::PluginKeyswitchExtension>
        })
    }

    fn note_name(&self) -> Option<Arc<dyn nova_plugin_api::PluginNoteNameExtension>> {
        let follows_state = self.shared.constants.note_names.is_some();
        (follows_state || !self.shared.info.note_names.is_empty()).then(|| {
            Arc::new(crate::shared::NoteNameExtension(self.shared.clone()))
                as Arc<dyn nova_plugin_api::PluginNoteNameExtension>
        })
    }

    fn param_indication(&self) -> Option<Arc<dyn nova_plugin_api::PluginParamIndicationExtension>> {
        (!self.shared.info.params.is_empty()).then(|| {
            Arc::new(crate::shared::ParamIndicationExtension(self.shared.clone()))
                as Arc<dyn nova_plugin_api::PluginParamIndicationExtension>
        })
    }

    fn audio_ports_config(
        &self,
    ) -> Option<Arc<dyn nova_plugin_api::PluginAudioPortsConfigExtension>> {
        // Offered only when plugin.toml lists `[audio] bus_configs` to choose from.
        (self.shared.info.bus_config_count() > 1).then(|| {
            self.ports.clone() as Arc<dyn nova_plugin_api::PluginAudioPortsConfigExtension>
        })
    }

    fn audio_ports_activation(
        &self,
    ) -> Option<Arc<dyn nova_plugin_api::PluginAudioPortsActivationExtension>> {
        let info = self.shared.info;
        (info.aux_buses(crate::BusDirection::Input).count()
            + info.aux_buses(crate::BusDirection::Output).count()
            > 0)
        .then(|| {
            Arc::new(crate::shared::AudioPortsActivation(self.shared.clone()))
                as Arc<dyn nova_plugin_api::PluginAudioPortsActivationExtension>
        })
    }

    fn voice_info(&self) -> Option<Arc<dyn nova_plugin_api::PluginVoiceInfoExtension>> {
        (self.shared.info.voices > 0).then(|| {
            Arc::new(crate::shared::VoiceInfoExtension(self.shared.clone()))
                as Arc<dyn nova_plugin_api::PluginVoiceInfoExtension>
        })
    }

    fn preset_load(&self) -> Option<Arc<dyn nova_plugin_api::PluginPresetLoadExtension>> {
        // Always: every plugin can load user preset files, factory presets or not.
        Some(Arc::new(PresetLoadExtension(self.shared.clone()))
            as Arc<dyn nova_plugin_api::PluginPresetLoadExtension>)
    }

    fn render(&self) -> Option<Arc<dyn PluginRenderExtension>> {
        Some(self.render.clone())
    }

    fn tail(&self) -> Option<Arc<dyn PluginTailExtension>> {
        Some(self.tail.clone())
    }

    fn latency(&self) -> Option<Arc<dyn PluginLatencyExtension>> {
        Some(self.latency.clone())
    }
}
