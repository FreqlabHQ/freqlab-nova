//! The audio side of the app: the API and its devices, the stream, and the plugin's
//! activation at the stream's rate and period.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use nova_audio_device::{
    AudioApi, AudioBackend, DeviceEvent, DeviceInfo, ShareMode, Stream, StreamConfig, StreamInfo,
    Watch, downcast_callback,
};
use nova_plugin_api::{ActivateContext, NoteDialects, PluginInstance, ProcessMode, SampleFormat};

use super::App;
use crate::engine::{Engine, EngineMidi, NoteOutput, max_block};
use crate::settings::{Endpoint, find_device, find_device_by_text};

pub(super) struct Audio {
    backend: Option<Box<dyn AudioBackend>>,
    stream: Option<Box<dyn Stream>>,
    /// How many streams were opened: the number of the open one, or of the last.
    stream_number: u64,
    /// The MIDI queues while no engine holds them.
    idle_midi: Option<EngineMidi>,
    events: Receiver<SourcedEvent>,
    sender: Sender<SourcedEvent>,
    /// The API's hot-plug listener, replaced with the API.
    watch: Option<Box<dyn Watch>>,
    /// Why the last start failed, for the settings page and the log.
    last_error: Option<String>,
    /// When to try again after a device was lost or none was there.
    retry_at: Option<Instant>,
    /// The API's devices, listed again after a hot-plug notification.
    devices: Option<Vec<DeviceInfo>>,
    /// The stream runs on a stand-in for a chosen device that isn't there: the choice is
    /// kept, and the stream moves back when the device returns.
    on_stand_in: bool,
}

/// A device event and the stream it is about, by number; `None` from the hot-plug listener.
type SourcedEvent = (Option<u64>, DeviceEvent);

/// Whether an event is about a stream that has closed since: the API's threads can still
/// deliver one after `close`, and it says nothing about the stream open now.
fn outlived_its_stream(source: Option<u64>, open: Option<u64>) -> bool {
    source.is_some() && source != open
}

/// How soon a lost or missing audio device is looked for again.
const AUDIO_RETRY: Duration = Duration::from_secs(2);

/// What the private device that joins a separate input and output is called (CoreAudio).
const JOINED_DEVICE_NAME: &str = "Nova Standalone";

impl Audio {
    pub(super) fn new(midi: EngineMidi) -> Self {
        let (sender, events) = channel();
        Self {
            backend: None,
            stream: None,
            stream_number: 0,
            idle_midi: Some(midi),
            events,
            sender,
            watch: None,
            last_error: None,
            retry_at: None,
            devices: None,
            on_stand_in: false,
        }
    }
}

impl App {
    /// What the audio API reported since the last tick: a lost device closes the stream
    /// and is looked for again; a restart reopens it; a hot-plug lists the devices again,
    /// and moves the stream back to a chosen device that returned.
    pub(super) fn handle_device_events(&mut self) {
        let mut devices_changed = false;
        while let Ok((source, event)) = self.audio.events.try_recv() {
            let open = self.audio.stream.as_ref().map(|_| self.audio.stream_number);
            if outlived_its_stream(source, open) {
                log::debug!("audio device event from a closed stream ignored: {event:?}");
                continue;
            }
            match event {
                DeviceEvent::DeviceLost(id) => {
                    log::warn!("audio device {id} is gone");
                    self.stop_audio();
                    self.fail_audio(format!("the audio device {id} was disconnected"));
                }
                DeviceEvent::RestartNeeded(reason) => {
                    log::info!("restarting audio: {reason}");
                    self.restart_audio();
                }
                DeviceEvent::CallbackFailed => {
                    // The engine itself panicked around the plugin (the plugin's own panics
                    // stop at the engine's latch): the device plays silence and the
                    // callback is not called again.
                    log::error!("the audio engine failed; audio is stopped");
                    self.stop_audio();
                    self.audio.last_error = Some("the audio engine failed".to_string());
                    self.audio.retry_at = None;
                }
                DeviceEvent::DevicesChanged | DeviceEvent::DefaultDeviceChanged => {
                    self.audio.devices = None;
                    devices_changed = true;
                }
                other => log::debug!("audio device event not handled: {other:?}"),
            }
        }
        if devices_changed && self.audio.on_stand_in && self.chosen_devices_returned() {
            log::info!("the chosen audio device is back");
            self.restart_audio();
        }
        let retry_due = self.audio.retry_at.is_some_and(|at| Instant::now() >= at);
        if self.audio.stream.is_none() && (devices_changed || retry_due) {
            self.audio.retry_at = None;
            self.start_audio();
        }
    }

