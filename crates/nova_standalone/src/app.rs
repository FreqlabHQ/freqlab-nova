//! The standalone's main-thread state: the plugin instance, its audio stream and MIDI ports,
//! the settings, the editor. The platform layer calls [`App::tick`] every 10 ms and forwards
//! the user's actions.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use nova_format_runtime::{attach_editor, create_editor, host_scale_is_refused};
use nova_midi_device::MidiDeviceEvent;
use nova_plugin_api::{
    DetectedHost, EntryContext, GuiSize, HostContext, HostFamily, HostWindow, InactiveProcessor,
    LoadedFormat, PluginDescriptor, PluginEntry, PluginGuiExtension, PluginInstance,
    PluginInstanceContext, State, SystemContext, TransportRequest,
};

use crate::engine::{EngineFaults, EngineShared, PortLayout};
use crate::host::{HostProxy, Restart};
use crate::midi::MidiRouter;
use crate::options::LaunchOptions;
use crate::settings::{Endpoint, Settings, SettingsError, SettingsStore};
use crate::transport::TransportControl;

mod audio;

use audio::Audio;

/// Build-time settings, filled by `nova_plugin::export_entry!` from `nova build`.
#[derive(Debug, Clone, Copy)]
pub struct StandaloneConfig {
    /// The plugin of the bundle this app hosts; `None` for the first.
    pub plugin_id: Option<&'static str>,
    /// plugin.toml `standalone_audio_input`: the app opens an input device (and asks for
    /// the microphone) only when this is on and the plugin has audio inputs.
    pub audio_input: bool,
}

/// Why the app couldn't start.
#[derive(Debug)]
#[non_exhaustive]
pub enum StartError {
    /// The plugin with this ID isn't in the binary, or its factory wouldn't create it.
    NoPlugin(String),
    /// The plugin's entry, factory or processor failed to start.
    Plugin(String),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StartError::NoPlugin(id) => write!(f, "this app's plugin ({id}) isn't in its binary"),
            StartError::Plugin(error) => write!(f, "the plugin failed to start: {error}"),
        }
    }
}

impl std::error::Error for StartError {}

/// What a tick asks of the platform layer.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TickOutcome {
    /// Resize the editor's window to this content size.
    pub resize: Option<GuiSize>,
}

/// `--report-param`: what to print once, about a second into a `--no-audio` run.
struct Report {
    params: Vec<String>,
    after_blocks: u64,
    done: bool,
}

/// The standalone app. Made, driven and shut down on the main thread.
pub struct App {
    /// The plugin this app hosts.
    pub descriptor: PluginDescriptor,
    /// The parsed command line.
    pub options: LaunchOptions,
    config: StandaloneConfig,
    store: Option<SettingsStore>,
    /// The settings as chosen; saved with [`App::save_settings`].
    pub settings: Settings,
    instance: Option<Box<dyn PluginInstance>>,
    inactive: Option<Box<dyn InactiveProcessor>>,
    host: Arc<HostProxy>,
    layout: PortLayout,
    /// What the main thread shares with the audio engine: the processor's slot, fault
    /// latch and counters.
    pub shared: Arc<EngineShared>,
    /// The engine's transport.
    pub transport: Arc<TransportControl>,
    audio: Audio,
    /// The MIDI ports, wanted and open.
    pub midi: MidiRouter,
    midi_events: Receiver<MidiDeviceEvent>,
    /// The MIDI API's hot-plug listener; `None` when it has none, and ports are polled.
    midi_watch: Option<Box<dyn std::any::Any + Send>>,
    midi_polled: Instant,
    gui: Option<Arc<dyn PluginGuiExtension>>,
    gui_open: bool,
    report: Option<Report>,
    /// The plugin's state as created, for File > Reset.
    default_state: Option<Vec<u8>>,
    /// When the plugin last said its state changed, until it's saved.
    dirty_since: Option<Instant>,
    /// The audio and MIDI threads' fault counts as last logged, and when.
    logged_faults: (EngineFaults, Instant),
    _log: Option<nova_log::StandaloneLogRuntime>,
}

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App")
            .field("plugin", &self.descriptor.id)
            .field("options", &self.options)
            .field("settings", &self.settings)
            .field("layout", &self.layout)
            .field("stream", &self.stream_info())
            .field("gui_open", &self.gui_open)
            .field("midi", &self.midi)
            .finish_non_exhaustive()
    }
}

