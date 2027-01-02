//! The processor class: IComponent, IAudioProcessor and the interfaces around them. Its
//! class ID and state are the wrapper builds'.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova_format_runtime::{Marked, Outcome};
use nova_plugin_api::{PluginRenderMode, ProcessMode, SampleFormat};
use parking_lot::{Mutex, RwLock};
use vst3::Steinberg::Vst::BusDirections_::kInput;
use vst3::Steinberg::Vst::BusTypes_::{kAux, kMain};
use vst3::Steinberg::Vst::MediaTypes_::{kAudio, kEvent};
use vst3::Steinberg::Vst::ProcessModes_::{kOffline, kPrefetch};
use vst3::Steinberg::Vst::SymbolicSampleSizes_::{kSample32, kSample64};
use vst3::Steinberg::Vst::{
    BusDirection, BusInfo, IAudioProcessor, IAudioProcessorTrait, IComponent, IComponentTrait,
    IConnectionPoint, IConnectionPointTrait, IHostApplication, IMessage, IPrefetchableSupport,
    IPrefetchableSupportTrait, IProcessContextRequirements, IProcessContextRequirementsTrait,
    IoMode, MediaType, PrefetchableSupport, ProcessData, ProcessSetup, RoutingInfo,
    SpeakerArrangement,
};
use vst3::Steinberg::{
    FUnknown, IBStream, IPluginBaseTrait, TBool, TUID, int32, kInvalidArgument, kNotImplemented,
    kResultFalse, kResultOk, kResultTrue, tresult, uint32,
};
use vst3::{Class, ComPtr, ComRef};

use crate::buses::Buses;
use crate::class_id::class_tuid;
use crate::convert::{channel_count, port_requests};
use crate::entry::Vst3Entry;
use crate::guard;
use crate::instance::Instance;
use crate::message::{self, Message};
use crate::process::silence_outputs;
use crate::text::copy_utf16;

pub(crate) struct Processor {
    entry: &'static Vst3Entry,
    plugin_index: usize,
    instance: RwLock<Option<Arc<Instance>>>,
    host_application: Mutex<Option<ComPtr<IHostApplication>>>,
    peer: Mutex<Option<ComPtr<IConnectionPoint>>>,
}

impl Class for Processor {
    type Interfaces = (
        IComponent,
        IAudioProcessor,
        IProcessContextRequirements,
        IConnectionPoint,
        IPrefetchableSupport,
    );
}

/// Why a block was not rendered. Its outputs are silenced (`silence_outputs`).
enum Skipped {
    /// The UI thread holds the instance or the processor.
    Busy,
    /// Not initialised, not active, or not processing.
    NotReady,
    /// The processor panicked, in this block or an earlier one.
    Faulted(Outcome<()>),
}

impl Processor {
    /// One block, unless something stands in the way. `[realtime-safe]`: only ever tries
    /// the locks.
    fn render(&self, data: &mut ProcessData) -> Result<(), Skipped> {
        let slot = self.instance.try_read().ok_or(Skipped::Busy)?;
        let instance = slot.as_ref().ok_or(Skipped::NotReady)?;
        let mut proc = instance.proc.try_lock().ok_or(Skipped::Busy)?;
        let state = &mut *proc;
        state.follow_host(&instance.requests, &instance.fault);
        if !state.processing
            && state.active.is_some()
            && crate::quirks::process_implies_set_processing(&instance.requests)
        {
            state.processing = true;
        }
        if !state.processing {
            return Err(Skipped::NotReady);
        }
        state.note_process_called(&instance.requests, true);
        let (Some(active), Some(block)) = (state.active.as_mut(), state.block.as_mut()) else {
            return Err(Skipped::NotReady);
        };
        // SAFETY: `data` is the host's process data for this call (`process`'s contract).
        let rendered = instance.fault.run("vst3 process", || unsafe {
            block.process(instance, active.as_mut(), data)
        });
        match rendered {
            Outcome::Ran(()) => Ok(()),
            faulted => Err(Skipped::Faulted(faulted)),
        }
    }

