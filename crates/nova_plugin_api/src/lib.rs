//! The format-neutral plugin core: the traits a plugin implements and the types every
//! format backend drives them with.
//!
//! A plugin (through `nova_plugin`) implements [`PluginEntry`], [`PluginFactory`],
//! [`PluginInstance`], the processors and the capability traits. Each backend translates
//! its format into these calls: `nova_clap_adapter` for CLAP, `nova_vst3`, `nova_auv2`,
//! `nova_auv3`, `nova_aax` and the standalone app (`nova_standalone`). Nothing here
//! depends on a format's headers; backends never call each other or the plugin's internals.
//! One type keeps a format's layout: [`AaxDescriptor`]'s stem, meter and aux-output tables
//! are the C structs clap-wrapper reads, which both AAX backends are handed as they are.
//!
//! # Data
//!
//! Events, audio buffers, transport, port layouts and parameter values are format-neutral
//! types with the units documented on each. A backend that reads the host's data in place
//! (CLAP) does so behind [`InputEventList`], [`OutputEventList`] and [`AudioPortBuffer`],
//! whose layout is CLAP's. A backend that translates (VST3, AU) fills an
//! [`InputEventQueue`], an [`EventBuffer`] and an [`AudioPortBuffer`] array, all sized at
//! activation, so no block allocates.
//!
//! # Threads
//!
//! Every method says where it may run:
//!
//! - `[main-thread]`: the host's main (UI) thread, so main-thread-affine APIs such as GUI
//!   calls are allowed.
//! - `[non-realtime]`: any non-realtime thread, one call at a time; no thread affinity.
//! - `[realtime-safe]`: may run on the audio thread: no allocation, locks or syscalls.
//! - `[non-realtime & thread-safe]`: concurrently from several non-realtime threads.
//! - `[realtime-safe & thread-safe]`: both of the above.
//!
//! Each backend guarantees these whatever its format allows:
//!
//! | Call | CLAP | VST3 | AU v2 | LV2 |
//! | --- | --- | --- | --- | --- |
//! | `[main-thread]` | the host's main thread | the UI thread (hosts also call `setState` from others: the backend serialises them as host-main calls) | none promised: properties come from any thread, so the backend serialises them as host-main calls and sends GUI work to the real main thread | none promised: on Linux a thread of the backend's own; on macOS and Windows the main tick, with creating and destroying the instance on the host's instantiation thread as host-main calls |
//! | `process`, `flush_params` while active | the audio thread | `process` (with 0 samples for a flush) | `AudioUnitRender`, `SetParameter` while rendering | `run` (with 0 samples for a flush) |
//! | `reset` | `reset` | `setActive` or `setProcessing` | `AudioUnitReset`, sometimes on the render thread | `activate` after `deactivate` |
//! | `activate`, `deactivate` | `activate`, `deactivate` | `setActive` | `Initialize`, `Uninitialize` | `activate`, `deactivate`, on the host's instantiation thread |
//! | parameter values and text | any thread | the UI thread | any thread, the render thread included | control ports, read in `run` |
//!
//! A host call that must return synchronously never waits for the main thread or the run
//! loop unless it is itself `[main-thread]`: some hosts call from a background thread while
//! blocking the main thread, and waiting would deadlock. Use cached state, snapshots, or
//! asynchronous follow-up notifications instead.

#![cfg_attr(docsrs, feature(doc_cfg))]
#![cfg_attr(
    test,
    expect(
        clippy::undocumented_unsafe_blocks,
        reason = "the tests call the unsafe entry points on values they have just built"
    )
)]

mod core;
mod descriptor;
mod entry;
mod error;
mod events;
mod extensions;
mod factory;
mod fault;
mod host;
pub mod layout;
mod params;
mod process;
mod process_buffer;
#[cfg(feature = "testing")]
pub mod testing;
mod types;
mod workgroup;

