//! State shared by the host-facing extensions, the processor and the editor, and the
//! extensions themselves.

use std::sync::Arc;
#[cfg(debug_assertions)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

use nova_params::{ParamStore, format_value, parse_text};
use nova_signal::{SignalSources, SignalTap};
use parking_lot::Mutex;

use crate::data::{DataMap, WorkerNext};
use crate::info::PluginInfo;

mod activation;
mod constants;
mod controls;
mod dirty;
mod editor_link;
mod extensions;
mod gestures;
mod host_services;
mod main_side;
mod midi_link;
mod params;
mod persistence;
mod pipeline;
mod port_selection;
pub(crate) mod sysex_queue;
#[cfg(test)]
mod tests;

use activation::Activation;
pub(crate) use constants::PluginConstants;
use editor_link::EditorLink;
pub(crate) use host_services::HostHandles;
use host_services::HostServices;
use main_side::MainSide;
use midi_link::MidiLink;
pub(crate) use pipeline::DataPipeline;
use port_selection::PortSelection;

#[cfg(feature = "editor")]
pub(crate) use controls::ControlRect;
pub(crate) use extensions::{
    AudioPorts, AudioPortsActivation, AudioWorkgroupExtension, ContextMenuExtension,
    HostAutomationExtension, KeyswitchExtension, LatencyExtension, MidiLearnExtension,
    MidiMappingExtension, NoteNameExtension, NotePorts, ParamIndicationExtension,
    PresetLoadExtension, RemoteControlsExtension, RenderExtension, TailExtension,
    TrackInfoExtension, VoiceInfoExtension,
};
pub(crate) use gestures::GestureQueue;
pub(crate) use params::{ParamsExtension, apply_host_param};
#[cfg(any(feature = "editor", feature = "native-editor"))]
pub(crate) use persistence::NOVA_EDITOR_KEY;
#[cfg(any(feature = "editor", test))]
pub(crate) use persistence::Restore;
pub(crate) use persistence::StateExtension;
#[cfg(feature = "editor")]
pub(crate) use persistence::set_nova_editor_setting;

/// How long the worker waits for a main-thread callback it asked for before asking again
/// (a host may drop a request).
const CALLBACK_RETRY: std::time::Duration = std::time::Duration::from_secs(1);

/// One plugin instance's state, grouped by who it connects.
pub(crate) struct Shared {
    pub(crate) info: &'static PluginInfo,
    pub(crate) constants: PluginConstants,
    pub(crate) params: ParamStore,
    pub(crate) gestures: GestureQueue,
    /// Whole-state loads (session state, presets) write the parameter store inside it, so
    /// the processor never takes half old, half new values and can tell the DSP a state
    /// was loaded. Single parameter edits don't go through it.
    pub(crate) state_generation: nova_sync::SeqCounter,
    /// Display names set at runtime (`nova.param.rename`), shown to the host instead of
    /// plugin.toml's, by parameter index. For mode-dependent controls.
    pub(crate) name_overrides: Mutex<Vec<Option<String>>>,
    /// The names `Dsp::param_name` gave at the last refresh, by parameter index: what the
    /// host was last told (see `refresh_host_info`).
    pub(crate) param_names: Mutex<Vec<Option<String>>>,
    /// The note names (`Dsp::note_names`, or plugin.toml's) the host was last told.
    pub(crate) note_names: Mutex<Vec<nova_plugin_api::CurrentNoteName>>,
    /// The controller pages (`Dsp::remote_pages`, or plugin.toml's) the host was last told.
    pub(crate) remote_pages: Mutex<Vec<nova_plugin_api::CurrentRemoteControlsPage>>,
    /// The editor set a parameter, or the main-thread side asked, since the names and
    /// pages were last refreshed: refresh them at the next main-thread callback.
    pub(crate) host_info_stale: std::sync::atomic::AtomicBool,
    pub(crate) sources: Arc<SignalSources>,
    pub(crate) input_tap: Arc<SignalTap>,
    pub(crate) output_tap: Arc<SignalTap>,
    pub(crate) host: HostServices,
    pub(crate) editor: EditorLink,
    pub(crate) pipeline: DataPipeline,
    pub(crate) ports: PortSelection,
    pub(crate) active: Activation,
    pub(crate) midi: MidiLink,
    pub(crate) main_thread: MainSide,
    /// Debug builds: the `nova record` watcher is running.
    #[cfg(debug_assertions)]
    pub(crate) recorder_started: AtomicBool,
    /// For the worker, which must not keep the plugin alive.
    weak_self: std::sync::Weak<Shared>,
}

impl Shared {
    /// `[any-thread]` A parameter's text at `plain`: the plugin's own for `custom_text`
    /// parameters (when it gives one), else Nova's.
    pub(crate) fn format_param(&self, index: usize, plain: f64) -> String {
        let spec = &self.info.params[index];
        if spec.custom_text
            && let Some(text) =
                self.with_param_state(|state| (self.constants.text)(index, plain, state))
        {
            return text;
        }
        format_value(spec, plain)
    }