    pub(crate) fn new(entry: &'static Vst3Entry, plugin_index: usize) -> Self {
        Self {
            entry,
            plugin_index,
            instance: RwLock::new(None),
            host_application: Mutex::new(None),
            peer: Mutex::new(None),
        }
    }

    pub(crate) fn instance(&self) -> Option<Arc<Instance>> {
        self.instance.read().clone()
    }

    /// Tells the connected controller which instance to share.
    fn announce(&self) {
        let (Some(peer), Some(instance)) = (self.peer.lock().clone(), self.instance()) else {
            return;
        };
        let host = self.host_application.lock().clone();
        message::send(&peer, host.as_ref(), Message::Instance(instance.token));
    }
}

impl IPluginBaseTrait for Processor {
    unsafe fn initialize(&self, context: *mut FUnknown) -> tresult {
        guard("vst3 IPluginBase::initialize", kResultFalse, || {
            if self.instance.read().is_some() {
                return kResultFalse;
            }
            // SAFETY: the host's context for the call, or null.
            let host = unsafe { crate::quirks::host_application(context) };
            let Some(instance) = Instance::create(self.entry, self.plugin_index, host.clone())
            else {
                return kResultFalse;
            };
            *self.host_application.lock() = host;
            *self.instance.write() = Some(instance);
            self.announce();
            kResultOk
        })
    }

    unsafe fn terminate(&self) -> tresult {
        guard("vst3 IPluginBase::terminate", kResultFalse, || {
            // The connection outlives a terminate: hosts (and the validator) initialise
            // the same object again, and the controller must then hear of the new instance.
            let instance = self.instance.write().take();
            *self.host_application.lock() = None;
            drop(instance);
            kResultOk
        })
    }
}

impl IComponentTrait for Processor {
    unsafe fn getControllerClassId(&self, class_id: *mut TUID) -> tresult {
        guard(
            "vst3 IComponent::getControllerClassId",
            kResultFalse,
            || {
                let Some(descriptor) = self.entry.descriptor(self.plugin_index) else {
                    return kResultFalse;
                };
                let Some(vst3) = descriptor.vst3 else {
                    return kResultFalse;
                };
                if class_id.is_null() {
                    return kInvalidArgument;
                }
                // SAFETY: the host's out-parameter.
                unsafe { *class_id = class_tuid(vst3.controller_id) };
                kResultTrue
            },
        )
    }

    unsafe fn setIoMode(&self, _mode: IoMode) -> tresult {
        guard("vst3 IComponent::setIoMode", kResultFalse, || {
            kNotImplemented
        })
    }

    unsafe fn getBusCount(&self, media_type: MediaType, dir: BusDirection) -> int32 {
        guard("vst3 IComponent::getBusCount", 0, || {
            let Some(instance) = self.instance() else {
                return 0;
            };
            let buses = instance.buses.lock();
            let is_input = dir == kInput as BusDirection;
            match media_type as u32 {
                t if t == kAudio as u32 => buses.list(is_input).len() as int32,
                t if t == kEvent as u32 => {
                    if is_input {
                        buses.event_inputs.len() as int32
                    } else {
                        buses.event_outputs.len() as int32
                    }
                }
                _ => 0,
            }
        })
    }