/// How often the platform's loop runs [`App::tick`].
pub(crate) const TICK: Duration = Duration::from_millis(10);
/// The window's content size when the plugin has no editor, or its editor reports none.
pub(crate) const EMPTY_SIZE: GuiSize = GuiSize {
    width: 640,
    height: 480,
};
/// How often MIDI ports are listed again on APIs without hot-plug notifications.
const MIDI_POLL: Duration = Duration::from_secs(2);
/// The least time between two log lines about the engine's faults, which can grow every
/// block.
const FAULT_LOG_INTERVAL: Duration = Duration::from_secs(1);
/// How long after the plugin's state changes it is saved, so a crash loses little.
const AUTOSAVE_DELAY: Duration = Duration::from_secs(5);

impl App {
    /// Creates the plugin `config` names from `entry`, with the saved settings and `options`.
    /// Audio and MIDI start with [`App::start`].
    ///
    /// # Errors
    ///
    /// - [`StartError::Plugin`] when the entry's `init` fails, it has no plugin factory, or
    ///   the plugin's processor fails to initialise;
    /// - [`StartError::NoPlugin`] when the factory has no plugin `config` names (or none
    ///   at all), or won't create it.
    pub fn new(
        entry: &'static dyn PluginEntry,
        config: StandaloneConfig,
        options: LaunchOptions,
    ) -> Result<Self, StartError> {
        let log = entry.log_config().map(nova_log::configure_standalone);
        entry
            .init(EntryContext { plugin_path: None })
            .map_err(|error| StartError::Plugin(error.to_string()))?;
        let factory = entry
            .plugin_factory()
            .ok_or_else(|| StartError::Plugin("no plugin factory".into()))?;
        let descriptor = (0..factory.plugin_count())
            .filter_map(|index| factory.plugin_descriptor(index))
            .find(|descriptor| config.plugin_id.is_none_or(|id| id == descriptor.id))
            .ok_or_else(|| StartError::NoPlugin(config.plugin_id.unwrap_or("?").to_string()))?;

        let store = SettingsStore::for_plugin(descriptor.id);
        let settings = match store.as_ref().map(SettingsStore::load) {
            Some(Ok(Some(settings))) => settings,
            Some(Ok(None)) | None => Settings::default(),
            Some(Err(error)) => {
                log::warn!("standalone settings not read: {error}");
                Settings::default()
            }
        };

        let host = Arc::new(HostProxy::default());
        let shared = Arc::new(EngineShared::new(settings.mute_input));
        let (host_context, _) = HostContext::new(
            DetectedHost {
                display_name: format!("{} Standalone", descriptor.name),
                process_name: std::env::args().next().unwrap_or_default(),
                process_path: std::env::current_exe()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default(),
                family: HostFamily::Unknown,
                version: None,
            },
            LoadedFormat::Standalone,
            SystemContext::detect(),
        );
        let context = PluginInstanceContext {
            host_params: host.clone(),
            host_state: host.clone(),
            host_audio_ports: host.clone(),
            host_note_ports: host.clone(),
            host_lifecycle: host.clone(),
            host_gui: host.clone(),
            host_run_loop: host.clone(),
            host_context,
            format: LoadedFormat::Standalone,
            processor_fault: shared.fault.fault(),
        };
        let mut instance = factory
            .create_plugin(descriptor.id, context)
            .ok_or_else(|| StartError::NoPlugin(descriptor.id.to_string()))?;
        let inactive = instance
            .initialize_processor()
            .map_err(|error| StartError::Plugin(error.to_string()))?;
        instance.host_extensions_ready();

        let default_state = instance.state().and_then(|state| {
            state
                .save_state()
                .inspect_err(|error| {
                    log::warn!(
                        "the plugin's starting state wasn't read, so File > Reset has \
                         nothing to go back to: {error}"
                    );
                })
                .ok()
                .map(|prepared| prepared.state.bytes)
        });
        let saved = store.as_ref().and_then(|store| {
            store.load_state().unwrap_or_else(|error| {
                log::warn!("the last session's plugin state wasn't read: {error}");
                None
            })
        });
        if let Some(saved) = saved
            && let Some(state) = instance.state()
            && let Err(error) = state.restore_state(State { bytes: saved })
        {
            log::warn!("the last session's plugin state didn't load: {error}");
        }

        let layout = port_layout(instance.as_ref());
        let mut settings = settings;
        apply_transport_options(&mut settings, &options);
        let transport = Arc::new(TransportControl::new(
            settings.tempo,
            settings.time_signature,
            !options.stopped,
        ));

        let (midi_sender, midi_events) = channel();
        let midi_backend = match nova_midi_device::platform_backend(descriptor.name) {
            Ok(backend) => Some(backend),
            Err(error) => {
                log::warn!("MIDI is off: {error}");
                None
            }
        };
        let midi_watch = midi_backend.as_ref().and_then(|backend| {
            backend
                .watch(Arc::new(move |event| {
                    let _ = midi_sender.send(event);
                }))
                .unwrap_or_else(|error| {
                    log::warn!("MIDI ports won't be watched: {error}");
                    None
                })
        });
        let (midi, engine_midi) = MidiRouter::new(midi_backend);

        let report = (options.no_audio && !options.report_params.is_empty()).then(|| Report {
            params: options.report_params.clone(),
            after_blocks: 0,
            done: false,
        });
        Ok(Self {
            gui: instance.gui(),
            descriptor,
            options,
            config,
            store,
            settings,
            instance: Some(instance),
            inactive: Some(inactive),
            host,
            layout,
            shared,
            transport,
            audio: Audio::new(engine_midi),
            midi,
            midi_events,
            midi_watch,
            midi_polled: Instant::now(),
            gui_open: false,
            report,
            default_state,
            dirty_since: None,
            logged_faults: (EngineFaults::default(), Instant::now()),
            _log: log,
        })
    }

