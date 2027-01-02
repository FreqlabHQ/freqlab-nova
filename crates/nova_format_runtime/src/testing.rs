//! A plugin that fails on demand, for each backend's fault tests.
//!
//! [`FaultEntry`] is a complete plugin entry: one stereo effect with VST3 and AU
//! identities, whose state is the bytes it was last given and whose parameters number what
//! its [`Faults`] say (none by default). Its processor writes [`MARK`] into every output
//! sample and panics, or answers an error, where [`Faults`] say. A backend's test drives it
//! through the backend's entry points and checks that a panic leaves the host's buffers
//! silent, fails the host's call in the format's terms, and keeps the processor uncalled
//! until the next activation. It can also change its ports while deactivating, map MIDI
//! controllers itself ([`Faults::midi_map`]), and keeps what the backend gave its last
//! instance ([`Faults::instance`]).
//!
//! [`FakeEditor`] records its lifecycle calls and refuses on demand.

mod editor;

pub use editor::{EditorCall, FakeEditor};

use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use nova_plugin_api::{
    ActivateContext, ActivateResult, ActiveProcessor, AudioPortChannels, AudioPortFlags,
    AudioPortInfo, AudioPortType, AudioPortsRescanFlags, Auv2Descriptor, HostAudioPorts,
    HostLifecycle, HostState, InactiveProcessor, InputEvent, LogConfig, MidiController,
    MidiMapping, MidiSysexEvent, NoteDialects, NotePortInfo, OutputEvent, ParamFlags,
    ParamFlushContext, ParamInfo, ParamValueEvent, PluginAudioPortsExtension, PluginDescriptor,
    PluginEntry, PluginError, PluginFactory, PluginFeature, PluginGuiExtension, PluginInstance,
    PluginInstanceContext, PluginLatencyExtension, PluginMidiLearnExtension,
    PluginMidiMappingExtension, PluginNotePortsExtension, PluginParamsQuery, PluginResult,
    PluginStateExtension, PreparedStateSave, ProcessContext, ProcessStatus, ProcessorFault, State,
    Vst3Descriptor,
};
use parking_lot::Mutex;

/// What a healthy block holds in every output sample: a test that reads it knows the
/// processor ran, and one that reads zero knows the backend silenced the block.
pub const MARK: f32 = 0.5;

/// The value the plugin gives a parameter it edits ([`Faults::edit_param`]).
pub const EDITED: f64 = 0.75;

/// The most parameters the plugin can have ([`Faults::param_count`]).
pub const MAX_PARAMS: usize = 4;

/// The plugin's ID in every format's terms.
pub const PLUGIN_ID: &str = "com.freqlab.nova.fault-test";

/// The gain reduction the plugin meters when [`Faults::gain_reduction`] is set.
pub const GAIN_REDUCTION_DB: f64 = -3.0;

