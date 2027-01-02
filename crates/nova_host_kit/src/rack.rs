//! The rack plugin runtime: a plugin (exported with `nova_plugin::export_entry!`) that hosts
//! plugins in the [`Slot`](crate::slot::Slot)s of a
//! [`SlotGraph`](crate::slot_graph::SlotGraph), chained with parallel splits, with the
//! buses its plugin.toml declares, a fixed macro bank, and an editor: a WebView strip
//! (controls, browser, routing and diagnostics drawers) above the selected slot's plugin's
//! own editor.
//!
//! The Nova Dev Rack (`examples/dev-rack`) is three [`RackSpec`]s and a UI; a product makes
//! its own rack the same way, adding plugin sources, a load gate, an output policy and a
//! badge in [`RackSpec::setup`].
//!
//! Why not a `Dsp`: a plain Nova plugin has no main-thread object tied to its processing,
//! no save hook, no native parent view beside its WebView and no access to its own
//! `clap_host`.

#[cfg_attr(
    not(any(target_os = "macos", windows, target_os = "linux")),
    allow(
        dead_code,
        reason = "the commands are reached through the rack's editor, which needs a window system"
    )
)]
mod automation;
mod commands;
mod editor;
mod events;
#[cfg(any(target_os = "macos", windows))]
mod follow;
/// Elsewhere no editor floats: out of process it embeds.
#[cfg(not(any(target_os = "macos", windows)))]
mod follow {
    use std::sync::Weak;

    use super::shared::Shared;

    pub(crate) fn start(_rack: &Weak<Shared>) {}
    pub(crate) fn stop(_rack: &Weak<Shared>) {}
}
mod layout;
mod params;
mod ports;
mod processor;
#[cfg_attr(
    not(any(target_os = "macos", windows, target_os = "linux")),
    allow(
        dead_code,
        reason = "part of this state is read by the editor's commands only"
    )
)]
mod shared;
#[cfg(test)]
mod testing;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use nova_plugin_api::{
    ActivateContext, ActivateResult, AudioWorkgroup, InactiveProcessor, LogConfig,
    PluginAudioPortsActivationExtension, PluginAudioPortsExtension, PluginAudioWorkgroupExtension,
    PluginConfigurableAudioPortsExtension, PluginDescriptor, PluginEntry, PluginError,
    PluginFactory, PluginFeature, PluginGuiExtension, PluginInstance, PluginInstanceContext,
    PluginLatencyExtension, PluginNotePortsExtension, PluginParamsQuery, PluginRenderExtension,
    PluginRenderMode, PluginResult, PluginStateExtension, PluginSurroundExtension,
    PluginTailExtension, PluginTrackInfoExtension, PreparedStateSave, ProcessMode, State,
};

pub use commands::COMMANDS;
pub use layout::RackAudio;
pub use shared::{DATA_ENV, RackSetup};

use nova_plugin_host::{HostInfo, PortSummary};

use crate::idler::Idler;
use crate::plugin::Isolation;
use crate::slot::LatencyMode;
use ports::{NotePorts, Ports};
use processor::{InactiveRack, RackProcessor};
use shared::Shared;

/// What the rack stands in for in its DAW: its plugin.toml `kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RackKind {
    /// A main input and output, extra inputs (sidechains) and outputs as declared, notes
    /// in and out (for effects that take or send MIDI).
    Effect,
    /// Notes in and out; a main output, extra inputs and outputs as declared (multi-out
    /// instruments, instruments that take audio).
    Instrument,
    /// Notes in and out, no audio: MIDI effects and generators.
    NoteEffect,
}

impl RackKind {
    /// Why the rack won't host a plugin with these ports, if it won't: a note effect rack
    /// has no audio, so a plugin with no note port could do nothing in it. Ports a scan
    /// didn't read (`None`) are let through.
    fn refusal(self, name: &str, ports: Option<&PortSummary>) -> Option<String> {
        let ports = ports?;
        (self == Self::NoteEffect && ports.note_inputs == 0 && ports.note_outputs == 0).then(|| {
            format!("a MIDI effect rack hosts plugins with notes in or out; {name} has neither")
        })
    }