    /// The plugin's audio ports, by channel count.
    pub fn layout(&self) -> &PortLayout {
        &self.layout
    }

    /// Whether the app opens audio input for this plugin.
    pub fn takes_audio_input(&self) -> bool {
        self.config.audio_input && self.layout.input_channels() > 0
    }

    /// Opens the MIDI ports and the audio stream.
    pub fn start(&mut self) {
        let (inputs, outputs) =
            if self.options.midi_inputs.is_empty() && self.options.midi_outputs.is_empty() {
                (
                    self.settings.midi_inputs.clone(),
                    self.settings.midi_outputs.clone(),
                )
            } else {
                let named = |names: &[String]| {
                    names
                        .iter()
                        .map(|name| Endpoint {
                            id: String::new(),
                            name: name.clone(),
                        })
                        .collect()
                };
                (
                    named(&self.options.midi_inputs),
                    named(&self.options.midi_outputs),
                )
            };
        self.midi.set_wanted(inputs, outputs);
        self.start_audio();
    }

    /// Main-thread work, every 10 ms tick: the plugin's callbacks and restarts, device and port
    /// changes, transport requests, `--report-param`.
    pub fn tick(&mut self) -> TickOutcome {
        if self.host.take_callback()
            && let Some(instance) = self.instance.as_mut()
        {
            instance.on_main_thread();
        }
        if let Some(restart) = self.host.take_restart() {
            if restart == Restart::Ports {
                self.layout = self
                    .instance
                    .as_deref()
                    .map(port_layout)
                    .unwrap_or_default();
            }
            self.restart_audio();
        }
        for request in self.host.take_transport_requests() {
            self.transport_request(request);
        }

        self.handle_device_events();
        self.stop_after_a_processor_fault();
        self.log_engine_faults();

        let mut ports_changed = false;
        while self.midi_events.try_recv().is_ok() {
            ports_changed = true;
        }
        if ports_changed || (self.midi_watch.is_none() && self.midi_polled.elapsed() >= MIDI_POLL) {
            self.midi_polled = Instant::now();
            self.midi.connect();
        }

        if self.host.take_dirty() && self.dirty_since.is_none() {
            self.dirty_since = Some(Instant::now());
        }
        if self
            .dirty_since
            .is_some_and(|since| since.elapsed() >= AUTOSAVE_DELAY)
        {
            self.dirty_since = None;
            self.save_plugin_state();
        }

        self.report_if_due();
        TickOutcome {
            resize: self.host.take_resize(),
        }
    }