/// Where the plugin panics next, and how often the backend has called it.
#[derive(Debug, Default)]
pub struct Faults {
    /// `process` panics, after writing [`MARK`] into the first output port only.
    pub panic_in_process: AtomicBool,
    /// Every block is written whole and then answered with an error.
    pub fail_process: AtomicBool,
    /// The active processor's `reset` panics.
    pub panic_in_reset: AtomicBool,
    /// The active processor's `flush_params` panics.
    pub panic_in_flush: AtomicBool,
    /// The inactive processor's flush panics.
    pub panic_in_inactive_flush: AtomicBool,
    /// `activate` panics.
    pub panic_in_activate: AtomicBool,
    /// `deactivate` panics.
    pub panic_in_deactivate: AtomicBool,
    /// `restore_state` panics.
    pub panic_in_restore: AtomicBool,
    /// Every activation reports that the latency changed with it.
    pub report_latency_change: AtomicBool,
    /// The next deactivation adds a second output port and asks the host to rescan the
    /// port list from inside the deactivation, as a plugin switching to a bus set picked
    /// while it was active does.
    pub add_output_on_deactivate: AtomicBool,
    /// The plugin has the second output port.
    pub second_output: AtomicBool,
    /// `process` calls, counting ones that panicked.
    pub process_calls: AtomicU32,
    /// `reset` calls, counting ones that panicked.
    pub reset_calls: AtomicU32,
    /// The active processor's `flush_params` calls, counting ones that panicked.
    pub flush_calls: AtomicU32,
    /// The inactive processor's flush calls, counting ones that panicked.
    pub inactive_flush_calls: AtomicU32,
    /// `activate` calls, counting ones that panicked.
    pub activations: AtomicU32,
    /// `deactivate` calls, counting ones that panicked.
    pub deactivations: AtomicU32,
    /// How many parameters the plugin has, with IDs from 1, each from 0 to 1. A test that
    /// changes it has the plugin's host rescan, as a plugin whose list changed asks.
    pub param_count: AtomicU32,
    /// The parameters' values, as `f32` bits.
    pub param_values: [AtomicU32; MAX_PARAMS],
    /// The plugin's instances have an editor: [`editor`](Self::editor). Read when an
    /// instance is created.
    pub has_editor: AtomicBool,
    /// The editor every instance shares, when [`has_editor`](Self::has_editor) is set.
    pub editor: Arc<FakeEditor>,
    /// The ID of a parameter the next block sets to [`EDITED`] and tells the host of (an
    /// edit from the plugin's side), or 0.
    pub edit_param: AtomicU32,
    /// Events the inactive processor's next flush sends the host (an editor's edits).
    pub inactive_flush_out: Mutex<Vec<OutputEvent<'static>>>,
    /// The plugin's instances have one MIDI output port, where every block sends the
    /// SysEx message `[0xf0, n, 0xf7]` at its first frame, `n` being the block's number
    /// from 1. Read when an instance is created.
    pub sysex_out: AtomicBool,
    /// Parameter values the host has sent the processor in its blocks.
    pub values_received: AtomicU32,
    /// The parameter events of the last block that had any, in order: `'b'` a gesture's
    /// beginning, `'v'` a value, `'e'` a gesture's end.
    pub param_events: Mutex<Vec<char>>,
    /// The plugin's instances have one MIDI input port (one channel). Read when an
    /// instance is created.
    pub midi_in: AtomicBool,
    /// The plugin meters its gain reduction, at [`GAIN_REDUCTION_DB`]. Read when an
    /// instance is created.
    pub gain_reduction: AtomicBool,
    /// The plugin maps MIDI controllers to its parameters itself, as [`mappings`] lists
    /// them (on its first note port), and learns them. Read when an instance is created.
    ///
    /// [`mappings`]: Self::mappings
    pub midi_map: AtomicBool,
    /// The plugin's MIDI controller mappings, when [`midi_map`](Self::midi_map) is set.
    pub mappings: Mutex<Vec<MidiMapping>>,
    /// The parameter waiting for a controller to learn.
    pub learning: Mutex<Option<u32>>,
    /// `restore_state` calls, counting ones that panicked.
    pub restores: AtomicU32,
    /// The plugin's state: the bytes last restored, which a save answers.
    pub state: Mutex<Vec<u8>>,
    /// A restored state also sets the parameters: its bytes are their values, an `f32`
    /// each in native order, from the first parameter.
    pub state_sets_params: AtomicBool,
    /// What the backend gave the last instance it created.
    pub instance: Mutex<Option<InstanceHost>>,
}

/// What a backend gives an instance: the fault record its editor reads after a panic, the
/// host to ask for a restart, and the host calls a plugin makes on its own.
#[derive(Clone)]
pub struct InstanceHost {
    /// The instance's fault record, as `PluginInstanceContext::processor_fault` gave it.
    pub fault: Arc<ProcessorFault>,
    /// The host's lifecycle calls, which an editor's Reload asks for a restart.
    pub lifecycle: Arc<dyn HostLifecycle>,
    /// The host's audio-port calls (rescans, bus activation requests).
    pub audio_ports: Arc<dyn HostAudioPorts>,
    /// The host's state calls (dirty marks, progress).
    pub state: Arc<dyn HostState>,
}

impl std::fmt::Debug for InstanceHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstanceHost")
            .field("fault", &self.fault)
            .finish_non_exhaustive()
    }
}

impl Faults {
    fn hit(&self, armed: &AtomicBool, calls: &AtomicU32, what: &str) {
        calls.fetch_add(1, Ordering::Relaxed);
        if armed.load(Ordering::Relaxed) {
            panic!("fault test: {what} panicked on request");
        }
    }

    /// `process` calls so far.
    pub fn process_calls(&self) -> u32 {
        self.process_calls.load(Ordering::Relaxed)
    }

    /// `reset` calls so far.
    pub fn reset_calls(&self) -> u32 {
        self.reset_calls.load(Ordering::Relaxed)
    }

