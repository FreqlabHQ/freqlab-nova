//! A plug-in core written for the hostile-host tests, with an AAX entry in this test
//! binary: a stereo effect with two stereo aux outputs, a meter, a state and an editor
//! that opens no window, whose processor, meter and state save misbehave when a test
//! tells them to ([`CONTROL`]).

#![allow(
    clippy::unnecessary_cast,
    reason = "the SDK's enum constants are `int` with MSVC and `unsigned int` elsewhere, so a cast that is a no-op on one target is needed on the other"
)]

use std::any::Any;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use nova_aax::AaxEntry;
use nova_aax::sys::AAX_eStemFormat_Stereo;
use nova_plugin_api::{
    AaxAuxOutput, AaxDescriptor, AaxMeterConfig, AaxStemConfig, ActivateContext, ActivateResult,
    ActiveProcessor, AudioPortChannels, AudioPortFlags, AudioPortInfo, AudioPortType, GuiApi,
    GuiConfig, GuiResizeHints, GuiSize, HostLifecycle, HostParams, HostWindow, InactiveProcessor,
    InputEvent, LogConfig, OutputEvent, ParamFlags, ParamFlushContext, ParamGestureEvent,
    ParamInfo, ParamValueEvent, PluginAudioPortsExtension, PluginDescriptor, PluginEntry,
    PluginError, PluginFactory, PluginGuiApiSupportExtension, PluginGuiExtension,
    PluginGuiMainThreadExtension, PluginGuiQueryExtension, PluginInstance, PluginInstanceContext,
    PluginLatencyExtension, PluginParamsQuery, PluginRenderExtension, PluginRenderMode,
    PluginResult, PluginStateExtension, PreparedStateSave, ProcessContext, ProcessStatus,
    ProcessorFault, State,
};

pub(crate) const ID: &str = "com.freqlab.nova-aax-stub";

/// What the first and the second aux output carry, so a test can tell which of the
/// host's channels each reached.
pub(crate) const AUX_LEVELS: [f32; 2] = [0.25, 0.5];

/// What the backend gave an instance: its fault record, and the host lifecycle that the
/// editor's Reload asks for a restart.
pub(crate) type InstanceHandles = (Arc<ProcessorFault>, Arc<dyn HostLifecycle>);

/// What the tests tell the stub to do, and what it counts.
pub(crate) struct Control {
    /// The next `process` panics.
    pub(crate) panic_in_process: AtomicBool,
    /// Every `process` answers an error.
    pub(crate) fail_process: AtomicBool,
    /// The next state save panics.
    pub(crate) panic_in_save: AtomicBool,
    /// The next read of the meter's value panics: plug-in code the algorithm calls
    /// outside the processor.
    pub(crate) panic_in_meter: AtomicBool,
    /// The editor exists (`create` ran and `destroy` hasn't since).
    pub(crate) editor_created: AtomicBool,
    /// The length of the state the stub saves.
    pub(crate) state_len: AtomicUsize,
    pub(crate) process_calls: AtomicUsize,
    pub(crate) flush_calls: AtomicUsize,
    /// Parameter values the flushes handed the processor.
    pub(crate) flushed_values: AtomicUsize,
    /// `flushed_values` as the last state restore began.
    pub(crate) flushed_before_restore: AtomicUsize,
    pub(crate) save_calls: AtomicUsize,
    /// The next block begins a gesture on Level and writes this many values.
    pub(crate) begin_gesture_with_values: AtomicUsize,
    /// The next block ends the gesture on Level.
    pub(crate) end_gesture: AtomicBool,
    /// Instances created and not yet destroyed.
    pub(crate) live_instances: AtomicUsize,
    /// The latency the stub reports, in samples.
    pub(crate) latency: AtomicU32,
    pub(crate) activations: AtomicUsize,
    /// What the backend gave the last instance.
    pub(crate) instance: Mutex<Option<InstanceHandles>>,
    /// The last instance's parameter host, for rescans.
    pub(crate) host_params: Mutex<Option<Arc<dyn HostParams>>>,
    /// Values of Level the processor was handed in blocks.
    pub(crate) level_values: AtomicUsize,
    /// The next block writes Level outside a gesture.
    pub(crate) value_without_gesture: AtomicBool,
    /// Every render mode the backend set, in order.
    pub(crate) render_modes: Mutex<Vec<PluginRenderMode>>,
}