    fn transport_request(&mut self, request: TransportRequest) {
        let transport = &self.transport;
        match request {
            TransportRequest::Start => {
                transport.rewind();
                transport.set_playing(true);
            }
            TransportRequest::Stop => {
                transport.set_playing(false);
                transport.rewind();
            }
            TransportRequest::Continue => transport.set_playing(true),
            TransportRequest::Pause => transport.set_playing(false),
            TransportRequest::TogglePlay => transport.set_playing(!transport.is_playing()),
            // Refused by `HostProxy::request_transport`.
            _ => {}
        }
    }

    /// Logs what the audio and MIDI threads counted and could not say themselves, when a
    /// count has grown.
    fn log_engine_faults(&mut self) {
        let mut faults = self.shared.faults();
        // Input is dropped on either side of the queue to the engine: by a port's thread
        // when the queue is full, by the engine when a block is.
        faults.midi_dropped += self.midi.input_dropped();
        let (logged, at) = self.logged_faults;
        if faults == logged || at.elapsed() < FAULT_LOG_INTERVAL {
            return;
        }
        self.logged_faults = (faults, Instant::now());
        log::warn!(
            "audio engine so far: {} blocks refused, {} blocks the plugin failed, \
             {} MIDI input and {} MIDI output messages dropped",
            faults.blocks_refused,
            faults.process_errors,
            faults.midi_dropped,
            faults.midi_out_dropped,
        );
    }

    /// `--report-param`'s lines. Their wording is an interface: tests and scripts read them.
    fn report_if_due(&mut self) {
        let Some(report) = self.report.as_mut() else {
            return;
        };
        let blocks = self
            .shared
            .blocks
            .load(std::sync::atomic::Ordering::Relaxed);
        if report.done || report.after_blocks == 0 || blocks < report.after_blocks {
            return;
        }
        report.done = true;
        let wanted_params = report.params.clone();
        let Some(info) = self.stream_info() else {
            return;
        };
        let (numerator, denominator) = self.transport.time_signature();
        let mut text = format!(
            "no audio device: {blocks} blocks processed at {} Hz, {} frames a block\ntransport: {} bpm {numerator}/{denominator} {}\n",
            info.sample_rate,
            info.period,
            self.transport.tempo(),
            if self.transport.is_playing() {
                "playing"
            } else {
                "stopped"
            },
        );
        if let Some(instance) = self.instance.as_ref() {
            let params = instance.params();
            for wanted in &wanted_params {
                let found = (0..params.count())
                    .filter_map(|index| params.get_info(index))
                    .find(|info| &info.name == wanted)
                    .and_then(|info| {
                        let value = params.get_value(info.id).ok()?;
                        let shown = params
                            .value_to_text(info.id, value)
                            .unwrap_or_else(|_| format!("{value}"));
                        Some(format!("parameter \"{}\" = {shown}\n", info.name))
                    });
                text.push_str(
                    &found.unwrap_or_else(|| format!("parameter \"{wanted}\" not found\n")),
                );
            }
        }
        use std::io::Write;
        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(text.as_bytes());
        let _ = stdout.flush();
    }

