//! What the Audio/MIDI settings show and the changes they make, for either face of them:
//! the WebView page (`settings_page`, for plugins with a web editor on macOS and Windows)
//! or the menus (`settings_menu`, for the rest).

use nova_audio_device::{AudioApi, DeviceInfo, StreamInfo};
use nova_midi_device::MidiPortInfo;
use serde::Deserialize;

use crate::app::App;
use crate::midi::{is_wanted, resolve};
use crate::settings::{Endpoint, PERIODS, SAMPLE_RATES};

/// The settings as the user sees them: the stream when it runs, the saved choice when not.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SettingsView {
    /// The APIs offered (the null device only when launched with `--no-audio`).
    pub(crate) apis: Vec<AudioApi>,
    pub(crate) api: AudioApi,
    /// The API's devices, inputs and outputs together.
    pub(crate) devices: Vec<DeviceInfo>,
    pub(crate) output_device: Option<String>,
    /// Always `None` for an app that opens no input.
    pub(crate) input_device: Option<String>,
    /// The output device's rates (empty when it isn't listed).
    pub(crate) sample_rates: Vec<u32>,
    pub(crate) sample_rate: u32,
    pub(crate) periods: Vec<u32>,
    pub(crate) period: u32,
    /// Whether the API has a shared and an exclusive mode (WASAPI).
    pub(crate) supports_share_mode: bool,
    pub(crate) shared_mode: bool,
    pub(crate) takes_input: bool,
    pub(crate) mute_input: bool,
    pub(crate) stream: Option<StreamInfo>,
    pub(crate) error: Option<String>,
    pub(crate) xruns: u64,
    /// `None` when there is no MIDI API.
    pub(crate) midi: Option<MidiView>,
    pub(crate) tempo: f64,
    pub(crate) time_signature: (u16, u16),
    pub(crate) playing: bool,
    pub(crate) microphone: Microphone,
}

/// The microphone permission, as the settings show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "only macOS asks the user for microphone access")
)]
pub(crate) enum Microphone {
    /// The app opens no input.
    NotNeeded,
    Granted,
    Denied,
    /// The user hasn't been asked yet (macOS).
    Undetermined,
}

/// The MIDI ports, each with whether it is open and whether the user chose it: the ports
/// there now, then the chosen ones that aren't (they open when they're back).
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct MidiView {
    pub(crate) inputs: Vec<PortView>,
    pub(crate) outputs: Vec<PortView>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PortView {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) open: bool,
    pub(crate) wanted: bool,
}

impl SettingsView {
    pub(crate) fn outputs(&self) -> impl Iterator<Item = &DeviceInfo> {
        self.devices
            .iter()
            .filter(|device| device.output_channels > 0)
    }

    pub(crate) fn inputs(&self) -> impl Iterator<Item = &DeviceInfo> {
        self.devices
            .iter()
            .filter(|device| device.input_channels > 0)
    }
}

/// A change to the audio settings; absent fields stay.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AudioRequest {
    pub(crate) api: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub(crate) input_device: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub(crate) output_device: Option<Option<String>>,
    pub(crate) sample_rate: Option<u32>,
    pub(crate) period: Option<u32>,
    pub(crate) shared_mode: Option<bool>,
}

/// A field that is present (even as `null`) becomes `Some`.
fn present<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(deserializer).map(Some)
}

/// The MIDI ports to keep open, by [`PortView::id`].
#[derive(Debug, Default, Deserialize)]
pub(crate) struct MidiRequest {
    pub(crate) inputs: Vec<String>,
    pub(crate) outputs: Vec<String>,
}

/// A change to the transport; absent fields stay.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct TransportRequest {
    pub(crate) tempo: Option<f64>,
    pub(crate) numerator: Option<u16>,
    pub(crate) denominator: Option<u16>,
    pub(crate) playing: Option<bool>,
    #[serde(default)]
    pub(crate) rewind: bool,
}

/// The buffer sizes offered: powers of two within the device's range, and the one in use.
fn periods(device: Option<&DeviceInfo>, current: u32) -> Vec<u32> {
    let (low, high) = device
        .filter(|device| device.min_period > 0 && device.max_period >= device.min_period)
        .map_or((*PERIODS.start(), *PERIODS.end()), |device| {
            (device.min_period, device.max_period)
        });
    let mut periods: Vec<u32> = (0..u32::BITS)
        .map(|power| 1u32 << power)
        .filter(|period| PERIODS.contains(period) && (low..=high).contains(period))
        .collect();
    if current > 0 && !periods.contains(&current) {
        periods.push(current);
        periods.sort_unstable();
    }
    periods
}

/// What a chosen port that isn't there is listed under: its ID, or its name when it was
/// chosen by name alone (`--midi-input`).
fn absent_port_id(chosen: &Endpoint) -> &str {
    if chosen.id.is_empty() {
        &chosen.name
    } else {
        &chosen.id
    }
}