pub(crate) static CONTROL: Control = Control {
    panic_in_process: AtomicBool::new(false),
    fail_process: AtomicBool::new(false),
    panic_in_save: AtomicBool::new(false),
    panic_in_meter: AtomicBool::new(false),
    editor_created: AtomicBool::new(false),
    state_len: AtomicUsize::new(0),
    process_calls: AtomicUsize::new(0),
    flush_calls: AtomicUsize::new(0),
    flushed_values: AtomicUsize::new(0),
    flushed_before_restore: AtomicUsize::new(0),
    save_calls: AtomicUsize::new(0),
    begin_gesture_with_values: AtomicUsize::new(0),
    end_gesture: AtomicBool::new(false),
    live_instances: AtomicUsize::new(0),
    latency: AtomicU32::new(0),
    activations: AtomicUsize::new(0),
    instance: Mutex::new(None),
    host_params: Mutex::new(None),
    level_values: AtomicUsize::new(0),
    value_without_gesture: AtomicBool::new(false),
    render_modes: Mutex::new(Vec::new()),
};

impl Control {
    /// Back to a well-behaved stub with a 16-byte state. For the start of each test.
    pub(crate) fn reset(&self) {
        self.panic_in_process.store(false, Ordering::Release);
        self.fail_process.store(false, Ordering::Release);
        self.panic_in_save.store(false, Ordering::Release);
        self.panic_in_meter.store(false, Ordering::Release);
        self.editor_created.store(false, Ordering::Release);
        self.state_len.store(16, Ordering::Release);
        self.process_calls.store(0, Ordering::Release);
        self.flush_calls.store(0, Ordering::Release);
        self.flushed_values.store(0, Ordering::Release);
        self.flushed_before_restore.store(0, Ordering::Release);
        self.save_calls.store(0, Ordering::Release);
        self.begin_gesture_with_values.store(0, Ordering::Release);
        self.end_gesture.store(false, Ordering::Release);
        self.live_instances.store(0, Ordering::Release);
        self.latency.store(0, Ordering::Release);
        self.activations.store(0, Ordering::Release);
        self.level_values.store(0, Ordering::Release);
        self.value_without_gesture.store(false, Ordering::Release);
        self.render_modes.lock().unwrap().clear();
    }

    /// The last instance's fault record and host lifecycle.
    pub(crate) fn instance(&self) -> InstanceHandles {
        self.instance
            .lock()
            .unwrap()
            .clone()
            .expect("an instance was created")
    }
}

pub(crate) static ENTRY: AaxEntry = AaxEntry::new(&StubEntry, create_data_model, create_gui);

extern "C" fn create_data_model() -> *mut c_void {
    nova_aax::__private::create_data_model(&ENTRY)
}

extern "C" fn create_gui() -> *mut c_void {
    nova_aax::__private::create_gui(&ENTRY)
}

static STEM: AaxStemConfig = AaxStemConfig {
    name: c"Stereo".as_ptr(),
    format_in: AAX_eStemFormat_Stereo as u32,
    format_out: AAX_eStemFormat_Stereo as u32,
    plugin_id: u32::from_be_bytes(*b"NvSS"),
};

static AUX_OUTPUTS: [AaxAuxOutput; 2] = [
    AaxAuxOutput {
        name: c"Aux 1".as_ptr(),
        format: AAX_eStemFormat_Stereo as u32,
    },
    AaxAuxOutput {
        name: c"Aux 2".as_ptr(),
        format: AAX_eStemFormat_Stereo as u32,
    },
];

/// `nova_manifest::aax::METER_KINDS`' code for an output meter.
const OUTPUT_METER: u32 = 1;

static METERS: [AaxMeterConfig; 1] = [AaxMeterConfig {
    param_id: ACTIVITY_ID,
    meter_type: OUTPUT_METER,
    name: c"Activity".as_ptr(),
}];

unsafe extern "C" fn stem_count() -> u32 {
    1
}

unsafe extern "C" fn stem_config(_index: u32) -> *const AaxStemConfig {
    &STEM
}

unsafe extern "C" fn stem_channel_map(_stem_index: u32, _is_input: bool) -> *const u8 {
    std::ptr::null()
}

struct StubEntry;