    /// Linux: waits up to `timeout` for the plugin's registered file descriptors, then
    /// serves those that are ready and the timers that are due. True when it waited;
    /// elsewhere the platform's run loop serves the plugin, and this returns false at once.
    pub fn plugin_run_loop(&mut self, timeout: Duration) -> bool {
        #[cfg(target_os = "linux")]
        {
            use nova_plugin_api::PosixFdFlags;
            let now = Instant::now();
            let timeout = self
                .host
                .next_timer_in(now)
                .map_or(timeout, |next| next.min(timeout));
            let fds = self.host.fds();
            let mut polled: Vec<libc::pollfd> = fds
                .iter()
                .map(|&(fd, flags)| libc::pollfd {
                    fd,
                    events: (if flags.contains(PosixFdFlags::READ) {
                        libc::POLLIN
                    } else {
                        0
                    }) | (if flags.contains(PosixFdFlags::WRITE) {
                        libc::POLLOUT
                    } else {
                        0
                    }),
                    revents: 0,
                })
                .collect();
            // SAFETY: an array of `polled.len()` pollfds.
            let ready = unsafe {
                libc::poll(
                    polled.as_mut_ptr(),
                    polled.len() as libc::nfds_t,
                    timeout.as_millis() as i32,
                )
            };
            let Some(instance) = self.instance.as_ref() else {
                return true;
            };
            if ready > 0
                && let Some(handler) = instance.posix_fd_support()
            {
                for pollfd in polled.iter().filter(|pollfd| pollfd.revents != 0) {
                    let mut flags = PosixFdFlags::empty();
                    if pollfd.revents & libc::POLLIN != 0 {
                        flags = flags.union(PosixFdFlags::READ);
                    }
                    if pollfd.revents & libc::POLLOUT != 0 {
                        flags = flags.union(PosixFdFlags::WRITE);
                    }
                    if pollfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                        flags = flags.union(PosixFdFlags::ERROR);
                    }
                    handler.on_fd(pollfd.fd, flags);
                    // The plugin closed it without unregistering it. `poll` answers at
                    // once for it every time: left in, the wait would become a spin.
                    if pollfd.revents & libc::POLLNVAL != 0 {
                        log::warn!(
                            "the plugin's file descriptor {} is closed; no longer watched",
                            pollfd.fd
                        );
                        self.host.forget_fd(pollfd.fd);
                    }
                }
            }
            if let Some(handler) = instance.timer_support() {
                for id in self.host.due_timers(Instant::now()) {
                    handler.on_timer(id);
                }
            }
            true
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = timeout;
            false
        }
    }

    /// Creates the editor in `parent` and returns its size; `None` when the plugin has no
    /// editor for this platform. `--dpi-scale` applies on top of the system's scale.
    pub fn open_editor(&mut self, parent: HostWindow) -> Option<GuiSize> {
        let gui = self.gui.clone()?;
        create_editor("standalone", gui.as_ref()).ok()?;
        let main = gui.main_thread();
        if let Some(scale) = self.options.dpi_scale {
            // An editor is given no scale where the system scales its view itself.
            if host_scale_is_refused() {
                log::warn!("--dpi-scale has no effect on this system, which scales the editor");
            } else if let Err(error) = main.set_scale(scale) {
                log::warn!("the editor refused --dpi-scale {scale}: {error}");
            }
        }
        let size = gui.query().get_size().unwrap_or(EMPTY_SIZE);
        // The window is made to the editor's size, so the editor is not sized to it.
        if attach_editor("standalone", gui.as_ref(), parent, |_| None).is_err() {
            main.destroy();
            return None;
        }
        self.gui_open = true;
        Some(size)
    }

    /// Whether the editor is open and lets the user resize its window.
    pub fn editor_can_resize(&self) -> bool {
        self.gui_open
            && self
                .gui
                .as_ref()
                .is_some_and(|gui| gui.query().can_resize())
    }

    /// The window's content was resized to `size` by the user: the size the editor takes
    /// (the window snaps to it when it differs).
    pub fn editor_resized(&mut self, size: GuiSize) -> Option<GuiSize> {
        let gui = self.gui.as_ref().filter(|_| self.gui_open)?;
        if !gui.query().can_resize() {
            return gui.query().get_size().ok();
        }
        let size = gui.query().adjust_size(size).unwrap_or(size);
        match gui.main_thread().set_size(size) {
            Ok(()) => Some(size),
            Err(error) => {
                log::debug!("the editor refused {}x{}: {error}", size.width, size.height);
                gui.query().get_size().ok()
            }
        }
    }

    /// Hides and destroys the editor, if open.
    pub fn close_editor(&mut self) {
        if let Some(gui) = self.gui.as_ref().filter(|_| self.gui_open) {
            let _ = gui.main_thread().hide();
            gui.main_thread().destroy();
        }
        self.gui_open = false;
    }

    /// The plugin's state now; `Ok(None)` for a plugin that keeps none.
    ///
    /// # Errors
    ///
    /// The plugin's error, as text, when it fails to save its state.
    pub fn plugin_state(&self) -> Result<Option<Vec<u8>>, String> {
        let Some(state) = self.instance.as_ref().and_then(|instance| instance.state()) else {
            return Ok(None);
        };
        state
            .save_state()
            .map(|prepared| Some(prepared.state.bytes))
            .map_err(|error| error.to_string())
    }

    /// Restores the plugin's state from `bytes`, as [`App::plugin_state`] gave them.
    ///
    /// # Errors
    ///
    /// A message when the plugin keeps no state, or the plugin's error, as text, when it
    /// refuses `bytes`.
    pub fn load_plugin_state(&self, bytes: Vec<u8>) -> Result<(), String> {
        let state = self
            .instance
            .as_ref()
            .and_then(|instance| instance.state())
            .ok_or("the plugin keeps no state")?;
        state
            .restore_state(State { bytes })
            .map_err(|error| error.to_string())
    }

    /// File > Reset: the state the plugin had when it was created.
    ///
    /// # Errors
    ///
    /// A message when there is no starting state (the plugin keeps none, or it couldn't
    /// be read at creation), or the plugin's error, as text, when it refuses it.
    pub fn reset_plugin_state(&self) -> Result<(), String> {
        let state = self
            .default_state
            .clone()
            .ok_or("the plugin keeps no state")?;
        self.load_plugin_state(state)
    }

    fn save_plugin_state(&self) {
        let Some(store) = self.store.as_ref() else {
            return;
        };
        let saved = match self.plugin_state() {
            Ok(Some(state)) => store.save_state(&state).map_err(|error| error.to_string()),
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        };
        if let Err(error) = saved {
            log::warn!("the plugin's state wasn't saved: {error}");
        }
    }

    /// Mutes (or unmutes) the plugin's audio input from the next block, and saves it.
    pub fn set_mute_input(&mut self, mute: bool) {
        self.settings.mute_input = mute;
        self.shared
            .mute_input
            .store(mute, std::sync::atomic::Ordering::Relaxed);
        self.save_settings();
    }

    /// Saves the settings, with the transport's tempo and time signature. A failure is
    /// logged.
    pub fn save_settings(&mut self) {
        self.settings.tempo = self.transport.tempo();
        self.settings.time_signature = self.transport.time_signature();
        match self.store.as_ref().map(|store| store.save(&self.settings)) {
            Some(Ok(())) | None => {}
            // Said when the file was read, at launch.
            Some(Err(SettingsError::NewerVersion(_))) => {}
            Some(Err(error)) => log::warn!("standalone settings not saved: {error}"),
        }
    }

    /// Saves everything and tears the plugin down. Call once, as the app quits.
    pub fn shutdown(&mut self) {
        self.save_settings();
        self.close_editor();
        self.stop_audio();
        self.save_plugin_state();
        drop(self.inactive.take());
        if let Some(mut instance) = self.instance.take() {
            instance.destroy();
        }
        // No `entry.deinit()`: it waits for the plugin's background workers so a host can
        // unload the library, and here the plugin is the program, which is exiting.
    }
}

