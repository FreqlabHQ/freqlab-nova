//! The plugin's main-thread side ([`Dsp::main_thread`](crate::Dsp::main_thread)): a
//! periodic idle call, the DSP's messages, and what the host tells the plugin off the
//! audio thread.
//!
//! Threading: Nova creates the [`MainThread`] value once per plugin instance and only ever
//! calls it on the host's main thread (CLAP `on_main_thread`, which Nova asks for about 20
//! times a second with `host.request_callback`). Its state therefore needs no locks or
//! atomics. It never touches the DSP: the DSP lives on the audio thread and is recreated
//! at every activation. The two talk through fixed-size queues instead:
//! [`MainContext::send_to_dsp`] arrives in [`Dsp::message`](crate::Dsp::message), and
//! [`Block::send_to_main`](crate::Block::send_to_main) arrives in [`MainThread::message`].
//! Parameter values, the sample rate and the processing load are read from atomics.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;

use nova_sync::SpscRing;

use nova_plugin_api::{ContextMenuItem, ContextMenuTarget};

use crate::midi_map::MidiAssignment;
use crate::plugin_dsp::{Message, PluginFormat};

/// Most messages [`MainContext::send_to_editor`] can queue between two editor updates.
pub const MAIN_TO_EDITOR_CAPACITY: usize = 256;

/// Implement this for state that belongs on the main thread (file watching, licence
/// checks, talking to other instances, slow analysis results) and return it from
/// [`Dsp::main_thread`](crate::Dsp::main_thread).
///
/// Showing the processing load in the editor (`useMessage("cpu", ...)` there):
///
/// ```
/// use nova_plugin::{Block, Dsp, DspContext, MainContext, MainThread, Message, message_tag};
///
/// struct LoadReporter;
///
/// impl MainThread for LoadReporter {
///     fn idle(&mut self, context: &mut MainContext<'_>) {
///         let load = context.cpu_load() as f32;
///         // A full queue means the editor is closed or behind; the next idle sends again.
///         context.send_to_editor(Message::new(message_tag("cpu"), &[load]));
///     }
/// }
///
/// struct Plugin;
///
/// impl Dsp for Plugin {
///     type Sample = f32;
///
///     fn new(_: &DspContext, _: &[f32]) -> Self {
///         Plugin
///     }
///     fn process(&mut self, _: &mut Block<'_>) {}
///     fn main_thread() -> Option<Box<dyn MainThread>> {
///         Some(Box::new(LoadReporter))
///     }
/// }
/// ```
pub trait MainThread: Send + 'static {
    /// `[main-thread]` Called about 20 times a second for the plugin's whole life (also
    /// while inactive and with the editor closed), after any messages from the DSP.
    /// Keep it short: it runs on the host's UI thread.
    fn idle(&mut self, context: &mut MainContext<'_>) {
        let _ = context;
    }

    /// `[main-thread]` A message the DSP sent with
    /// [`Block::send_to_main`](crate::Block::send_to_main), in order.
    fn message(&mut self, message: Message, context: &mut MainContext<'_>) {
        let _ = (message, context);
    }

    /// `[main-thread]` A call from the editor (`client.callMain(name, args)` in a web
    /// editor, `EditorContext::call_main` in a native
    /// one), answered with any JSON, or an error the call fails with. For what mustn't run
    /// on the audio thread: activating a licence key, reading a file. Work that takes a
    /// while belongs on a thread of the plugin's own: answer at once, and send the result
    /// later with [`MainContext::emit`].
    ///
    /// # Errors
    ///
    /// The plugin's own, passed to the editor; the default answers no call.
    fn call(
        &mut self,
        name: &str,
        args: &serde_json::Value,
        context: &mut MainContext<'_>,
    ) -> Result<serde_json::Value, String> {
        let _ = (args, context);
        Err(format!(
            "the plugin's main-thread side answers no call {name:?}"
        ))
    }

    /// `[main-thread]` The state is being saved (a session, a user preset, the editor's
    /// export): add what the plugin holds to `data`, the plugin data that goes into it, such
    /// as audio it captured or edits it keeps in memory. What's added goes into this save
    /// only; the plugin data itself stays as it was (set it with [`MainContext::set_data`]
    /// to change it). A state load hands it back as the plugin data, to
    /// [`Dsp::prepare_data`](crate::Dsp::prepare_data) and the editor. Binary data goes in
    /// as [`data::bytes_value`](crate::data::bytes_value).
    fn save(&mut self, data: &mut crate::DataMap, context: &mut MainContext<'_>) {
        let _ = (data, context);
    }

    /// `[main-thread]` Items the plugin adds to a host's context menu (VST3 hosts' menus
    /// for a parameter or the editor, CLAP's context menu). With `[midi] learn` on, Nova's
    /// own MIDI learn items for a parameter come first. Action IDs are the plugin's own,
    /// below `0x8000_0000` (Nova's items use the rest).
    fn context_menu(&mut self, target: ContextMenuTarget, items: &mut Vec<ContextMenuItem>) {
        let _ = (target, items);
    }

    /// `[main-thread]` The user picked one of the plugin's own items.
    fn context_menu_action(
        &mut self,
        target: ContextMenuTarget,
        action_id: u32,
        context: &mut MainContext<'_>,
    ) {
        let _ = (target, action_id, context);
    }
}