    /// The audio API this run uses: `--no-audio`, `--audio-api`, the saved one, or the
    /// platform's default.
    fn chosen_api(&self) -> AudioApi {
        if self.options.no_audio {
            return AudioApi::Null;
        }
        let available = AudioApi::available();
        let named = self
            .options
            .audio_api
            .as_deref()
            .or(Some(self.settings.audio_api.as_str()).filter(|id| !id.is_empty()));
        match named.and_then(AudioApi::from_id) {
            Some(api) if available.contains(&api) => api,
            Some(api) => {
                log::warn!(
                    "{} isn't available here; using {}",
                    api.display_name(),
                    available[0].display_name()
                );
                available[0]
            }
            None => available[0],
        }
    }

    /// Opens the stream and activates the plugin at its rate and period. A failure leaves
    /// the plugin inactive and is kept for the settings page; a missing device is looked
    /// for again after `AUDIO_RETRY`.
    pub fn start_audio(&mut self) {
        if self.audio.stream.is_some() {
            return;
        }
        let api = self.chosen_api();
        if self
            .audio
            .backend
            .as_ref()
            .is_none_or(|backend| backend.api() != api)
        {
            self.audio.watch = None;
            self.audio.devices = None;
            self.audio.backend = match nova_audio_device::backend(api) {
                Ok(backend) => Some(backend),
                Err(error) => {
                    self.fail_audio(error.to_string());
                    return;
                }
            };
            let sender = self.audio.sender.clone();
            self.audio.watch = self.audio.backend.as_ref().and_then(|backend| {
                backend
                    // The app is gone when the receiver is: nothing to tell.
                    .watch(Arc::new(move |event| {
                        let _ = sender.send((None, event));
                    }))
                    .unwrap_or_else(|error| {
                        log::warn!("audio devices won't be watched: {error}");
                        None
                    })
            });
        }
        // An API with no hot-plug notifications never says its list is stale.
        if self.audio.watch.is_none() {
            self.audio.devices = None;
        }
        let (config, stand_in) = match self.stream_config() {
            Ok(chosen) => chosen,
            Err(error) => {
                self.fail_audio(error);
                return;
            }
        };
        let Some(backend) = self.audio.backend.as_ref() else {
            return;
        };
        // Always set between streams: `stop_audio` puts the queues back or makes new ones.
        let Some(midi) = self.audio.idle_midi.take() else {
            return;
        };
        let engine = Engine::new(
            self.shared.clone(),
            self.transport.clone(),
            self.layout.clone(),
            midi,
        )
        .with_note_output(self.note_output());
        self.audio.stream_number += 1;
        let number = self.audio.stream_number;
        let sender = self.audio.sender.clone();
        let events = Arc::new(move |event| {
            let _ = sender.send((Some(number), event));
        });
        let stream = match backend.open(&config, Box::new(engine), events) {
            Ok(stream) => stream,
            Err((error, callback)) => {
                self.audio.idle_midi = Some(match downcast_callback::<Engine>(callback) {
                    Some(engine) => engine.into_midi(),
                    None => self.midi.replace_queues(),
                });
                self.fail_audio(error.to_string());
                return;
            }
        };
        let info = stream.info().clone();
        self.audio.stream = Some(stream);
        self.audio.on_stand_in = stand_in;
        if let Err(error) = self.activate(&info) {
            self.stop_audio();
            self.fail_audio(format!("the plugin didn't activate: {error}"));
            return;
        }
        log::info!(
            "audio: {} at {} Hz, {} frames, {} in / {} out, plugin latency {} frames{}",
            api.display_name(),
            info.sample_rate,
            info.period,
            info.input_channels,
            info.output_channels,
            self.plugin_latency,
            if info.joined_devices {
                " (joined devices)"
            } else if info.unsynced_devices {
                " (input and output on separate clocks, not corrected)"
            } else {
                ""
            }
        );
        self.audio.last_error = None;
        self.audio.retry_at = None;
        self.remember_stream(api, &info);
        if let Some(report) = self.report.as_mut() {
            report.after_blocks = u64::from((info.sample_rate / info.period.max(1)).max(1));
        }
    }