pub use core::{
    ActivateContext, ActivateNotifications, ActivateResult, PluginInstance, PluginInstanceContext,
    ProcessMode, SampleFormat,
};
pub use descriptor::{
    AaxAuxOutput, AaxChannelMaps, AaxDescriptor, AaxMeterConfig, AaxStemConfig, Auv2Descriptor,
    Lv2Descriptor, Lv2Variant, PluginDescriptor, PluginFeature, Vst3Descriptor,
};
pub use entry::{
    EntryContext, LogConfig, LogOutput, PluginEntry, PresetFileInfo, UserPresetLocation,
};
pub use error::{PluginError, PluginResult};
pub use events::{
    Chord, EventBuffer, EventLists, FrameRate, HostNote, InputEvent, InputEventBlock,
    InputEventList, InputEventQueue, InputEvents, InputEventsIter, Midi2Event, MidiEvent,
    MidiSysexEvent, NoteExpression, NoteExpressionEvent, OutputEvent, OutputEventList,
    OutputEvents, ParamGestureEvent, ParamModEvent, PitchSet, Timecode, TransportEvent,
    TransportFlags, UnknownEvent,
};
pub use extensions::{
    AudioPortsConfig, ContextMenuItem, ContextMenuTarget, CurrentNoteName,
    CurrentRemoteControlsPage, HostAutomationState, Keyswitch, MidiController, MidiMapping,
    NoteName, ParamAutomation, ParamIndication, PluginAudioPortsActivationExtension,
    PluginAudioPortsConfigExtension, PluginAudioPortsExtension, PluginAutomationStateExtension,
    PluginConfigurableAudioPortsExtension, PluginContextMenuExtension,
    PluginGuiApiSupportExtension, PluginGuiExtension, PluginGuiMainThreadExtension,
    PluginGuiQueryExtension, PluginKeyswitchExtension, PluginLatencyExtension,
    PluginMidiLearnExtension, PluginMidiMappingExtension, PluginNoteNameExtension,
    PluginNotePortsExtension, PluginParamIndicationExtension, PluginPosixFdSupportExtension,
    PluginPresetLoadExtension, PluginRemoteControlsExtension, PluginRenderExtension,
    PluginStateExtension, PluginSurroundExtension, PluginTailExtension,
    PluginTimerSupportExtension, PluginTrackInfoExtension, PluginVoiceInfoExtension,
    PreparedStateSave, PresetDescriptor, RemoteControlsPage, StateContext, StateKind,
    StateSaveCompletion, StateSaveOutcome, TrackInfo, TrackLocation, UserPreset,
};
pub use factory::PluginFactory;
pub use fault::ProcessorFault;
pub use host::{
    AudioPortsRescanFlags, CallbackGate, GuiSizeUnit, HostAudioPorts, HostGui, HostLifecycle,
    HostNotePorts, HostParams, HostRunLoop, HostState, HostTail, NotePortsRescanFlags,
    ParamClearFlags, ParamRescanFlags, ProgressKind, TransportRequest,
};
pub use nova_host_context::{
    DetectedHost, HostContext, HostFamily, HostVersion, LoadedFormat, SystemContext,
};
pub use nova_params::state::MAX_STATE_BYTES;
pub use nova_params::{MeterKind, PARAM_ID_MASK, ParamRole};
pub use params::{DisplayCurve, PluginParamsQuery};
pub use process::{
    ActiveProcessor, InactiveProcessor, ParamFlushContext, ProcessContext, ProcessStatus,
};
#[cfg(feature = "raw-forwarding")]
pub use process::{RawParamFlushContext, RawProcessContext};
pub use process_buffer::ValidatedBuffers;
pub use process_buffer::{
    AudioBufferError, AudioChannelPair, AudioPairedChannels, AudioPortBuffer, AudioPortChannels,
    AudioPortPair, AudioPortPairs, AudioProcessBuffer,
};
pub use types::{
    AudioPortConfigRequest, AudioPortFlags, AudioPortInfo, AudioPortType, GuiApi, GuiConfig,
    GuiResizeHints, GuiSize, HostWindow, NoteDialects, NotePortInfo, ParamFlags, ParamInfo,
    ParamValueEvent, PluginRenderMode, PosixFdFlags, State,
};
pub use workgroup::{AudioWorkgroup, PluginAudioWorkgroupExtension, WorkgroupMembership};