/// What the main-thread side can see and do. Every call is real-time safe for the other
/// side: queues and atomics only.
pub struct MainContext<'a> {
    pub(crate) to_dsp: &'a SpscRing<Message>,
    pub(crate) to_editor: &'a parking_lot::Mutex<VecDeque<Message>>,
    pub(crate) params: &'a nova_params::ParamStore,
    pub(crate) param_count: usize,
    pub(crate) sample_rate: f64,
    pub(crate) load: &'a crate::load::ProcessLoad,
    pub(crate) plugin_format: PluginFormat,
    pub(crate) wake: &'a dyn Fn(),
    pub(crate) host_automation: HostAutomation,
    pub(crate) bus_config_request: &'a std::sync::atomic::AtomicU32,
    pub(crate) bus_config: u32,
    pub(crate) bus_config_count: usize,
    /// Asks the host to switch an extra bus on or off ([`MainContext::request_aux_bus_active`]).
    pub(crate) request_aux_active: &'a dyn Fn(bool, usize, bool) -> bool,
    pub(crate) host_state: &'a dyn nova_plugin_api::HostState,
    pub(crate) track: Option<crate::TrackInfo>,
    pub(crate) midi_map: &'a crate::midi_map::MidiMap,
    pub(crate) midi_learn: bool,
    pub(crate) host_info_stale: &'a std::sync::atomic::AtomicBool,
    pub(crate) events: &'a parking_lot::Mutex<VecDeque<(String, serde_json::Value)>>,
    pub(crate) data: &'a parking_lot::Mutex<crate::DataMap>,
    pub(crate) pending_data: &'a parking_lot::Mutex<Option<crate::DataMap>>,
}

impl std::fmt::Debug for MainContext<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MainContext")
            .field("sample_rate", &self.sample_rate)
            .field("plugin_format", &self.plugin_format)
            .field("param_count", &self.param_count)
            .finish_non_exhaustive()
    }
}

/// The host's automation mode for this instance. VST3 hosts say it (`IAutomationState`).
/// CLAP hosts say it per parameter (param-indication): `read` while any parameter's
/// automation plays or the user overrides it, `write` while any records. AU has no such
/// mode, so there both flags stay false.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HostAutomation {
    /// The host plays automation back.
    pub read: bool,
    /// The host records parameter edits as automation.
    pub write: bool,
}