    /// The active processor's `flush_params` calls so far.
    pub fn flush_calls(&self) -> u32 {
        self.flush_calls.load(Ordering::Relaxed)
    }

    /// The inactive processor's flush calls so far.
    pub fn inactive_flush_calls(&self) -> u32 {
        self.inactive_flush_calls.load(Ordering::Relaxed)
    }

    /// Parameter values the host has sent in blocks so far.
    pub fn values_received(&self) -> u32 {
        self.values_received.load(Ordering::Relaxed)
    }

    /// The value slot of parameter `id`, if the plugin has it.
    fn param(&self, id: u32) -> Option<&AtomicU32> {
        let count = self.param_count.load(Ordering::Relaxed) as usize;
        (1..=count.min(MAX_PARAMS))
            .contains(&(id as usize))
            .then(|| &self.param_values[id as usize - 1])
    }

    /// States restored so far.
    pub fn restores(&self) -> u32 {
        self.restores.load(Ordering::Relaxed)
    }

    /// The last instance's fault record, as its editor reads it.
    ///
    /// # Panics
    ///
    /// When no instance was created.
    #[expect(
        clippy::expect_used,
        reason = "a test without an instance is a broken test"
    )]
    pub fn fault(&self) -> Arc<ProcessorFault> {
        self.instance
            .lock()
            .as_ref()
            .map(|host| host.fault.clone())
            .expect("an instance was created")
    }

    /// What the backend gave the last instance.
    ///
    /// # Panics
    ///
    /// When no instance was created.
    #[expect(
        clippy::expect_used,
        reason = "a test without an instance is a broken test"
    )]
    pub fn host(&self) -> InstanceHost {
        self.instance
            .lock()
            .clone()
            .expect("an instance was created")
    }

    /// Asks the last instance's host for a restart, as its editor's Reload button does.
    ///
    /// # Panics
    ///
    /// When no instance was created.
    #[expect(
        clippy::expect_used,
        reason = "a test without an instance is a broken test"
    )]
    pub fn request_restart(&self) {
        let lifecycle = self
            .instance
            .lock()
            .as_ref()
            .map(|host| host.lifecycle.clone())
            .expect("an instance was created");
        lifecycle.request_restart();
    }
}

/// A plugin entry offering the one fault-test plugin.
#[derive(Debug)]
pub struct FaultEntry {
    faults: Arc<Faults>,
}

impl FaultEntry {
    /// An entry for the life of the test process (backends take `&'static` entries), and
    /// the switches of the instances it creates.
    pub fn leak() -> (&'static Self, Arc<Faults>) {
        let faults = Arc::new(Faults::default());
        let entry: &'static Self = Box::leak(Box::new(Self {
            faults: faults.clone(),
        }));
        (entry, faults)
    }
}

/// The plugin's descriptor.
pub fn descriptor() -> PluginDescriptor {
    PluginDescriptor {
        id: PLUGIN_ID,
        name: "Nova Fault Test",
        vendor: "Freqlab",
        url: "",
        manual_url: "",
        support_url: "",
        version: "0.0.0",
        description: "Panics on request",
        features: &[PluginFeature::AudioEffect],
        auv2: Some(Auv2Descriptor {
            manufacturer_code: *b"Frql",
            manufacturer_name: "Freqlab",
            plugin_type: *b"aufx",
            plugin_subtype: *b"NFlt",
        }),
        vst3: Some(Vst3Descriptor {
            subcategories: "Fx",
            component_id: *b"NovaFaultTestCmp",
            controller_id: *b"NovaFaultTestCtl",
            compatibility_id: *b"NovaFaultTestCpt",
            replaces: &[],
        }),
        // AAX tests drive a built bundle through its own entry, not this plugin.
        lv2: None,
        aax: None,
    }
}

impl PluginEntry for FaultEntry {
    fn log_config(&'static self) -> Option<&'static LogConfig> {
        None
    }

    fn plugin_factory(&self) -> Option<&dyn PluginFactory> {
        Some(self)
    }
}

impl PluginFactory for FaultEntry {
    fn plugin_count(&self) -> u32 {
        1
    }

    fn plugin_descriptor(&self, index: u32) -> Option<PluginDescriptor> {
        (index == 0).then(descriptor)
    }