    unsafe fn getBusInfo(
        &self,
        media_type: MediaType,
        dir: BusDirection,
        index: int32,
        bus: *mut BusInfo,
    ) -> tresult {
        guard("vst3 IComponent::getBusInfo", kResultFalse, || {
            let Some(instance) = self.instance() else {
                return kResultFalse;
            };
            if bus.is_null() || index < 0 {
                return kInvalidArgument;
            }
            // SAFETY: the host's out-parameter.
            let bus = unsafe { &mut *bus };
            let buses = instance.buses.lock();
            let is_input = dir == kInput as BusDirection;
            bus.mediaType = media_type;
            bus.direction = dir;
            match media_type as u32 {
                t if t == kAudio as u32 => {
                    let Some(audio) = buses.list(is_input).get(index as usize) else {
                        return kInvalidArgument;
                    };
                    bus.channelCount = audio.channels as int32;
                    // Outputs are always main; inputs are aux unless they are the plugin's
                    // main input (side-chains).
                    bus.busType = if is_input && !audio.is_main {
                        kAux
                    } else {
                        kMain
                    } as i32;
                    bus.flags = Buses::flags(audio);
                    copy_utf16(&audio.name, &mut bus.name);
                    kResultTrue
                }
                t if t == kEvent as u32 => {
                    let list = if is_input {
                        &buses.event_inputs
                    } else {
                        &buses.event_outputs
                    };
                    let Some(event) = list.get(index as usize) else {
                        return kInvalidArgument;
                    };
                    bus.channelCount = event.channels;
                    bus.busType = kMain as i32;
                    bus.flags = vst3::Steinberg::Vst::BusInfo_::BusFlags_::kDefaultActive as u32;
                    copy_utf16(&event.name, &mut bus.name);
                    kResultTrue
                }
                _ => kInvalidArgument,
            }
        })
    }

    unsafe fn getRoutingInfo(
        &self,
        _in_info: *mut RoutingInfo,
        _out_info: *mut RoutingInfo,
    ) -> tresult {
        guard("vst3 IComponent::getRoutingInfo", kResultFalse, || {
            kNotImplemented
        })
    }

    unsafe fn activateBus(
        &self,
        media_type: MediaType,
        dir: BusDirection,
        index: int32,
        state: TBool,
    ) -> tresult {
        guard("vst3 IComponent::activateBus", kResultFalse, || {
            let Some(instance) = self.instance() else {
                return kResultFalse;
            };
            let is_input = dir == kInput as BusDirection;
            let active = state != 0;
            if media_type as u32 == kEvent as u32 {
                let buses = instance.buses.lock();
                let count = if is_input {
                    buses.event_inputs.len()
                } else {
                    buses.event_outputs.len()
                };
                return if (0..count as int32).contains(&index) {
                    kResultTrue
                } else {
                    kInvalidArgument
                };
            }
            if media_type as u32 != kAudio as u32 || index < 0 {
                return kInvalidArgument;
            }
            {
                let mut buses = instance.buses.lock();
                let Some(bus) = buses.list_mut(is_input).get_mut(index as usize) else {
                    return kInvalidArgument;
                };
                bus.active = active;
            }
            if instance.ui.lock().active {
                if let Some(activation) = &instance.caps.audio_ports_activation {
                    activation.set_active(is_input, index as u32, active);
                }
                if let Some(block) = instance.lock_proc().block.as_mut() {
                    block.set_bus_active(is_input, index as usize, active);
                }
            }
            kResultTrue
        })
    }

    unsafe fn setActive(&self, state: TBool) -> tresult {
        guard("vst3 IComponent::setActive", kResultFalse, || {
            let Some(instance) = self.instance() else {
                return kResultFalse;
            };
            if instance.set_active(state != 0) {
                kResultOk
            } else {
                kResultFalse
            }
        })
    }

    unsafe fn setState(&self, state: *mut IBStream) -> tresult {
        guard("vst3 IComponent::setState", kResultFalse, || {
            let Some(instance) = self.instance() else {
                return kResultFalse;
            };
            // SAFETY: the host's stream for the call.
            let Some(bytes) = (unsafe { crate::quirks::read_state_stream(state) }) else {
                return kResultFalse;
            };
            // SAFETY: as above.
            let context = unsafe { crate::stream::stream_context(state) };
            if instance.restore_state(bytes, &context) {
                instance
                    .component_state_arrived
                    .store(true, Ordering::Release);
                kResultOk
            } else {
                kResultFalse
            }
        })
    }

    unsafe fn getState(&self, state: *mut IBStream) -> tresult {
        guard("vst3 IComponent::getState", kResultFalse, || {
            let Some(instance) = self.instance() else {
                return kResultFalse;
            };
            // SAFETY: the host's stream for the call.
            if unsafe { instance.write_state(state) } {
                kResultOk
            } else {
                kResultFalse
            }
        })
    }
}