impl MainContext<'_> {
    /// Parameter `index`'s current plain value (`nova_generated::param_index`), as the
    /// host and the editor see it; 0 for an index out of range.
    pub fn param(&self, index: usize) -> f64 {
        if index < self.param_count {
            self.params.get_at(index)
        } else {
            0.0
        }
    }

    /// Sends a message to [`Dsp::message`](crate::Dsp::message), delivered at the start of
    /// the next block (the host is asked to wake a sleeping plugin). Returns false when
    /// the queue is full.
    pub fn send_to_dsp(&mut self, message: Message) -> bool {
        // A native editor may be sending from its own thread at the same moment.
        let sent = self.to_dsp.push_waiting(message);
        if sent {
            (self.wake)();
        }
        sent
    }

    /// Asks the plugin for its parameter names ([`Dsp::param_name`](crate::Dsp::param_name)),
    /// note names and controller pages again after this callback, telling the host about
    /// any that changed: for ones that follow a parameter the host automates.
    pub fn refresh_host_info(&mut self) {
        self.host_info_stale
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// Sends a message to the editor, as [`Block::send_to_editor`](crate::Block::send_to_editor)
    /// does (`useMessage` there), with its next update. Returns false when the editor
    /// hasn't taken the last [`MAIN_TO_EDITOR_CAPACITY`].
    pub fn send_to_editor(&mut self, message: Message) -> bool {
        let mut queue = self.to_editor.lock();
        if queue.len() >= MAIN_TO_EDITOR_CAPACITY {
            return false;
        }
        queue.push_back(message);
        true
    }

    /// The plugin data (`DataMap`) as it is now: the editor's, a state load's, or what
    /// [`set_data`](Self::set_data) set in this callback.
    pub fn data(&self) -> crate::DataMap {
        match &*self.pending_data.lock() {
            Some(pending) => pending.clone(),
            None => self.data.lock().clone(),
        }
    }

    /// Replaces the plugin data, when this callback returns: it's saved with the session,
    /// prepared for the DSP ([`Dsp::prepare_data`](crate::Dsp::prepare_data)), sent to an
    /// open editor, and the host hears the project changed. A DSP's results reach here
    /// with [`Block::send_to_main`](crate::Block::send_to_main).
    pub fn set_data(&mut self, data: crate::DataMap) {
        *self.pending_data.lock() = Some(data);
    }

    /// Sends `value` to the editor as a `name` event (`client.onEvent(name, ...)` in a web
    /// editor, `EditorContext::drain_events` in a
    /// native one) with its next update: a result [`MainThread::call`] couldn't answer at
    /// once. Events wait for an editor to open. Returns false when the editor hasn't taken
    /// the last [`MAIN_TO_EDITOR_CAPACITY`].
    pub fn emit(&mut self, name: &str, value: serde_json::Value) -> bool {
        let mut queue = self.events.lock();
        if queue.len() >= MAIN_TO_EDITOR_CAPACITY {
            return false;
        }
        queue.push_back((name.to_owned(), value));
        true
    }

    /// Waits for the next MIDI controller (from the host's MIDI, or a VST3 host's live
    /// controller) to move parameter `index` from then on, on that controller's channel
    /// (`[midi] learn`). False without learn or for an index out of range.
    pub fn learn_midi(&mut self, index: usize) -> bool {
        if !self.midi_learn || index >= self.param_count {
            return false;
        }
        self.midi_map.learn(Some(index));
        true
    }

    /// Stops waiting for a controller to learn.
    pub fn cancel_midi_learn(&mut self) {
        self.midi_map.learn(None);
    }

    /// The parameter waiting for a controller to learn, if one is.
    pub fn midi_learning(&self) -> Option<usize> {
        self.midi_map.learning()
    }

    /// Parameter `index` no longer follows a MIDI controller (`[midi] learn`).
    pub fn forget_midi(&mut self, index: usize) -> bool {
        if !self.midi_learn || index >= self.param_count {
            return false;
        }
        self.midi_map.forget(index);
        true
    }

    /// The controller that moves parameter `index`, if one does.
    pub fn midi_assignment(&self, index: usize) -> Option<MidiAssignment> {
        self.midi_map.assignment_of(index)
    }

    /// The active sample rate, `None` while the plugin is inactive.
    pub fn sample_rate(&self) -> Option<f64> {
        (self.sample_rate > 0.0).then_some(self.sample_rate)
    }

    /// The smoothed processing load, 0..=1 of the real time each block represents (see
    /// [`nova_dsp::LoadMeasurer`]).
    pub fn cpu_load(&self) -> f64 {
        self.load.load()
    }

    /// Blocks that took longer than the audio they produced, since activation.
    pub fn overruns(&self) -> u32 {
        self.load.overruns()
    }

    /// The host's track (name, colour, channel count), when the host says (CLAP
    /// track-info, VST3 `IInfoListener`). Re-read whenever the host reports a change.
    pub fn track(&self) -> Option<&crate::TrackInfo> {
        self.track.as_ref()
    }

    /// The format the plugin runs in.
    pub fn plugin_format(&self) -> PluginFormat {
        self.plugin_format
    }

    /// The host's automation mode, as of this call (VST3 and CLAP; see
    /// [`HostAutomation`]).
    pub fn host_automation(&self) -> HostAutomation {
        self.host_automation
    }

    /// The selected `[audio] bus_configs` entry (0, the default, without any).
    pub fn bus_config(&self) -> usize {
        self.bus_config as usize
    }

    /// Asks for `[audio] bus_configs` entry `index`: the plugin changes its own ports.
    /// Nova applies it while the plugin is inactive and asks the host to re-read the ports
    /// (CLAP audio-ports rescan; VST3 `kIoChanged`, AU notifications through the wrappers).
    /// While active it first asks the host for a restart. A host that can't change the
    /// port list keeps the current set (an AU stays as it is until it is uninitialized).
    /// Returns false for an index out of range. The latest request wins.
    pub fn request_bus_config(&mut self, index: usize) -> bool {
        if index >= self.bus_config_count {
            return false;
        }
        self.bus_config_request
            .store(index as u32 + 1, Ordering::Release);
        true
    }

    /// Asks the host to switch extra bus `bus` of the inputs or outputs
    /// (`nova_generated::bus` order) on or off, as the user would on the track: a
    /// side-chain the plugin needs now. True when the host took the request (VST3
    /// `requestBusActivation`); the switch itself arrives as the host's always does
    /// ([`Block::is_aux_input_active`](crate::Block::is_aux_input_active)). False for a
    /// bus the selected bus set gives no port, and in CLAP, AU, AAX and the standalone,
    /// which have no such request (the standalone's buses follow its routing).
    pub fn request_aux_bus_active(&mut self, is_input: bool, bus: usize, active: bool) -> bool {
        (self.request_aux_active)(is_input, bus, active)
    }

    /// Shows how far work the user started is, 0 to 1 (clamped), where the host shows
    /// progress (VST3 `IProgress`); `None` when it's over. For a
    /// [`Job`](crate::threads::Job): report its
    /// [`progress`](crate::threads::Job::progress) from [`MainThread::idle`], and `None`
    /// once it finished. Hosts without progress show nothing.
    pub fn report_progress(&mut self, fraction: Option<f32>) {
        let fraction = fraction.map(|fraction| {
            if fraction.is_nan() {
                0.0
            } else {
                f64::from(fraction.clamp(0.0, 1.0))
            }
        });
        self.host_state
            .progress(nova_plugin_api::ProgressKind::Task, fraction);
    }
}

#[cfg(all(test, any(feature = "editor", feature = "native-editor")))]
mod tests;