    fn create_plugin(
        &self,
        plugin_id: &str,
        context: PluginInstanceContext,
    ) -> Option<Box<dyn PluginInstance>> {
        (plugin_id == PLUGIN_ID).then(|| {
            *self.faults.instance.lock() = Some(InstanceHost {
                fault: context.processor_fault.clone(),
                lifecycle: context.host_lifecycle.clone(),
                audio_ports: context.host_audio_ports.clone(),
                state: context.host_state.clone(),
            });
            Box::new(Instance {
                faults: self.faults.clone(),
                host_audio_ports: context.host_audio_ports,
            }) as Box<dyn PluginInstance>
        })
    }
}

struct Instance {
    faults: Arc<Faults>,
    host_audio_ports: Arc<dyn HostAudioPorts>,
}

struct Processor {
    faults: Arc<Faults>,
}

/// One stereo input; one stereo output, or two once [`Faults::second_output`] is set.
struct StereoPorts {
    faults: Arc<Faults>,
}

/// [`Faults::param_count`] parameters.
struct Params {
    faults: Arc<Faults>,
    gain_reduction: bool,
}

impl PluginInstance for Instance {
    fn initialize_processor(&mut self) -> PluginResult<Box<dyn InactiveProcessor>> {
        Ok(Box::new(Processor {
            faults: self.faults.clone(),
        }))
    }

    fn activate(
        &mut self,
        _context: ActivateContext,
        _processor: Box<dyn InactiveProcessor>,
    ) -> PluginResult<ActivateResult> {
        let faults = &self.faults;
        faults.hit(&faults.panic_in_activate, &faults.activations, "activate");
        let mut result = ActivateResult::new(Box::new(Processor {
            faults: self.faults.clone(),
        }));
        result.notifications.latency_changed = faults.report_latency_change.load(Ordering::Relaxed);
        Ok(result)
    }

    fn deactivate(
        &mut self,
        _processor: Box<dyn ActiveProcessor>,
    ) -> PluginResult<Box<dyn InactiveProcessor>> {
        let faults = &self.faults;
        faults.hit(
            &faults.panic_in_deactivate,
            &faults.deactivations,
            "deactivate",
        );
        if self
            .faults
            .add_output_on_deactivate
            .swap(false, Ordering::Relaxed)
        {
            self.faults.second_output.store(true, Ordering::Relaxed);
            self.host_audio_ports.rescan(AudioPortsRescanFlags::LIST);
        }
        self.initialize_processor()
    }

    fn audio_ports(&self) -> Option<Arc<dyn PluginAudioPortsExtension>> {
        Some(Arc::new(StereoPorts {
            faults: self.faults.clone(),
        }))
    }

    fn note_ports(&self) -> Option<Arc<dyn PluginNotePortsExtension>> {
        let ports = MidiPorts {
            input: self.faults.midi_in.load(Ordering::Relaxed),
            output: self.faults.sysex_out.load(Ordering::Relaxed),
        };
        (ports.input || ports.output).then(|| Arc::new(ports) as Arc<dyn PluginNotePortsExtension>)
    }

    fn params(&self) -> Arc<dyn PluginParamsQuery> {
        Arc::new(Params {
            gain_reduction: self.faults.gain_reduction.load(Ordering::Relaxed),
            faults: self.faults.clone(),
        })
    }

    fn state(&self) -> Option<Arc<dyn PluginStateExtension>> {
        Some(Arc::new(EchoState {
            faults: self.faults.clone(),
        }))
    }

    fn latency(&self) -> Option<Arc<dyn PluginLatencyExtension>> {
        Some(Arc::new(NoLatency))
    }

    fn gui(&self) -> Option<Arc<dyn PluginGuiExtension>> {
        self.faults
            .has_editor
            .load(Ordering::Relaxed)
            .then(|| self.faults.editor.clone() as Arc<dyn PluginGuiExtension>)
    }

    fn midi_mapping(&self) -> Option<Arc<dyn PluginMidiMappingExtension>> {
        self.faults
            .midi_map
            .load(Ordering::Relaxed)
            .then(|| Arc::new(MidiMap(self.faults.clone())) as Arc<dyn PluginMidiMappingExtension>)
    }