fn port_views(
    available: Vec<MidiPortInfo>,
    open: &[MidiPortInfo],
    wanted: &[Endpoint],
) -> Vec<PortView> {
    let absent: Vec<PortView> = wanted
        .iter()
        .filter(|want| resolve(&available, want).is_none())
        .map(|want| PortView {
            id: absent_port_id(want).to_owned(),
            name: want.name.clone(),
            open: false,
            wanted: true,
        })
        .collect();
    available
        .iter()
        .map(|port| PortView {
            open: open.iter().any(|open| open.id == port.id),
            wanted: is_wanted(&available, wanted, port),
            id: port.id.clone(),
            name: port.name.clone(),
        })
        .chain(absent)
        .collect()
}

/// The ports `ids` choose: a port there now by its ID, and one of the `wanted` that isn't
/// there as it was chosen, so an unplugged port stays chosen until the user unchecks it.
fn chosen_ports(ids: &[String], available: &[MidiPortInfo], wanted: &[Endpoint]) -> Vec<Endpoint> {
    ids.iter()
        .filter_map(|id| {
            let there = available.iter().find(|port| &port.id == id);
            there.map(Endpoint::of_port).or_else(|| {
                wanted
                    .iter()
                    .find(|want| absent_port_id(want) == id)
                    .cloned()
            })
        })
        .collect()
}

impl App {
    /// What the settings show now.
    pub(crate) fn settings_view(&mut self) -> SettingsView {
        let api = self.audio_api();
        let devices = self.devices().to_vec();
        let stream = self.stream_info().cloned();
        let chosen = |device: &Option<Endpoint>| device.as_ref().map(|device| device.id.clone());
        let output_device = stream
            .as_ref()
            .and_then(|stream| stream.output_device.clone())
            .or_else(|| chosen(&self.settings.output_device));
        let input_device = stream
            .as_ref()
            .and_then(|stream| stream.input_device.clone())
            .or_else(|| chosen(&self.settings.input_device))
            .filter(|_| self.takes_audio_input());
        let output = devices
            .iter()
            .find(|device| Some(&device.id) == output_device.as_ref());
        let sample_rate = stream
            .as_ref()
            .map_or(self.settings.sample_rate, |stream| stream.sample_rate);
        let period = stream
            .as_ref()
            .map_or(self.settings.period, |stream| stream.period);
        let midi = self.midi.backend().is_some().then(|| MidiView {
            inputs: port_views(
                self.midi.available_inputs(),
                &self.midi.open_inputs(),
                self.midi.wanted_inputs(),
            ),
            outputs: port_views(
                self.midi.available_outputs(),
                &self.midi.open_outputs(),
                self.midi.wanted_outputs(),
            ),
        });
        SettingsView {
            apis: AudioApi::available()
                .into_iter()
                .filter(|api| *api != AudioApi::Null || self.options.no_audio)
                .collect(),
            api,
            sample_rates: output
                .map(|device| device.sample_rates.clone())
                .unwrap_or_default(),
            sample_rate,
            periods: periods(output, period),
            period,
            output_device,
            input_device,
            devices,
            supports_share_mode: api == AudioApi::Wasapi,
            shared_mode: self.settings.shared_mode,
            takes_input: self.takes_audio_input(),
            mute_input: self.settings.mute_input,
            stream,
            error: self.audio_error().map(str::to_owned),
            xruns: self.xruns(),
            midi,
            tempo: self.transport.tempo(),
            time_signature: self.transport.time_signature(),
            playing: self.transport.is_playing(),
            microphone: crate::platform::microphone_status(self.takes_audio_input()),
        }
    }

    /// Saves the audio choice and reopens the stream with it. From here on the launch
    /// flags no longer override what the user chose.
    pub(crate) fn set_audio(&mut self, request: AudioRequest) {
        if let Some(api) = request.api.as_deref().and_then(AudioApi::from_id) {
            if api.id() != self.settings.audio_api {
                // Device IDs belong to an API.
                self.settings.input_device = None;
                self.settings.output_device = None;
            }
            self.settings.audio_api = api.id().to_string();
            self.options.audio_api = None;
            self.options.no_audio = false;
        }
        let devices = self.devices().to_vec();
        let endpoint = |id: Option<String>| {
            id.and_then(|id| {
                devices
                    .iter()
                    .find(|device| device.id == id)
                    .map(Endpoint::of_device)
            })
        };
        if let Some(output) = request.output_device {
            self.settings.output_device = endpoint(output);
            self.options.output_device = None;
        }
        if let Some(input) = request.input_device {
            self.settings.input_device = endpoint(input);
            self.options.input_device = None;
        }
        if let Some(rate) = request
            .sample_rate
            .filter(|rate| SAMPLE_RATES.contains(rate))
        {
            self.settings.sample_rate = rate;
            self.options.sample_rate = None;
        }
        if let Some(period) = request.period.filter(|period| PERIODS.contains(period)) {
            self.settings.period = period;
            self.options.period_size = None;
        }
        if let Some(shared) = request.shared_mode {
            self.settings.shared_mode = shared;
        }
        self.save_settings();
        self.restart_audio();
    }