    /// Whether `feature` is this kind's CLAP main feature.
    fn matches(self, feature: PluginFeature) -> bool {
        matches!(
            (self, feature),
            (Self::Effect, PluginFeature::AudioEffect)
                | (Self::Instrument, PluginFeature::Instrument)
                | (Self::NoteEffect, PluginFeature::NoteEffect)
        )
    }
}

/// Where the editor page comes from.
#[derive(Clone, Copy)]
pub enum UiSource {
    /// The built UI (`src-gui/dist`), zipped and embedded (release builds).
    Bundle(&'static [u8]),
    /// A Vite dev server (debug builds); `NOVA_DEV_URL` overrides it.
    DevServer(&'static str),
}

/// Shows the bundle's size, not its bytes.
impl std::fmt::Debug for UiSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bundle(bytes) => write!(f, "Bundle({} bytes)", bytes.len()),
            Self::DevServer(url) => f.debug_tuple("DevServer").field(url).finish(),
        }
    }
}

/// One rack plugin.
#[derive(Debug)]
pub struct RackSpec {
    /// The plugin ID (from its plugin.toml).
    pub plugin_id: &'static str,
    /// The rack's display name, for its editor (the strip, a floating editor's title).
    pub name: &'static str,
    /// What the rack stands in for; it must agree with plugin.toml's `kind`.
    pub kind: RackKind,
    /// Its buses, as plugin.toml declares them: [`RackAudio::new`] with the generated
    /// `IO_CONFIGS` and `BUSES` ([`RackAudio::NONE`] for a note effect).
    pub audio: RackAudio,
    /// The macro bank's host IDs, in order (a `count` parameter array in plugin.toml, so
    /// they are in params.lock and never change).
    pub macro_ids: &'static [u32],
    /// The bypass parameter's ID.
    pub bypass_id: u32,
    /// Where the editor page comes from.
    pub ui: UiSource,
    /// Linux: the program the editor's WebView runs in, as `nova build` embeds it
    /// (`include_bytes!(concat!(env!("OUT_DIR"), "/nova-webview-helper"))`). Empty, the
    /// editor finds it through `NOVA_WEBVIEW_HELPER` or beside the plugin's binary.
    pub editor_helper: &'static [u8],
    /// The folder name the rack keeps its plugin list, favourites and shadow copies under
    /// (see [`crate::helper::data_dir`]); racks of one product share it.
    pub product: &'static str,
    /// A product's own additions: plugin sources, a gate, an output policy, a badge.
    pub setup: Option<fn(&mut RackSetup)>,
    /// The editor's network access: none by default. A product that shows remote data
    /// names exactly its origins, matching plugin.toml `[ui] network`. An editor whose
    /// script can connect anywhere loses the commands that choose code to run on this
    /// machine (watching a bundle by path, in-process hosting, ending the helper): the rack
    /// can't tell the user's click from a script that remote data steered.
    pub network: RackNetwork,
    /// Defaults for a new instance.
    pub isolation: Isolation,
    /// How the rack reports its hosted plugin's latency, by default.
    pub latency: LatencyMode,
}

/// Origins the rack's editor may reach (see [`RackSpec::network`]).
#[derive(Debug, Clone, Copy, Default)]
pub struct RackNetwork {
    /// Origins the editor's script may connect to (`https://store.example.com`); any entry lets
    /// the script reach the network.
    pub connect: &'static [&'static str],
    /// Origins the editor may load images from.
    pub images: &'static [&'static str],
}

impl RackNetwork {
    /// No network (the default).
    pub const OFFLINE: Self = Self {
        connect: &[],
        images: &[],
    };