impl IAudioProcessorTrait for Processor {
    unsafe fn setBusArrangements(
        &self,
        inputs: *mut SpeakerArrangement,
        num_ins: int32,
        outputs: *mut SpeakerArrangement,
        num_outs: int32,
    ) -> tresult {
        guard(
            "vst3 IAudioProcessor::setBusArrangements",
            kResultFalse,
            || {
                let Some(instance) = self.instance() else {
                    return kResultFalse;
                };
                if num_ins < 0 || num_outs < 0 {
                    return kInvalidArgument;
                }
                let read =
                    |list: *mut SpeakerArrangement, count: int32| -> Vec<SpeakerArrangement> {
                        if list.is_null() || count == 0 {
                            return Vec::new();
                        }
                        // SAFETY: the host's array of `count` arrangements.
                        unsafe { std::slice::from_raw_parts(list, count as usize) }.to_vec()
                    };
                let (inputs, outputs) = (read(inputs, num_ins), read(outputs, num_outs));
                if inputs.len() != num_ins as usize || outputs.len() != num_outs as usize {
                    return kInvalidArgument;
                }
                let Some(ports) = instance.caps.audio_ports.as_ref() else {
                    return kResultFalse;
                };
                if instance.ui.lock().active {
                    return kResultFalse;
                }
                if let Some(configurable) = instance.caps.configurable_audio_ports.as_ref() {
                    let mut described = Vec::new();
                    let mut undescribed = Vec::new();
                    for (is_input, list) in [(true, &inputs), (false, &outputs)] {
                        for (index, &arrangement) in list.iter().enumerate() {
                            let (full, plain) = port_requests(arrangement, is_input, index as u32);
                            described.push(full);
                            undescribed.push(plain);
                        }
                    }
                    let describes_layout = described
                        .iter()
                        .zip(&undescribed)
                        .any(|(full, plain)| full.port_type != plain.port_type);
                    let apply = |requests: &[nova_plugin_api::AudioPortConfigRequest]| {
                        // While the plugin applies the layout its own port rescans are
                        // ignored: the buses are rebuilt once it has answered. The mark
                        // comes down even when the plugin panics inside the call.
                        let _applying = Marked::new(|on| {
                            instance.ui.lock().applying_port_configuration = on;
                        });
                        configurable
                            .apply_audio_port_configuration(requests)
                            .is_ok()
                    };
                    if apply(&described) || (describes_layout && apply(&undescribed)) {
                        instance.rebuild_audio_buses();
                        return set_arrangements(&instance, &inputs, &outputs);
                    }
                }
                for (is_input, list) in [(true, &inputs), (false, &outputs)] {
                    if ports.audio_port_count(is_input) as usize != list.len() {
                        return kResultFalse;
                    }
                    for (index, &arrangement) in list.iter().enumerate() {
                        let channels = ports
                            .audio_port_info(index as u32, is_input)
                            .map(|info| info.channel_count);
                        if channels != Some(channel_count(arrangement)) {
                            return kResultFalse;
                        }
                    }
                }
                set_arrangements(&instance, &inputs, &outputs)
            },
        )
    }

    unsafe fn getBusArrangement(
        &self,
        dir: BusDirection,
        index: int32,
        arrangement: *mut SpeakerArrangement,
    ) -> tresult {
        guard(
            "vst3 IAudioProcessor::getBusArrangement",
            kResultFalse,
            || {
                let Some(instance) = self.instance() else {
                    return kResultFalse;
                };
                let buses = instance.buses.lock();
                let Some(bus) = usize::try_from(index)
                    .ok()
                    .and_then(|index| buses.list(dir == kInput as BusDirection).get(index))
                else {
                    return kInvalidArgument;
                };
                if arrangement.is_null() {
                    return kInvalidArgument;
                }
                // SAFETY: the host's out-parameter.
                unsafe { *arrangement = bus.arrangement };
                kResultTrue
            },
        )
    }