    fn midi_learn(&self) -> Option<Arc<dyn PluginMidiLearnExtension>> {
        self.faults
            .midi_map
            .load(Ordering::Relaxed)
            .then(|| Arc::new(MidiMap(self.faults.clone())) as Arc<dyn PluginMidiLearnExtension>)
    }
}

/// [`Faults::mappings`]: a channel's own mapping first, then one for every channel.
struct MidiMap(Arc<Faults>);

impl PluginMidiMappingExtension for MidiMap {
    fn controller_param(&self, port: u16, channel: u8, controller: MidiController) -> Option<u32> {
        let mappings = self.0.mappings.lock();
        let on = |wanted: Option<u8>| {
            mappings
                .iter()
                .find(|m| m.controller == controller && m.channel == wanted)
                .map(|m| m.param_id)
        };
        (port == 0).then(|| on(Some(channel)).or_else(|| on(None)))?
    }

    fn mappings(&self) -> Vec<MidiMapping> {
        self.0.mappings.lock().clone()
    }
}

impl PluginMidiLearnExtension for MidiMap {
    fn on_live_controller(&self, port: u16, channel: u8, controller: MidiController) -> bool {
        let Some(param_id) = self.0.learning.lock().take().filter(|_| port == 0) else {
            return false;
        };
        let mut mappings = self.0.mappings.lock();
        mappings.retain(|m| m.param_id != param_id);
        mappings.push(MidiMapping {
            channel: Some(channel),
            controller,
            param_id,
        });
        true
    }

    fn learn(&self, param_id: Option<u32>) -> bool {
        *self.0.learning.lock() = param_id;
        true
    }

    fn learning(&self) -> Option<u32> {
        *self.0.learning.lock()
    }
}

/// A MIDI input port, a MIDI output port, or both.
struct MidiPorts {
    input: bool,
    output: bool,
}

impl PluginNotePortsExtension for MidiPorts {
    fn note_port_count(&self, is_input: bool) -> u32 {
        u32::from(if is_input { self.input } else { self.output })
    }

    fn note_port_info(&self, index: u32, is_input: bool) -> Option<NotePortInfo> {
        (index < self.note_port_count(is_input)).then(|| NotePortInfo {
            id: 1,
            supported_dialects: NoteDialects::MIDI,
            preferred_dialect: NoteDialects::MIDI,
            name: if is_input { "MIDI In" } else { "MIDI Out" }.to_owned(),
            midi_channels: if is_input { 1 } else { 16 },
        })
    }
}

struct NoLatency;

impl PluginLatencyExtension for NoLatency {
    fn latency_frames(&self) -> u32 {
        0
    }
}

struct EchoState {
    faults: Arc<Faults>,
}

impl PluginStateExtension for EchoState {
    fn save_state(&self) -> PluginResult<PreparedStateSave> {
        Ok(PreparedStateSave::new(State {
            bytes: self.faults.state.lock().clone(),
        }))
    }

    fn restore_state(&self, state: State) -> PluginResult<()> {
        let faults = &self.faults;
        faults.hit(&faults.panic_in_restore, &faults.restores, "restore_state");
        if faults.state_sets_params.load(Ordering::Relaxed) {
            let (values, _) = state.bytes.as_chunks::<4>();
            for (slot, bytes) in faults.param_values.iter().zip(values) {
                slot.store(f32::from_ne_bytes(*bytes).to_bits(), Ordering::Relaxed);
            }
        }
        *self.faults.state.lock() = state.bytes;
        Ok(())
    }
}

impl ActiveProcessor for Processor {
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
        self
    }

    fn reset(&mut self) {
        let faults = &self.faults;
        faults.hit(&faults.panic_in_reset, &faults.reset_calls, "reset");
    }