fn port_layout(instance: &dyn PluginInstance) -> PortLayout {
    let Some(ports) = instance.audio_ports() else {
        return PortLayout::default();
    };
    let channels = |is_input| {
        (0..ports.audio_port_count(is_input))
            .filter_map(|index| ports.audio_port_info(index, is_input))
            .map(|info| info.channel_count)
            .collect()
    };
    PortLayout {
        inputs: channels(true),
        outputs: channels(false),
    }
}

/// `--tempo` and `--timesig` override the saved transport, and are saved as the settings
/// page would save them.
fn apply_transport_options(settings: &mut Settings, options: &LaunchOptions) {
    if let Some(tempo) = options.tempo {
        settings.tempo = tempo;
    }
    if let Some(time_signature) = options.time_signature {
        settings.time_signature = time_signature;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_flags_override_the_saved_transport() {
        let mut settings = Settings {
            tempo: 100.0,
            ..Settings::default()
        };
        apply_transport_options(&mut settings, &LaunchOptions::default());
        assert_eq!(settings.tempo, 100.0);
        let options = LaunchOptions {
            tempo: Some(90.0),
            time_signature: Some((3, 4)),
            ..LaunchOptions::default()
        };
        apply_transport_options(&mut settings, &options);
        assert_eq!((settings.tempo, settings.time_signature), (90.0, (3, 4)));
    }
}