impl PluginEntry for StubEntry {
    fn log_config(&'static self) -> Option<&'static LogConfig> {
        None
    }

    fn plugin_factory(&self) -> Option<&dyn PluginFactory> {
        Some(&StubFactory)
    }

    fn editor_size(&self, plugin_id: &str) -> Option<GuiSize> {
        (plugin_id == ID).then_some(EDITOR_SIZE)
    }
}

struct StubFactory;

impl PluginFactory for StubFactory {
    fn plugin_count(&self) -> u32 {
        1
    }

    fn plugin_descriptor(&self, index: u32) -> Option<PluginDescriptor> {
        (index == 0).then_some(PluginDescriptor {
            id: ID,
            name: "Nova AAX Stub",
            vendor: "Freqlab",
            url: "",
            manual_url: "",
            support_url: "",
            version: "1.0.0",
            description: "",
            features: &[],
            auv2: None,
            vst3: None,
            lv2: None,
            aax: Some(AaxDescriptor {
                package_name: "Nova AAX Stub",
                package_version: 0x0100_0000,
                categories: 0,
                manufacturer_id: u32::from_be_bytes(*b"Frql"),
                product_id: u32::from_be_bytes(*b"NvSt"),
                get_num_stem_configs: stem_count,
                get_stem_config: stem_config,
                get_stem_channel_map: stem_channel_map,
                sidechain_port: None,
                meters: &METERS,
                aux_outputs: &AUX_OUTPUTS,
                audiosuite: false,
                page_table_file: None,
                midi_input: false,
                midi_output: false,
                always_process: true,
                latency: 64,
            }),
        })
    }

    fn create_plugin(
        &self,
        plugin_id: &str,
        context: PluginInstanceContext,
    ) -> Option<Box<dyn PluginInstance>> {
        (plugin_id == ID).then(|| {
            CONTROL.live_instances.fetch_add(1, Ordering::AcqRel);
            *CONTROL.instance.lock().unwrap() =
                Some((context.processor_fault, context.host_lifecycle));
            *CONTROL.host_params.lock().unwrap() = Some(context.host_params);
            Box::new(Stub) as Box<dyn PluginInstance>
        })
    }
}

struct Stub;

impl PluginInstance for Stub {
    fn initialize_processor(&mut self) -> PluginResult<Box<dyn InactiveProcessor>> {
        Ok(Box::new(Processor))
    }

    fn activate(
        &mut self,
        _context: ActivateContext,
        _processor: Box<dyn InactiveProcessor>,
    ) -> PluginResult<ActivateResult> {
        CONTROL.activations.fetch_add(1, Ordering::AcqRel);
        Ok(ActivateResult::new(Box::new(Processor)))
    }

    fn deactivate(
        &mut self,
        _processor: Box<dyn ActiveProcessor>,
    ) -> PluginResult<Box<dyn InactiveProcessor>> {
        Ok(Box::new(Processor))
    }

    fn audio_ports(&self) -> Option<Arc<dyn PluginAudioPortsExtension>> {
        Some(Arc::new(Ports))
    }

    fn params(&self) -> Arc<dyn PluginParamsQuery> {
        Arc::new(Params)
    }

    fn state(&self) -> Option<Arc<dyn PluginStateExtension>> {
        Some(Arc::new(StubState))
    }

    fn latency(&self) -> Option<Arc<dyn PluginLatencyExtension>> {
        Some(Arc::new(Latency))
    }

    fn gui(&self) -> Option<Arc<dyn PluginGuiExtension>> {
        Some(Arc::new(Editor))
    }

    fn render(&self) -> Option<Arc<dyn PluginRenderExtension>> {
        Some(Arc::new(Render))
    }