    fn process(&mut self, mut context: ProcessContext<'_>) -> PluginResult<ProcessStatus> {
        // A block that panics writes only its first port, as a real fault leaves a block
        // part-written.
        let fail = self.faults.panic_in_process.load(Ordering::Relaxed);
        for mut port in context.audio.port_pairs() {
            match port.channels()? {
                AudioPortChannels::F32(mut channels) => {
                    for mut channel in channels.iter_mut() {
                        if let Some(output) = channel.output_mut() {
                            output.fill(MARK);
                        }
                    }
                }
                AudioPortChannels::F64(mut channels) => {
                    for mut channel in channels.iter_mut() {
                        if let Some(output) = channel.output_mut() {
                            output.fill(f64::from(MARK));
                        }
                    }
                }
            }
            if fail {
                break;
            }
        }
        let faults = &self.faults;
        faults.hit(&faults.panic_in_process, &faults.process_calls, "process");
        let received = context.events.input.parameter_values().count() as u32;
        faults
            .values_received
            .fetch_add(received, Ordering::Relaxed);
        let param_events: Vec<char> = context
            .events
            .input
            .iter()
            .filter_map(|event| match event {
                InputEvent::ParamGestureBegin(_) => Some('b'),
                InputEvent::ParamValue(_) => Some('v'),
                InputEvent::ParamGestureEnd(_) => Some('e'),
                _ => None,
            })
            .collect();
        if !param_events.is_empty() {
            *faults.param_events.lock() = param_events;
        }
        if faults.sysex_out.load(Ordering::Relaxed) {
            let block = (faults.process_calls() & 0x7f) as u8;
            context
                .events
                .output
                .try_push(OutputEvent::MidiSysex(MidiSysexEvent {
                    time: 0,
                    port_index: 0,
                    data: &[0xf0, block, 0xf7],
                }));
        }
        let edit = faults.edit_param.swap(0, Ordering::Relaxed);
        if let Some(value) = faults.param(edit) {
            value.store((EDITED as f32).to_bits(), Ordering::Relaxed);
            context
                .events
                .output
                .try_push(OutputEvent::ParamValue(ParamValueEvent {
                    time: 0,
                    param_id: edit,
                    value: EDITED,
                    note_id: -1,
                    port_index: -1,
                    channel: -1,
                    key: -1,
                }));
        }
        if faults.fail_process.load(Ordering::Relaxed) {
            return Err(PluginError::Message(
                "fault test: process failed on request".into(),
            ));
        }
        Ok(ProcessStatus::Continue)
    }

    fn flush_params(&mut self, _context: ParamFlushContext<'_>) -> PluginResult<()> {
        let faults = &self.faults;
        faults.hit(&faults.panic_in_flush, &faults.flush_calls, "flush_params");
        Ok(())
    }
}

impl InactiveProcessor for Processor {
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
        self
    }

    fn flush_params(&mut self, mut context: ParamFlushContext<'_>) -> PluginResult<()> {
        let faults = &self.faults;
        faults.hit(
            &faults.panic_in_inactive_flush,
            &faults.inactive_flush_calls,
            "the inactive flush_params",
        );
        for event in faults.inactive_flush_out.lock().drain(..) {
            context.events.output.try_push(event);
        }
        Ok(())
    }
}

impl PluginAudioPortsExtension for StereoPorts {
    fn audio_port_count(&self, is_input: bool) -> u32 {
        if !is_input && self.faults.second_output.load(Ordering::Relaxed) {
            2
        } else {
            1
        }
    }

    fn audio_port_info(&self, index: u32, is_input: bool) -> Option<AudioPortInfo> {
        (index < self.audio_port_count(is_input)).then(|| AudioPortInfo {
            id: if is_input { 1 } else { 2 * index },
            name: match (is_input, index) {
                (true, _) => "In",
                (false, 0) => "Out",
                (false, _) => "Aux Out",
            }
            .to_owned(),
            flags: AudioPortFlags {
                is_main: index == 0,
                supports_64bits: true,
                prefers_64bits: false,
                requires_common_sample_size: true,
            },
            channel_count: 2,
            port_type: AudioPortType::Stereo,
            in_place_pair: None,
            default_active: true,
        })
    }
}

impl PluginParamsQuery for Params {
    fn count(&self) -> u32 {
        self.faults
            .param_count
            .load(Ordering::Relaxed)
            .min(MAX_PARAMS as u32)
    }

    fn get_info(&self, index: u32) -> Option<ParamInfo> {
        (index < self.count()).then(|| ParamInfo {
            id: index + 1,
            name: format!("Parameter {}", index + 1),
            module: String::new(),
            unit: String::new(),
            min_value: 0.0,
            max_value: 1.0,
            default_value: 0.0,
            flags: ParamFlags {
                is_automatable: true,
                ..ParamFlags::default()
            },
        })
    }

    fn get_value(&self, param_id: u32) -> PluginResult<f64> {
        self.faults
            .param(param_id)
            .map(|value| f64::from(f32::from_bits(value.load(Ordering::Relaxed))))
            .ok_or(PluginError::InvalidParameter)
    }

    fn value_to_text(&self, _param_id: u32, _value: f64) -> PluginResult<String> {
        Err(PluginError::InvalidParameter)
    }

    fn text_to_value(&self, _param_id: u32, _text: &str) -> PluginResult<f64> {
        Err(PluginError::InvalidParameter)
    }

    fn gain_adjustment_db(&self) -> Option<f64> {
        self.gain_reduction.then_some(GAIN_REDUCTION_DB)
    }
}