    pub(super) fn fail_audio(&mut self, error: String) {
        log::warn!("audio didn't start: {error}");
        self.audio.last_error = Some(error);
        self.audio.retry_at = Some(Instant::now() + AUDIO_RETRY);
    }

    /// What to open: devices by flag, by saved choice, or the defaults; the rate and
    /// period likewise, snapped to what the output device takes. True with it when a
    /// chosen device isn't there and another stands in.
    fn stream_config(&mut self) -> Result<(StreamConfig, bool), String> {
        let rate_flag = self.options.sample_rate;
        let period_flag = self.options.period_size;
        if self.audio_api() == AudioApi::Null {
            let mut config =
                StreamConfig::new(rate_flag.unwrap_or(48_000), period_flag.unwrap_or(512));
            config.output_device = Some(nova_audio_device::NULL_DEVICE_ID.to_string());
            config.output_channels = self.layout.device_outputs().max(2);
            config.share_mode = ShareMode::Shared;
            return Ok((config, false));
        }
        // The list kept since the last device change: listing probes every device on
        // some APIs.
        let devices = self.listed_devices()?.to_vec();
        let has_output = |device: &DeviceInfo| device.output_channels > 0;
        let has_input = |device: &DeviceInfo| device.input_channels > 0;
        let mut stand_in = false;
        let mut pick = |flag: &Option<String>,
                        saved: &Option<Endpoint>,
                        side: &dyn Fn(&DeviceInfo) -> bool,
                        default: &dyn Fn(&DeviceInfo) -> bool| {
            let chosen = flag
                .as_deref()
                .and_then(|text| {
                    let found = find_device_by_text(&devices, text, side);
                    if found.is_none() {
                        log::warn!("no audio device \"{text}\"; using the saved or default one");
                    }
                    found
                })
                .or_else(|| {
                    saved
                        .as_ref()
                        .and_then(|saved| find_device(&devices, saved, side))
                });
            if chosen.is_none() && (flag.is_some() || saved.is_some()) {
                stand_in = true;
            }
            chosen
                .or_else(|| {
                    devices
                        .iter()
                        .find(|device| default(device) && side(device))
                })
                .or_else(|| devices.iter().find(|device| side(device)))
                .cloned()
        };
        let output = pick(
            &self.options.output_device,
            &self.settings.output_device,
            &has_output,
            &|d| d.is_default_output,
        );
        let input = if self.takes_audio_input() {
            pick(
                &self.options.input_device,
                &self.settings.input_device,
                &has_input,
                &|d| d.is_default_input,
            )
        } else {
            None
        };
        let Some(device) = output.as_ref().or(input.as_ref()) else {
            return Err("there is no audio device".into());
        };
        let wanted_rate = rate_flag
            .or(Some(self.settings.sample_rate).filter(|&rate| rate > 0))
            .unwrap_or(device.current_sample_rate.max(8_000));
        let sample_rate = device.closest_sample_rate(wanted_rate);
        let period = device.clamp_period(period_flag.unwrap_or(self.settings.period));
        let mut config = StreamConfig::new(sample_rate, period);
        config.input_device = input.as_ref().map(|device| device.id.clone());
        config.output_device = output.as_ref().map(|device| device.id.clone());
        config.input_channels = input.as_ref().map_or(0, |device| {
            self.layout.device_inputs().min(device.input_channels)
        });
        config.output_channels = output.as_ref().map_or(0, |device| {
            self.layout
                .device_outputs()
                .max(2)
                .min(device.output_channels)
        });
        config.share_mode = if self.settings.shared_mode {
            ShareMode::Shared
        } else {
            ShareMode::Exclusive
        };
        config.client_name = Some(JOINED_DEVICE_NAME.to_string());
        Ok((config, stand_in))
    }

    /// While a stand-in plays, whether the chosen devices are back (after devices changed).
    fn chosen_devices_returned(&mut self) -> bool {
        let Some(info) = self.stream_info().cloned() else {
            return false;
        };
        match self.stream_config() {
            Ok((config, stand_in)) => {
                !stand_in
                    && (config.output_device != info.output_device
                        || config.input_device != info.input_device)
            }
            Err(_) => false,
        }
    }