    unsafe fn canProcessSampleSize(&self, size: int32) -> tresult {
        guard(
            "vst3 IAudioProcessor::canProcessSampleSize",
            kResultFalse,
            || {
                if size == kSample32 as int32 {
                    return kResultTrue;
                }
                if size != kSample64 as int32 {
                    return kResultFalse;
                }
                let Some(instance) = self.instance() else {
                    return kResultFalse;
                };
                // VST3 picks one sample size for the whole call, so every port must take 64-bit.
                let Some(ports) = instance.caps.audio_ports.as_ref() else {
                    return kResultFalse;
                };
                let all = [true, false].into_iter().all(|is_input| {
                    (0..ports.audio_port_count(is_input)).all(|index| {
                        ports
                            .audio_port_info(index, is_input)
                            .is_some_and(|info| info.flags.supports_64bits)
                    })
                });
                if all { kResultTrue } else { kResultFalse }
            },
        )
    }

    unsafe fn getLatencySamples(&self) -> uint32 {
        guard("vst3 IAudioProcessor::getLatencySamples", 0, || {
            self.instance().map_or(0, |instance| instance.latency())
        })
    }

    unsafe fn setupProcessing(&self, setup: *mut ProcessSetup) -> tresult {
        guard(
            "vst3 IAudioProcessor::setupProcessing",
            kResultFalse,
            || {
                let Some(instance) = self.instance() else {
                    return kResultFalse;
                };
                // SAFETY: the host's setup for the call.
                let Some(setup) = (unsafe { setup.as_ref() }) else {
                    return kInvalidArgument;
                };
                // SAFETY: plain query.
                if unsafe { self.canProcessSampleSize(setup.symbolicSampleSize) } != kResultTrue {
                    return kResultFalse;
                }
                let mode = match setup.processMode {
                    m if m == kOffline as int32 => ProcessMode::Offline,
                    m if m == kPrefetch as int32 => ProcessMode::Prefetch,
                    _ => ProcessMode::Realtime,
                };
                if let Some(render) = instance.caps.render.as_ref() {
                    if render.has_hard_realtime_requirement() && mode != ProcessMode::Realtime {
                        return kResultFalse;
                    }
                    let render_mode = if mode == ProcessMode::Offline {
                        PluginRenderMode::Offline
                    } else {
                        PluginRenderMode::Realtime
                    };
                    if let Err(error) = render.set_render_mode(render_mode) {
                        log::warn!("vst3: the plugin refused render mode {render_mode:?}: {error}");
                    }
                }
                let mut ui = instance.ui.lock();
                ui.setup.sample_rate = setup.sampleRate;
                ui.setup.max_block = setup.maxSamplesPerBlock.max(1) as u32;
                ui.setup.mode = mode;
                ui.setup.sample_format = if setup.symbolicSampleSize == kSample64 as int32 {
                    SampleFormat::F64
                } else {
                    SampleFormat::F32
                };
                kResultOk
            },
        )
    }

    unsafe fn setProcessing(&self, state: TBool) -> tresult {
        guard("vst3 IAudioProcessor::setProcessing", kResultFalse, || {
            let Some(instance) = self.instance() else {
                return kResultFalse;
            };
            instance.set_processing(state != 0);
            kResultOk
        })
    }

    unsafe fn process(&self, data: *mut ProcessData) -> tresult {
        guard("vst3 IAudioProcessor::process", kResultFalse, || {
            // SAFETY: the host's process data for the call, or null.
            let Some(data) = (unsafe { data.as_mut() }) else {
                return kInvalidArgument;
            };
            match self.render(data) {
                Ok(()) => kResultOk,
                Err(skipped) => {
                    // SAFETY: the host's process data for the call.
                    unsafe { silence_outputs(data) };
                    match skipped {
                        // The UI thread holds the processor for a moment, or an earlier
                        // block panicked: silence is all there is to say.
                        Skipped::Busy | Skipped::Faulted(Outcome::Latched) => kResultOk,
                        Skipped::NotReady => vst3::Steinberg::kNotInitialized,
                        Skipped::Faulted(_) => kResultFalse,
                    }
                }
            }
        })
    }