    fn destroy(&mut self) {
        CONTROL.live_instances.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Records the modes it is set to ([`Control::render_modes`]).
struct Render;

impl PluginRenderExtension for Render {
    fn set_render_mode(&self, mode: PluginRenderMode) -> PluginResult<()> {
        CONTROL.render_modes.lock().unwrap().push(mode);
        Ok(())
    }
}

/// Reports [`Control::latency`].
struct Latency;

impl PluginLatencyExtension for Latency {
    fn latency_frames(&self) -> u32 {
        CONTROL.latency.load(Ordering::Acquire)
    }
}

struct Processor;

impl ActiveProcessor for Processor {
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
        self
    }

    /// The main input to the main output, and each aux output at its level.
    fn process(&mut self, mut context: ProcessContext<'_>) -> PluginResult<ProcessStatus> {
        CONTROL.process_calls.fetch_add(1, Ordering::AcqRel);
        if CONTROL.fail_process.load(Ordering::Acquire) {
            return Err(PluginError::InvalidState);
        }
        let level_values = context
            .events
            .input
            .iter()
            .filter(|event| {
                matches!(event, InputEvent::ParamValue(value) if value.param_id == LEVEL_ID)
            })
            .count();
        CONTROL
            .level_values
            .fetch_add(level_values, Ordering::AcqRel);
        if CONTROL.value_without_gesture.swap(false, Ordering::AcqRel) {
            context
                .events
                .output
                .try_push(OutputEvent::ParamValue(ParamValueEvent {
                    time: 0,
                    param_id: LEVEL_ID,
                    value: 0.25,
                    note_id: -1,
                    port_index: -1,
                    channel: -1,
                    key: -1,
                }));
        }
        let gesture = ParamGestureEvent {
            time: 0,
            param_id: LEVEL_ID,
        };
        let values = CONTROL.begin_gesture_with_values.swap(0, Ordering::AcqRel);
        if values > 0 {
            let output = &mut context.events.output;
            output.try_push(OutputEvent::ParamGestureBegin(gesture));
            for _ in 0..values {
                output.try_push(OutputEvent::ParamValue(ParamValueEvent {
                    time: 0,
                    param_id: LEVEL_ID,
                    value: 0.75,
                    note_id: -1,
                    port_index: -1,
                    channel: -1,
                    key: -1,
                }));
            }
        }
        if CONTROL.end_gesture.swap(false, Ordering::AcqRel) {
            context
                .events
                .output
                .try_push(OutputEvent::ParamGestureEnd(gesture));
        }
        for (port, mut pair) in context.audio.port_pairs().enumerate() {
            let Ok(AudioPortChannels::F32(mut channels)) = pair.channels() else {
                return Err(PluginError::InvalidState);
            };
            for mut channel in channels.iter_mut() {
                match port.checked_sub(1) {
                    None => channel.map_samples(|sample| sample),
                    Some(aux) => {
                        if let Some(output) = channel.output_mut() {
                            output.fill(AUX_LEVELS[aux]);
                        }
                    }
                }
            }
            // After the main output is written, so a panic leaves part of a block.
            if port == 0 && CONTROL.panic_in_process.swap(false, Ordering::AcqRel) {
                panic!("the stub's processor panics on request");
            }
        }
        Ok(ProcessStatus::Continue)
    }

    fn flush_params(&mut self, context: ParamFlushContext<'_>) -> PluginResult<()> {
        CONTROL.flush_calls.fetch_add(1, Ordering::AcqRel);
        CONTROL
            .flushed_values
            .fetch_add(context.events.input.len() as usize, Ordering::AcqRel);
        Ok(())
    }
}

impl InactiveProcessor for Processor {
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
        self
    }

    fn flush_params(&mut self, _context: ParamFlushContext<'_>) -> PluginResult<()> {
        Ok(())
    }
}

struct Ports;

impl PluginAudioPortsExtension for Ports {
    fn audio_port_count(&self, is_input: bool) -> u32 {
        if is_input { 1 } else { 3 }
    }

    fn audio_port_info(&self, index: u32, is_input: bool) -> Option<AudioPortInfo> {
        (index < self.audio_port_count(is_input)).then(|| AudioPortInfo {
            id: index,
            name: if index == 0 { "Main" } else { "Aux" }.to_string(),
            flags: AudioPortFlags {
                is_main: index == 0,
                ..AudioPortFlags::default()
            },
            channel_count: 2,
            port_type: AudioPortType::Stereo,
            in_place_pair: None,
            default_active: true,
        })
    }
}

/// "Level", which changes nothing audible: the tests set it for what a set value does on
/// its way to the processor. "Activity" is the read-only parameter behind the meter. With
/// no bypass among the parameters, the backend adds its own.
struct Params;

const LEVEL_ID: u32 = 1;
const ACTIVITY_ID: u32 = 2;

impl PluginParamsQuery for Params {
    fn count(&self) -> u32 {
        2
    }

    fn get_info(&self, index: u32) -> Option<ParamInfo> {
        let (id, name, is_automatable) = match index {
            0 => (LEVEL_ID, "Level", true),
            1 => (ACTIVITY_ID, "Activity", false),
            _ => return None,
        };
        Some(ParamInfo {
            id,
            name: name.to_string(),
            module: String::new(),
            unit: String::new(),
            min_value: 0.0,
            max_value: 1.0,
            default_value: 0.5,
            flags: ParamFlags {
                is_automatable,
                is_readonly: !is_automatable,
                ..ParamFlags::default()
            },
        })
    }