    fn activate(&mut self, info: &StreamInfo) -> Result<(), String> {
        self.apply_port_activation();
        // Before the processor reaches the audio thread, which is the one to read it.
        self.pass_workgroup();
        let inactive = self.inactive.take().ok_or("the plugin is already active")?;
        let instance = self.instance.as_mut().ok_or("the plugin is gone")?;
        match instance.activate(
            ActivateContext {
                sample_rate: f64::from(info.sample_rate),
                min_frames_count: 1,
                max_frames_count: max_block(info),
                process_mode: Some(ProcessMode::Realtime),
                sample_format: Some(SampleFormat::F32),
                host_tail: None,
            },
            inactive,
        ) {
            Ok(result) => {
                self.plugin_latency = instance
                    .latency()
                    .map_or(0, |latency| latency.latency_frames());
                // A new processor: the old one's fault no longer applies.
                self.shared.fault.rearm();
                // The engine picks it up at its next block.
                self.shared.processor.swap(Some(Box::new(result.processor)));
                Ok(())
            }
            Err(error) => {
                self.inactive = new_processor(instance.as_mut());
                Err(error.to_string())
            }
        }
    }

    /// Closes the stream and deactivates the plugin.
    pub fn stop_audio(&mut self) {
        let Some(stream) = self.audio.stream.take() else {
            return;
        };
        let callback = stream.close();
        let Some(mut engine) = downcast_callback::<Engine>(callback) else {
            // The device's thread could not be joined, and the engine went with it: the
            // processor it held and its ends of the MIDI queues are gone. A new processor
            // and new queues let the next stream start.
            log::error!("the audio stream didn't hand its engine back; starting afresh");
            self.audio.idle_midi = Some(self.midi.replace_queues());
            if let Some(instance) = self.instance.as_mut() {
                // Still in the slot when the audio thread never took it.
                self.inactive = match self.shared.processor.take() {
                    Some(processor) => deactivated(instance.as_mut(), *processor),
                    None => new_processor(instance.as_mut()),
                };
            }
            return;
        };
        let processor = engine.take_processor();
        self.audio.idle_midi = Some(engine.into_midi());
        self.pass_workgroup();
        if let (Some(processor), Some(instance)) = (processor, self.instance.as_mut()) {
            self.inactive = deactivated(instance.as_mut(), processor);
        }
    }

    /// How the plugin's notes go out: as MIDI 2.0 where the MIDI API sends it, and as MPE
    /// when the plugin's note output is.
    fn note_output(&self) -> NoteOutput {
        let mpe = self
            .instance()
            .and_then(|instance| instance.note_ports())
            .and_then(|ports| ports.note_port_info(0, false))
            .is_some_and(|port| port.supported_dialects.contains(NoteDialects::MIDI_MPE));
        NoteOutput {
            midi2: self.host.sends_midi2(),
            mpe,
        }
    }

    /// Tells the plugin the stream's audio workgroup (macOS), or that there is none once
    /// the stream is closed. Only while no processor runs: the audio thread reads it.
    fn pass_workgroup(&self) {
        let Some(extension) = self
            .instance()
            .and_then(|instance| instance.audio_workgroup())
        else {
            return;
        };
        extension.workgroup_changed(
            self.audio
                .stream
                .as_ref()
                .and_then(|stream| stream.workgroup()),
        );
    }

    /// Tells the plugin which of its ports are on: those routed to device channels.
    fn apply_port_activation(&self) {
        let Some(activation) = self
            .instance()
            .and_then(|instance| instance.audio_ports_activation())
        else {
            return;
        };
        for (is_input, routes) in [
            (true, &self.layout.input_routes),
            (false, &self.layout.output_routes),
        ] {
            for (port, route) in routes.iter().enumerate() {
                activation.set_active(is_input, port as u32, route.is_some());
            }
        }
    }

    /// The plugin panicked while processing, and the engine plays silence. Audio stops and
    /// stays off until the user starts it, the editor asks for a restart or a device change
    /// starts it; each activates a new processor.
    pub(super) fn stop_after_a_processor_fault(&mut self) {
        if !self.shared.fault.is_tripped() || self.audio.stream.is_none() {
            return;
        }
        log::error!("the plugin failed while processing audio; audio is stopped");
        self.stop_audio();
        self.audio.last_error = Some("the plugin failed while processing audio".to_string());
        self.audio.retry_at = None;
    }

    /// Closes the stream and opens it again with the current settings.
    pub fn restart_audio(&mut self) {
        self.stop_audio();
        self.start_audio();
    }