    /// Whether the editor's script can fetch anything from outside (images alone carry
    /// no script).
    pub fn lets_script_connect(&self) -> bool {
        !self.connect.is_empty()
    }
}

/// The rack's CLAP entry: its descriptors (from `nova_build`) and specs, by plugin ID.
pub struct RackEntry {
    descriptors: &'static [PluginDescriptor],
    specs: &'static [RackSpec],
    log: LogConfig,
}

impl std::fmt::Debug for RackEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let plugins: Vec<&str> = self.specs.iter().map(|spec| spec.plugin_id).collect();
        f.debug_struct("RackEntry")
            .field("plugins", &plugins)
            .finish_non_exhaustive()
    }
}

impl RackEntry {
    /// The entry for `descriptors` (from `nova_build`) and their `specs`, matched by plugin ID,
    /// logging as `log` says.
    pub const fn new(
        descriptors: &'static [PluginDescriptor],
        specs: &'static [RackSpec],
        log: LogConfig,
    ) -> Self {
        Self {
            descriptors,
            specs,
            log,
        }
    }
}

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
        // `create_plugin` gets `&self`, but the specs are `'static` by construction.
        let spec: &'static RackSpec = self.specs.iter().find(|spec| spec.plugin_id == plugin_id)?;
        let descriptor = self.descriptors.iter().find(|d| d.id == plugin_id)?;
        if !descriptor
            .features
            .iter()
            .any(|&feature| spec.kind.matches(feature))
        {
            log::error!(
                "rack: {plugin_id}: its RackSpec says {:?}, its plugin.toml another kind",
                spec.kind
            );
            return None;
        }
        Some(Box::new(RackInstance::new(
            spec,
            host_info(spec, descriptor),
            &context,
        )))
    }
}

/// How often the rack polls its sources and keeps a floating editor over its window:
/// hosts give plugins no timer of their own on macOS.
pub(crate) const IDLE: Duration = Duration::from_millis(40);

/// How often the rack serves its hosted plugin's main-thread side (its requests, the
/// parameter changes the macros follow) while audio runs. Polled, because the audio thread
/// would have to call
/// [`HostLifecycle::request_callback`](nova_plugin_api::HostLifecycle::request_callback)
/// every block, and CLAP doesn't promise that host call is real-time safe.
const IDLE_WHILE_ACTIVE: Duration = Duration::from_millis(5);

/// Asks the host for main-thread callbacks while the rack lives.
fn start_idler(shared: &Arc<Shared>) -> Idler {
    let shared = Arc::downgrade(shared);
    Idler::start(IDLE, move || {
        let shared = shared.upgrade()?;
        shared.request_callback();
        Some(if shared.active.load(Ordering::Acquire) {
            IDLE_WHILE_ACTIVE
        } else {
            IDLE
        })
    })
}

/// How the rack introduces itself to the plugin it hosts: its name, and its plugin.toml's
/// vendor, URL and version.
fn host_info(spec: &RackSpec, descriptor: &PluginDescriptor) -> HostInfo {
    HostInfo {
        name: spec.name.into(),
        vendor: descriptor.vendor.into(),
        url: descriptor.url.into(),
        version: descriptor.version.into(),
    }
}

struct RackInstance {
    shared: Arc<Shared>,
    idler: Idler,
}

impl RackInstance {
    fn new(spec: &'static RackSpec, host: HostInfo, context: &PluginInstanceContext) -> Self {
        let shared = Arc::new(Shared::new(spec, host, context));
        shared.with_main(shared::Main::track_changed);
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
        Ok(Box::new(InactiveRack::new(self.shared.clone())))
    }