    /// `[any-thread]` Runs `f` over the current parameter values and plugin data. Holds
    /// the data's lock meanwhile: not from inside another borrow of the data.
    pub(crate) fn with_param_state<R>(&self, f: impl FnOnce(&crate::ParamState<'_>) -> R) -> R {
        let data = self.pipeline.data.lock();
        f(&crate::ParamState::new(&self.params, &data))
    }

    /// `[any-thread]` Sets a parameter from the editor (web or native), inside the
    /// editor's gesture, and tells the host. The editor isn't sent its own edit back: the
    /// change flag is cleared. Returns the value applied (clamped and snapped).
    #[cfg(any(feature = "editor", feature = "native-editor"))]
    pub(crate) fn set_param_from_editor(&self, index: usize, plain: f64) -> f64 {
        let spec = &self.info.params[index];
        let applied = self.params.set_at(index, plain);
        self.params.clear_dirty(index);
        self.gestures.value(spec.id, spec.to_host(applied));
        // A name may follow this parameter (`Dsp::param_name`): ask again on the main thread.
        if !self.host_info_stale.swap(true, Ordering::AcqRel) {
            self.host.lifecycle.request_callback();
        }
        applied
    }

    /// `[any-thread]` A message from the editor to [`Dsp::message`](crate::Dsp::message),
    /// with a process call asked for so it arrives while the host is stopped too. False
    /// when the queue is full. A native editor's own threads and the main thread may send
    /// at once: each waits its turn.
    #[cfg(any(feature = "editor", feature = "native-editor"))]
    pub(crate) fn send_to_dsp_from_editor(&self, message: crate::Message) -> bool {
        if !self.editor.to_dsp.push_waiting(message) {
            return false;
        }
        self.host.lifecycle.request_process();
        true
    }

    /// `[any-thread]` Typed text to a plain value (clamped and snapped): the plugin's
    /// parser for `custom_text` parameters, then Nova's.
    pub(crate) fn parse_param(&self, index: usize, text: &str) -> Option<f64> {
        let spec = &self.info.params[index];
        if spec.custom_text
            && let Some(plain) = self
                .with_param_state(|state| (self.constants.parse)(index, text, state))
                .filter(|value| value.is_finite())
        {
            return Some(spec.clamp(plain));
        }
        parse_text(spec, text)
    }

    pub(crate) fn new(
        info: &'static PluginInfo,
        host: HostHandles,
        constants: PluginConstants,
    ) -> Arc<Self> {
        let input_tap = Arc::new(SignalTap::lazy());
        let output_tap = Arc::new(SignalTap::lazy());
        let sources = Arc::new(SignalSources::new(vec![
            ("input".to_string(), input_tap.clone()),
            ("output".to_string(), output_tap.clone()),
        ]));
        let (host, host_params) = HostServices::new(host, info.params.len());
        let shared = Arc::new_cyclic(|weak_self| Self {
            info,
            constants,
            params: ParamStore::new(info.params),
            gestures: GestureQueue::new(
                host_params,
                &info.params.iter().map(|spec| spec.id).collect::<Vec<_>>(),
            ),
            state_generation: nova_sync::SeqCounter::new(),
            name_overrides: Mutex::new(vec![None; info.params.len()]),
            param_names: Mutex::new(Vec::new()),
            note_names: Mutex::new(Vec::new()),
            remote_pages: Mutex::new(Vec::new()),
            host_info_stale: std::sync::atomic::AtomicBool::new(false),
            sources,
            input_tap,
            output_tap,
            host,
            editor: EditorLink::new(info),
            pipeline: DataPipeline::new(),
            ports: PortSelection::new(),
            active: Activation::new(info.voices),
            midi: MidiLink::new(info),
            main_thread: MainSide::new(),
            #[cfg(debug_assertions)]
            recorder_started: AtomicBool::new(false),
            weak_self: weak_self.clone(),
        });
        // The first names and pages, before any host asks for them.
        *shared.param_names.lock() = shared.computed_param_names();
        *shared.note_names.lock() = shared.computed_note_names();
        *shared.remote_pages.lock() = shared.computed_remote_pages();
        shared
    }

    /// A plugin with no hooks, for tests.
    #[cfg(test)]
    pub(crate) fn bare(
        info: &'static PluginInfo,
        params: Arc<dyn nova_plugin_api::HostParams>,
        state: Arc<dyn nova_plugin_api::HostState>,
        lifecycle: Arc<dyn nova_plugin_api::HostLifecycle>,
    ) -> Arc<Self> {
        let host = HostHandles {
            params,
            state,
            lifecycle,
            gui: None,
            audio_ports: None,
            note_ports: None,
            #[cfg(any(feature = "editor", feature = "native-editor"))]
            fault: Arc::default(),
        };
        Self::new(info, host, PluginConstants::inert())
    }

    /// `[main-thread]` Runs the main-thread side: the DSP's messages to it, then `idle`.
    pub(crate) fn run_main_thread(&self) {
        let Some(mut guard) = self.main_thread.plugin.try_lock() else {
            return;
        };
        let Some(main) = guard.as_mut() else {
            return;
        };
        self.with_main_context(|context| {
            while let Some(message) = self.main_thread.from_dsp.pop() {
                main.message(message, context);
            }
            main.idle(context);
        });
    }

    /// `[main-thread]` A call from the editor to `MainThread::call`.
    #[cfg(any(feature = "editor", feature = "native-editor"))]
    pub(crate) fn call_main(
        &self,
        name: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let Some(mut guard) = self.main_thread.plugin.try_lock() else {
            return Err(
                "the plugin's main-thread side is busy: a call from inside its own callback?"
                    .into(),
            );
        };
        let Some(main) = guard.as_mut() else {
            return Err("the plugin has no main-thread side (Dsp::main_thread)".into());
        };
        self.with_main_context(|context| main.call(name, args, context))
    }

    /// `[main-thread]` Runs `f` with a [`MainContext`](crate::MainContext) over this plugin.
    pub(crate) fn with_main_context<R>(
        &self,
        f: impl FnOnce(&mut crate::MainContext<'_>) -> R,
    ) -> R {
        let wake = || self.host.lifecycle.request_process();
        let request_aux_active = |is_input: bool, bus: usize, active: bool| {
            let (Some(ports), Some(port)) = (&self.host.audio_ports, self.aux_port(is_input, bus))
            else {
                return false;
            };
            ports.request_bus_active(is_input, port, active)
        };
        let mut context = crate::MainContext {
            to_dsp: &self.editor.to_dsp,
            to_editor: &self.editor.from_main,
            params: &self.params,
            param_count: self.info.params.len(),
            sample_rate: self.active.sample_rate(),
            load: &self.active.load,
            plugin_format: self.constants.plugin_format,
            wake: &wake,
            host_automation: self.host.automation(),
            bus_config_request: &self.ports.bus_config_request,
            bus_config: self.ports.bus_config.load(Ordering::Acquire),
            bus_config_count: self.info.bus_config_count(),
            request_aux_active: &request_aux_active,
            host_state: &*self.host.state,
            track: self.host.track.lock().clone(),
            midi_map: &self.midi.map,
            midi_learn: self.info.midi_learn,
            host_info_stale: &self.host_info_stale,
            events: &self.editor.main_events,
            data: &self.pipeline.data,
            pending_data: &self.main_thread.pending_data,
        };
        let result = f(&mut context);
        // Data the callback set, once it no longer holds the context.
        if let Some(data) = self.main_thread.pending_data.lock().take() {
            self.set_data(data, true);
            self.host.mark_dirty();
        }
        result
    }

    /// The audio port of extra bus `bus` of one direction, when the selected bus set gives
    /// it one: the main port, if any, is port 0.
    pub(crate) fn aux_port(&self, is_input: bool, bus: usize) -> Option<u32> {
        let info = self.info;
        let config = info
            .bus_config(self.ports.bus_config.load(Ordering::Acquire) as usize)
            .or_else(|| info.bus_config(0))?;
        let (main, ports) = if is_input {
            (info.has_main_input(), config.inputs)
        } else {
            (info.has_main_output(), config.outputs)
        };
        let bus = u32::try_from(bus).ok().filter(|&bus| bus < ports)?;
        Some(bus + u32::from(main))
    }

    /// `{ index, names }`: the selected `[audio] bus_configs` entry and every entry's name
    /// (none without `[audio] bus_configs`), as editors show them.
    #[cfg(any(feature = "editor", feature = "native-editor"))]
    pub(crate) fn bus_config_json(&self) -> serde_json::Value {
        let names: Vec<&str> = self.info.bus_configs.iter().map(|set| set.name).collect();
        serde_json::json!({
            "index": self.ports.bus_config.load(Ordering::Acquire),
            "names": names,
        })
    }

    /// `[main-thread]` An editor asks for bus set `index`, as
    /// `MainContext::request_bus_config` does: false when it is out of range. Applied in
    /// the next main-thread callback.
    #[cfg(any(feature = "editor", feature = "native-editor"))]
    pub(crate) fn request_bus_config(&self, index: usize) -> bool {
        let asked = self.with_main_context(|context| context.request_bus_config(index));
        if asked {
            self.host.lifecycle.request_callback();
        }
        asked
    }

    /// `[main-thread]` Starts the background worker if it isn't running: it prepares
    /// plugin data and runs tasks the DSP queues. It holds only a weak reference, and
    /// stops when the plugin is gone.
    pub(crate) fn start_worker(&self) {
        let weak = self.weak_self.clone();
        let mut callback_asked = std::time::Instant::now();
        self.pipeline.worker.start(self.info.name, move |job| {
            let Some(shared) = weak.upgrade() else {
                return WorkerNext::Stop;
            };
            let ci = shared.midi.ci.get();
            if let Some(ci) = ci
                && ci.respond(&*shared)
            {
                shared.host.lifecycle.request_process();
            }
            // The main-thread side's idle, or a MIDI-CI property set to apply.
            if shared.main_thread.idle_wanted.load(Ordering::Relaxed)
                || ci.is_some_and(crate::midi_ci::CiShared::set_waiting)
            {
                // One main-thread callback at a time; ask again if the host dropped one.
                let pending = shared
                    .main_thread
                    .callback_pending
                    .swap(true, Ordering::AcqRel);
                if !pending || callback_asked.elapsed() > CALLBACK_RETRY {
                    callback_asked = std::time::Instant::now();
                    shared.host.lifecycle.request_callback();
                }
            }
            let sample_rate = shared.active.sample_rate();
            if let Some((data, rate)) = job {
                let prepared = (shared.constants.prepare)(&data, Some(rate));
                let now = shared.active.sample_rate();
                if now != rate {
                    // The host changed the sample rate (or deactivated) while this was
                    // preparing: the new processor already prepared its own data at
                    // activation, so this one is stale. Drop it.
                    drop(prepared);
                } else if let Some(prepared) = prepared {
                    shared.pipeline.handoff.publish(prepared);
                    // The audio thread takes it at the next process call; a host that put
                    // a quiet plugin to sleep has to be woken for that.
                    shared.host.lifecycle.request_process();
                }
                if !shared.pipeline.worker.has_request() {
                    // A state load's data is ready (`apply_state` started the progress).
                    shared
                        .host
                        .state
                        .progress(nova_plugin_api::ProgressKind::StateLoad, None);
                }
            }
            if shared
                .pipeline
                .run_tasks(sample_rate, shared.constants.run_task)
            {
                shared.host.lifecycle.request_process();
            }
            // Prepared data the audio thread hasn't taken yet, or the value it replaced
            // still to free (it hands that back at its next block): look again soon.
            if shared.pipeline.handoff.in_flight() && shared.active.sample_rate() > 0.0 {
                WorkerNext::Poll
            } else {
                WorkerNext::Idle
            }
        });
    }

    /// `[main-thread]` Applies the property set a MIDI-CI device sent, if one is waiting,
    /// and lets the worker read on.
    pub(crate) fn apply_ci_property_set(&self) {
        if let Some(ci) = self.midi.ci.get()
            && ci.apply_set(self)
        {
            self.host.lifecycle.request_process();
            self.pipeline.worker.wake();
        }
    }

    /// `[main-thread]` Replaces the plugin data and sends what the DSP prepares from it to
    /// the active processor. `notify_editor` is false when the editor made the change.
    pub(crate) fn set_data(&self, data: DataMap, notify_editor: bool) {
        *self.pipeline.data.lock() = data;
        if notify_editor {
            self.pipeline.data_generation.fetch_add(1, Ordering::AcqRel);
        }
        self.publish_data();
        self.refresh_host_info();
    }

    /// `[main-thread]` Prepares the current data for the active processor, if there is one
    /// (an inactive plugin prepares at activation instead).
    pub(crate) fn publish_data(&self) {
        let bits = self.active.sample_rate.load(Ordering::Acquire);
        if bits == 0 {
            self.pipeline.handoff.collect();
            return;
        }
        // Prepared on the worker, so loading a large file never blocks the editor.
        let data = self.pipeline.data.lock().clone();
        self.start_worker();
        self.pipeline.worker.request(data, f64::from_bits(bits));
    }

    /// `[main-thread]` Loads a preset the editor picked, and tells the host (CLAP asks a
    /// plugin to report presets it loads itself, so the host's preset display follows).
    #[cfg(feature = "editor")]
    pub(crate) fn load_preset_from_editor(&self, key: &str) -> Result<(), String> {
        self.apply_preset(key)?;
        self.host.state.preset_loaded(key);
        Ok(())
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        self.pipeline.worker.stop();
    }
}

impl crate::midi_ci::CiState for Shared {
    fn params(&self) -> Vec<f32> {
        (0..self.info.params.len())
            .map(|index| self.params.get_at(index) as f32)
            .collect()
    }

    fn data(&self) -> DataMap {
        self.pipeline.data.lock().clone()
    }

    fn set_data(&self, data: DataMap) {
        Shared::set_data(self, data, true);
        self.host.mark_dirty();
    }
}