    /// Saves the stream's API, devices, rate and period, so launch flags are saved as the
    /// settings page would save them. `--no-audio`'s null device is no one's choice and
    /// isn't saved.
    fn remember_stream(&mut self, api: AudioApi, info: &StreamInfo) {
        if api == AudioApi::Null {
            return;
        }
        let devices = self.devices().to_vec();
        let endpoint = |id: &Option<String>| {
            id.as_ref().map(|id| {
                devices.iter().find(|device| &device.id == id).map_or_else(
                    || Endpoint {
                        id: id.clone(),
                        name: id.clone(),
                    },
                    Endpoint::of_device,
                )
            })
        };
        self.settings.audio_api = api.id().to_string();
        // A stand-in is no one's choice: the chosen devices, rate and period stay saved.
        if self.audio.on_stand_in {
            return;
        }
        self.settings.output_device =
            endpoint(&info.output_device).or(self.settings.output_device.take());
        if info.input_device.is_some() {
            self.settings.input_device = endpoint(&info.input_device);
        }
        self.settings.sample_rate = info.sample_rate;
        self.settings.period = info.period;
        self.save_settings();
    }

    /// What the running stream runs with; `None` while audio is stopped.
    pub fn stream_info(&self) -> Option<&StreamInfo> {
        self.audio.stream.as_ref().map(|stream| stream.info())
    }

    /// Why audio last failed to start or stopped, for the settings page; `None` once a
    /// start succeeds.
    pub fn audio_error(&self) -> Option<&str> {
        self.audio.last_error.as_deref()
    }

    /// Overloads and dropouts the running stream's API has reported (0 while stopped).
    pub fn xruns(&self) -> u64 {
        self.audio
            .stream
            .as_ref()
            .map_or(0, |stream| stream.xruns())
    }

    /// The API of the stream, or the one the next start will use.
    pub fn audio_api(&self) -> AudioApi {
        self.audio
            .backend
            .as_ref()
            .map_or_else(|| self.chosen_api(), |backend| backend.api())
    }

    /// The audio API's devices (listed once, and again after devices change). Empty when
    /// they can't be listed.
    pub fn devices(&mut self) -> &[DeviceInfo] {
        self.listed_devices().unwrap_or_else(|error| {
            log::warn!("audio devices not listed: {error}");
            &[]
        })
    }

    /// [`App::devices`], or why there is no list. A failed listing is tried again at the
    /// next call.
    fn listed_devices(&mut self) -> Result<&[DeviceInfo], String> {
        if self.audio.devices.is_none() {
            let backend = self.audio.backend.as_ref().ok_or("no audio API is open")?;
            self.audio.devices = Some(backend.devices().map_err(|error| error.to_string())?);
        }
        Ok(self.audio.devices.as_deref().unwrap_or_default())
    }
}

/// The processor back from `instance` after a stream closed, or a new one when it didn't
/// deactivate. `None` leaves the plugin unable to activate, which is logged.
fn deactivated(
    instance: &mut dyn PluginInstance,
    processor: Box<dyn nova_plugin_api::ActiveProcessor>,
) -> Option<Box<dyn nova_plugin_api::InactiveProcessor>> {
    match instance.deactivate(processor) {
        Ok(inactive) => Some(inactive),
        Err(error) => {
            log::warn!("the plugin didn't deactivate cleanly: {error}");
            new_processor(instance)
        }
    }
}

/// A new inactive processor, for when the last one was lost.
fn new_processor(
    instance: &mut dyn PluginInstance,
) -> Option<Box<dyn nova_plugin_api::InactiveProcessor>> {
    instance
        .initialize_processor()
        .inspect_err(|error| {
            log::error!("the plugin made no new processor, so audio can't start: {error}");
        })
        .ok()
}

#[cfg(test)]
mod tests {
    use super::outlived_its_stream;

    #[test]
    fn only_events_about_the_open_stream_or_from_the_listener_are_acted_on() {
        // The hot-plug listener's events are about no stream.
        assert!(!outlived_its_stream(None, Some(2)));
        assert!(!outlived_its_stream(None, None));
        assert!(!outlived_its_stream(Some(2), Some(2)));
        // A device lost by the stream before this one, delivered late.
        assert!(outlived_its_stream(Some(1), Some(2)));
        // The stream it is about was closed and none is open.
        assert!(outlived_its_stream(Some(2), None));
    }
}