    pub(crate) fn set_midi(&mut self, request: MidiRequest) {
        let inputs = chosen_ports(
            &request.inputs,
            &self.midi.available_inputs(),
            self.midi.wanted_inputs(),
        );
        let outputs = chosen_ports(
            &request.outputs,
            &self.midi.available_outputs(),
            self.midi.wanted_outputs(),
        );
        self.settings.midi_inputs = inputs.clone();
        self.settings.midi_outputs = outputs.clone();
        self.midi.set_wanted(inputs, outputs);
        self.save_settings();
    }

    pub(crate) fn set_transport(&mut self, request: TransportRequest) {
        if let Some(tempo) = request.tempo {
            self.transport.set_tempo(tempo);
        }
        let (numerator, denominator) = self.transport.time_signature();
        self.transport.set_time_signature(
            request.numerator.unwrap_or(numerator),
            request.denominator.unwrap_or(denominator),
        );
        if let Some(playing) = request.playing {
            self.transport.set_playing(playing);
        }
        if request.rewind {
            self.transport.rewind();
        }
        self.save_settings();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn device(id: &str, inputs: u32, outputs: u32) -> DeviceInfo {
        DeviceInfo {
            api: AudioApi::Null,
            id: id.to_owned(),
            name: id.to_uppercase(),
            input_channels: inputs,
            output_channels: outputs,
            input_channel_names: Vec::new(),
            output_channel_names: Vec::new(),
            sample_rates: vec![44_100, 48_000],
            current_sample_rate: 48_000,
            min_period: 0,
            max_period: 0,
            is_default_input: false,
            is_default_output: false,
        }
    }

    #[test]
    fn buffer_sizes_are_powers_of_two_in_range_with_the_current_one() {
        assert_eq!(
            periods(None, 256),
            vec![16, 32, 64, 128, 256, 512, 1024, 2048, 4096, 8192]
        );
        let device = DeviceInfo {
            min_period: 32,
            max_period: 1024,
            ..device("out", 0, 2)
        };
        assert_eq!(
            periods(Some(&device), 480),
            vec![32, 64, 128, 256, 480, 512, 1024]
        );
    }

    fn port(id: &str, name: &str) -> MidiPortInfo {
        MidiPortInfo {
            api: nova_midi_device::MidiApi::CoreMidi,
            id: id.into(),
            name: name.into(),
            is_input: true,
        }
    }

    fn endpoint(id: &str, name: &str) -> Endpoint {
        Endpoint {
            id: id.into(),
            name: name.into(),
        }
    }

    #[test]
    fn a_chosen_port_that_is_unplugged_is_listed_and_stays_chosen() {
        let available = vec![port("1", "Keys"), port("2", "Pads")];
        // Keys is chosen and open; a pedal chosen earlier and one named on the command
        // line aren't plugged in.
        let wanted = [
            endpoint("1", "Keys"),
            endpoint("7", "Pedal"),
            endpoint("", "Wind"),
        ];
        let views = port_views(available.clone(), &available[..1], &wanted);
        let listed: Vec<_> = views
            .iter()
            .map(|view| (view.id.as_str(), view.name.as_str(), view.open, view.wanted))
            .collect();
        assert_eq!(
            listed,
            [
                ("1", "Keys", true, true),
                ("2", "Pads", false, false),
                ("7", "Pedal", false, true),
                ("Wind", "Wind", false, true),
            ]
        );

        // Checking Pads sends every checked ID: the unplugged ports stay as they were.
        let ids = ["1", "7", "Wind", "2"].map(String::from);
        assert_eq!(
            chosen_ports(&ids, &available, &wanted),
            [
                endpoint("1", "Keys"),
                endpoint("7", "Pedal"),
                endpoint("", "Wind"),
                endpoint("2", "Pads"),
            ]
        );
        // Unchecking an unplugged port forgets it; an ID of no port chooses nothing.
        let ids = ["1", "9"].map(String::from);
        assert_eq!(
            chosen_ports(&ids, &available, &wanted),
            [endpoint("1", "Keys")]
        );
    }

    #[test]
    fn requests_read_absent_and_null_devices_apart() {
        let request: AudioRequest =
            serde_json::from_str(r#"{"inputDevice":null,"period":128}"#).unwrap();
        assert_eq!(request.input_device, Some(None));
        assert_eq!(request.output_device, None);
        assert_eq!(request.period, Some(128));
        let request: TransportRequest =
            serde_json::from_str(r#"{"tempo":98.5,"rewind":true}"#).unwrap();
        assert_eq!(request.tempo, Some(98.5));
        assert!(request.rewind);
    }
}