    unsafe fn getTailSamples(&self) -> uint32 {
        guard("vst3 IAudioProcessor::getTailSamples", 0, || {
            self.instance().map_or(0, |instance| instance.tail())
        })
    }
}

/// What the SDK's `setBusArrangements` does once the plugin took the layout.
fn set_arrangements(
    instance: &Instance,
    inputs: &[SpeakerArrangement],
    outputs: &[SpeakerArrangement],
) -> tresult {
    let mut buses = instance.buses.lock();
    if inputs.len() > buses.inputs.len() || outputs.len() > buses.outputs.len() {
        return kResultFalse;
    }
    for (bus, &arrangement) in buses.inputs.iter_mut().zip(inputs) {
        bus.arrangement = arrangement;
    }
    for (bus, &arrangement) in buses.outputs.iter_mut().zip(outputs) {
        bus.arrangement = arrangement;
    }
    kResultTrue
}

impl IProcessContextRequirementsTrait for Processor {
    unsafe fn getProcessContextRequirements(&self) -> uint32 {
        guard(
            "vst3 IProcessContextRequirements::getProcessContextRequirements",
            0,
            || {
                use vst3::Steinberg::Vst::IProcessContextRequirements_::Flags_::*;
                // Everything the core's transport carries (`convert::update_transport`).
                (kNeedSystemTime
                    | kNeedContinousTimeSamples
                    | kNeedProjectTimeMusic
                    | kNeedBarPositionMusic
                    | kNeedCycleMusic
                    | kNeedSamplesToNextClock
                    | kNeedTempo
                    | kNeedTimeSignature
                    | kNeedChord
                    | kNeedFrameRate
                    | kNeedTransportState) as uint32
            },
        )
    }
}

impl IPrefetchableSupportTrait for Processor {
    unsafe fn getPrefetchableSupport(&self, prefetchable: *mut PrefetchableSupport) -> tresult {
        guard(
            "vst3 IPrefetchableSupport::getPrefetchableSupport",
            kResultFalse,
            || {
                use vst3::Steinberg::Vst::ePrefetchableSupport_::{
                    kIsNeverPrefetchable, kIsYetPrefetchable,
                };
                if prefetchable.is_null() {
                    return kInvalidArgument;
                }
                let hard_realtime = self
                    .instance()
                    .and_then(|instance| instance.caps.render.clone())
                    .is_some_and(|render| render.has_hard_realtime_requirement());
                // SAFETY: the host's out-parameter.
                unsafe {
                    *prefetchable = if hard_realtime {
                        kIsNeverPrefetchable
                    } else {
                        kIsYetPrefetchable
                    } as PrefetchableSupport;
                }
                kResultOk
            },
        )
    }
}

impl IConnectionPointTrait for Processor {
    unsafe fn connect(&self, other: *mut IConnectionPoint) -> tresult {
        guard("vst3 IConnectionPoint::connect", kResultFalse, || {
            // SAFETY: the host's connection point.
            let Some(other) = (unsafe { ComRef::from_raw(other) }) else {
                return kInvalidArgument;
            };
            *self.peer.lock() = Some(other.to_com_ptr());
            self.announce();
            kResultOk
        })
    }

    unsafe fn disconnect(&self, _other: *mut IConnectionPoint) -> tresult {
        guard("vst3 IConnectionPoint::disconnect", kResultFalse, || {
            *self.peer.lock() = None;
            kResultOk
        })
    }

    unsafe fn notify(&self, message: *mut IMessage) -> tresult {
        guard("vst3 IConnectionPoint::notify", kResultFalse, || {
            // SAFETY: the host's message for the call.
            match unsafe { message::read(message) } {
                Some(Message::WhichInstance) => {
                    self.announce();
                    kResultOk
                }
                _ => kResultFalse,
            }
        })
    }
}