    fn activate(
        &mut self,
        mut context: ActivateContext,
        _processor: Box<dyn InactiveProcessor>,
    ) -> PluginResult<ActivateResult> {
        // A format that gives the render mode at activation (VST3, AU): the slots take it
        // in `activate` below. CLAP gives it through `render` instead.
        if let Some(mode) = context.process_mode {
            self.shared
                .offline
                .store(mode == ProcessMode::Offline, Ordering::Release);
        }
        // The layout the host chose last, for the slots and the processor alike; the host
        // changes it only while the rack is inactive.
        let layout = self.shared.layout().clone();
        let (graph, latency) = self
            .shared
            .try_main(|main, shared| {
                main.activate(
                    shared,
                    &layout,
                    context.sample_rate,
                    context.max_frames_count,
                )
            })
            .map_err(|refused| PluginError::Message(format!("activate: {refused}").into()))?;
        let previous = self.shared.latency.swap(latency, Ordering::AcqRel);
        self.shared.active.store(true, Ordering::Release);
        let processor = RackProcessor::new(
            self.shared.clone(),
            graph,
            context.host_tail.take(),
            &layout,
            context.max_frames_count as usize,
        );
        let mut result = ActivateResult::new(Box::new(processor));
        result.notifications.latency_changed = previous != latency;
        Ok(result)
    }

    fn deactivate(
        &mut self,
        processor: Box<dyn nova_plugin_api::ActiveProcessor>,
    ) -> PluginResult<Box<dyn InactiveProcessor>> {
        // The slots' nodes go with the processor, here on the main thread.
        drop(processor);
        self.shared.deactivate();
        self.initialize_processor()
    }

    fn destroy(&mut self) {
        self.idler.stop();
        // No later callback to leave it to: the instance goes with this call.
        if let Err(refused) = self.shared.try_main(|main, _| main.close_editor()) {
            log::error!("rack: destroyed with its editor left open: {refused}");
        }
    }

    fn on_main_thread(&mut self) {
        self.shared.on_main_thread();
    }

    fn audio_ports(&self) -> Option<Arc<dyn PluginAudioPortsExtension>> {
        Some(Arc::new(Ports(self.shared.clone())))
    }

    fn configurable_audio_ports(&self) -> Option<Arc<dyn PluginConfigurableAudioPortsExtension>> {
        Some(Arc::new(Ports(self.shared.clone())))
    }

    fn surround(&self) -> Option<Arc<dyn PluginSurroundExtension>> {
        Ports::beyond_stereo(&self.shared)
            .then(|| Arc::new(Ports(self.shared.clone())) as Arc<dyn PluginSurroundExtension>)
    }

    fn audio_ports_activation(&self) -> Option<Arc<dyn PluginAudioPortsActivationExtension>> {
        // Only worth offering when there are extra buses to switch.
        let audio = &self.shared.spec.audio;
        (self.shared.spec.kind != RackKind::NoteEffect && !audio.buses.is_empty()).then(|| {
            Arc::new(Ports(self.shared.clone())) as Arc<dyn PluginAudioPortsActivationExtension>
        })
    }

    fn note_ports(&self) -> Option<Arc<dyn PluginNotePortsExtension>> {
        Some(Arc::new(NotePorts))
    }

    fn params(&self) -> Arc<dyn PluginParamsQuery> {
        Arc::new(params::RackParams(self.shared.clone()))
    }

    fn state(&self) -> Option<Arc<dyn PluginStateExtension>> {
        Some(Arc::new(RackState(self.shared.clone())))
    }

    fn gui(&self) -> Option<Arc<dyn PluginGuiExtension>> {
        editor::extension(&self.shared)
    }

    fn latency(&self) -> Option<Arc<dyn PluginLatencyExtension>> {
        Some(Arc::new(RackLatency(self.shared.clone())))
    }

    fn tail(&self) -> Option<Arc<dyn PluginTailExtension>> {
        Some(Arc::new(RackTail(self.shared.clone())))
    }

    fn render(&self) -> Option<Arc<dyn PluginRenderExtension>> {
        Some(Arc::new(RackRender(self.shared.clone())))
    }