    fn get_value(&self, param_id: u32) -> PluginResult<f64> {
        match param_id {
            LEVEL_ID => Ok(0.5),
            ACTIVITY_ID => {
                if CONTROL.panic_in_meter.swap(false, Ordering::AcqRel) {
                    panic!("the stub's meter panics on request");
                }
                Ok(0.5)
            }
            _ => Err(PluginError::InvalidParameter),
        }
    }

    fn value_to_text(&self, _param_id: u32, value: f64) -> PluginResult<String> {
        Ok(value.to_string())
    }

    fn text_to_value(&self, _param_id: u32, text: &str) -> PluginResult<f64> {
        text.parse().map_err(|_| PluginError::InvalidParameter)
    }

    /// A flat EQ curve, and no other kind.
    fn response_curve(&self, kind: u32, _x: &[f32], y: &mut [f32]) -> bool {
        y.fill(0.0);
        kind == 0
    }
}

/// An editor that opens no window. It has a size only while it exists, as an editor that
/// lays itself out when it is created does.
struct Editor;

pub(crate) const EDITOR_SIZE: GuiSize = GuiSize {
    width: 640,
    height: 480,
};

impl PluginGuiExtension for Editor {
    fn api_support(&self) -> &(dyn PluginGuiApiSupportExtension + Send + Sync) {
        self
    }

    fn query(&self) -> &(dyn PluginGuiQueryExtension + Send + Sync) {
        self
    }

    fn main_thread(&self) -> &dyn PluginGuiMainThreadExtension {
        self
    }
}

impl PluginGuiApiSupportExtension for Editor {
    fn is_api_supported(&self, _api: GuiApi, is_floating: bool) -> bool {
        !is_floating
    }
}

impl PluginGuiQueryExtension for Editor {
    fn preferred_api(&self) -> Option<GuiConfig> {
        None
    }

    fn get_size(&self) -> PluginResult<GuiSize> {
        if CONTROL.editor_created.load(Ordering::Acquire) {
            Ok(EDITOR_SIZE)
        } else {
            Err(PluginError::InvalidState)
        }
    }

    fn can_resize(&self) -> bool {
        false
    }

    fn resize_hints(&self) -> Option<GuiResizeHints> {
        None
    }

    fn adjust_size(&self, _size: GuiSize) -> PluginResult<GuiSize> {
        Ok(EDITOR_SIZE)
    }
}

impl PluginGuiMainThreadExtension for Editor {
    fn create(&self, _configuration: GuiConfig) -> PluginResult<()> {
        CONTROL.editor_created.store(true, Ordering::Release);
        Ok(())
    }

    fn destroy(&self) {
        CONTROL.editor_created.store(false, Ordering::Release);
    }

    fn set_scale(&self, _scale: f64) -> PluginResult<()> {
        Ok(())
    }

    fn set_size(&self, _size: GuiSize) -> PluginResult<()> {
        Ok(())
    }

    fn set_parent(&self, _window: HostWindow) -> PluginResult<()> {
        Ok(())
    }

    fn show(&self) -> PluginResult<()> {
        Ok(())
    }

    fn hide(&self) -> PluginResult<()> {
        Ok(())
    }
}

struct StubState;

impl PluginStateExtension for StubState {
    /// `state_len` bytes, each the length's low byte.
    fn save_state(&self) -> PluginResult<PreparedStateSave> {
        CONTROL.save_calls.fetch_add(1, Ordering::AcqRel);
        if CONTROL.panic_in_save.swap(false, Ordering::AcqRel) {
            panic!("the stub's state save panics on request");
        }
        let len = CONTROL.state_len.load(Ordering::Acquire);
        Ok(PreparedStateSave::new(State {
            bytes: vec![len as u8; len],
        }))
    }

    fn restore_state(&self, state: State) -> PluginResult<()> {
        CONTROL.flushed_before_restore.store(
            CONTROL.flushed_values.load(Ordering::Acquire),
            Ordering::Release,
        );
        CONTROL
            .state_len
            .store(state.bytes.len(), Ordering::Release);
        Ok(())
    }
}