    fn track_info(&self) -> Option<Arc<dyn PluginTrackInfoExtension>> {
        Some(Arc::new(RackTrack(self.shared.clone())))
    }

    fn audio_workgroup(&self) -> Option<Arc<dyn PluginAudioWorkgroupExtension>> {
        Some(Arc::new(PoolWorkgroup))
    }
}

/// The host's audio workgroup: the thread pool that hosted plugins in this process split
/// their processing across joins it.
struct PoolWorkgroup;

impl PluginAudioWorkgroupExtension for PoolWorkgroup {
    fn workgroup_changed(&self, workgroup: Option<AudioWorkgroup>) {
        nova_plugin_host::set_thread_pool_workgroup(workgroup);
    }
}

/// The host's track changed: the hosted plugins are told.
struct RackTrack(Arc<Shared>);

impl PluginTrackInfoExtension for RackTrack {
    fn changed(&self) {
        if self.0.with_main(shared::Main::track_changed).is_none() {
            log::debug!("rack: the track change wasn't passed on (main side busy)");
        }
    }
}

struct RackState(Arc<Shared>);

impl PluginStateExtension for RackState {
    fn save_state(&self) -> PluginResult<PreparedStateSave> {
        Ok(PreparedStateSave::new(State {
            bytes: self.0.save(),
        }))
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
        self.0.latency.load(Ordering::Acquire)
    }
}

/// The host's render mode, passed on to the hosted plugin: offline, a bounce waits for
/// an out-of-process plugin's every block instead of dropping late ones.
struct RackRender(Arc<Shared>);

impl PluginRenderExtension for RackRender {
    fn set_render_mode(&self, mode: PluginRenderMode) -> PluginResult<()> {
        let offline = mode == PluginRenderMode::Offline;
        self.0.offline.store(offline, Ordering::Release);
        // Off the main thread, the slots take it at the next activation.
        let _ = self.0.try_main(|main, _| main.graph.set_offline(offline));
        Ok(())
    }
}

struct RackTail(Arc<Shared>);

impl PluginTailExtension for RackTail {
    fn tail_frames(&self) -> u32 {
        self.0.tail.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use nova_plugin_api::{PluginDescriptor, PluginFeature};
    use nova_plugin_host::PortSummary;

    use super::RackKind;
    use super::testing::SPEC;

    #[test]
    fn the_rack_introduces_itself_with_its_own_vendor_and_version() {
        let descriptor = PluginDescriptor {
            id: SPEC.plugin_id,
            name: "Rack Unit",
            vendor: "Example Audio",
            url: "https://example.com",
            manual_url: "",
            support_url: "",
            version: "2.3.0",
            description: "",
            features: &[PluginFeature::AudioEffect],
            auv2: None,
            vst3: None,
            lv2: None,
            aax: None,
        };
        let host = super::host_info(&SPEC, &descriptor);
        assert_eq!(host.name, SPEC.name);
        assert_eq!(host.vendor, "Example Audio");
        assert_eq!(host.url, "https://example.com");
        assert_eq!(host.version, "2.3.0");
    }

    #[test]
    fn a_note_effect_rack_refuses_a_plugin_without_note_ports() {
        let audio_only = PortSummary {
            audio_inputs: vec![2],
            audio_outputs: vec![2],
            ..PortSummary::default()
        };
        let generator = PortSummary {
            note_outputs: 1,
            ..PortSummary::default()
        };
        let refusal = RackKind::NoteEffect.refusal("Gain", Some(&audio_only));
        assert!(refusal.is_some_and(|why| why.contains("Gain has neither")));
        assert_eq!(RackKind::NoteEffect.refusal("Arp", Some(&generator)), None);
        assert_eq!(RackKind::NoteEffect.refusal("Unscanned", None), None);
        assert_eq!(RackKind::Effect.refusal("Gain", Some(&audio_only)), None);
    }
}
