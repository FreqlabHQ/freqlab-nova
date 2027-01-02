//! The Audio/MIDI settings as menus, for a plugin without a web editor, and on Linux, where
//! the app has no WebView of its own. The settings page is a WebView page, and a headless
//! or native-editor plugin's app would otherwise load WebKit or WebView2 for it alone.
//!
//! Each platform puts a fixed set of submenus ([`SettingsMenu`]) in its Audio menu and
//! fills one from [`entries`] each time it opens, so devices and ports are current; choosing
//! an item calls [`App::apply_settings_action`].

#![cfg_attr(
    all(test, feature = "webview-settings", not(target_os = "linux")),
    allow(
        dead_code,
        reason = "the settings page stands in for these menus; compiled for the Linux bar's tests"
    )
)]

use nova_audio_device::AudioApi;

use crate::app::App;
use crate::settings_view::{
    AudioRequest, Microphone, MidiRequest, PortView, SettingsView, TransportRequest,
};

/// The settings submenus, in the order of the Audio menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettingsMenu {
    Device,
    SampleRate,
    BufferSize,
    MidiInputs,
    MidiOutputs,
    Tempo,
    TimeSignature,
}

impl SettingsMenu {
    /// Above Mute Input.
    pub(crate) const DEVICE_MENUS: [Self; 5] = [
        Self::Device,
        Self::SampleRate,
        Self::BufferSize,
        Self::MidiInputs,
        Self::MidiOutputs,
    ];
    /// Below Play/Stop and Rewind.
    pub(crate) const TRANSPORT_MENUS: [Self; 2] = [Self::Tempo, Self::TimeSignature];

    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Device => "Audio Device",
            Self::SampleRate => "Sample Rate",
            Self::BufferSize => "Buffer Size",
            Self::MidiInputs => "MIDI Inputs",
            Self::MidiOutputs => "MIDI Outputs",
            Self::Tempo => "Tempo",
            Self::TimeSignature => "Time Signature",
        }
    }
}

/// One line of a settings submenu.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Entry {
    /// Shown disabled when it has no action (a heading or a status line).
    Item {
        title: String,
        checked: bool,
        action: Option<SettingsAction>,
    },
    Separator,
}

/// What choosing an item changes.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SettingsAction {
    Api(AudioApi),
    OutputDevice(String),
    /// `None`: no input.
    InputDevice(Option<String>),
    SampleRate(u32),
    Period(u32),
    SharedMode(bool),
    /// Opens the port if it is closed, closes it if open.
    ToggleMidiInput(String),
    ToggleMidiOutput(String),
    Tempo(f64),
    TimeSignature(u16, u16),
    RequestMicrophone,
}

/// The tempos offered (any other comes from `--tempo` or a saved setting, and is listed too).
const TEMPOS: [f64; 14] = [
    60.0, 70.0, 80.0, 90.0, 100.0, 110.0, 120.0, 128.0, 130.0, 140.0, 150.0, 160.0, 170.0, 180.0,
];

/// The time signatures offered, and any other in use.
const TIME_SIGNATURES: [(u16, u16); 8] = [
    (2, 4),
    (3, 4),
    (4, 4),
    (5, 4),
    (6, 8),
    (7, 8),
    (9, 8),
    (12, 8),
];

fn item(title: impl Into<String>, checked: bool, action: SettingsAction) -> Entry {
    Entry::Item {
        title: title.into(),
        checked,
        action: Some(action),
    }
}

fn label(title: impl Into<String>) -> Entry {
    Entry::Item {
        title: title.into(),
        checked: false,
        action: None,
    }
}

/// `values` with `current` added in order when it isn't one of them.
fn with_current<T: Copy + PartialOrd>(values: &[T], current: T) -> Vec<T> {
    let mut all = values.to_vec();
    if !all.contains(&current) {
        all.push(current);
        all.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    }
    all
}

/// The items of `menu` for the settings in `view`.
pub(crate) fn entries(menu: SettingsMenu, view: &SettingsView) -> Vec<Entry> {
    match menu {
        SettingsMenu::Device => device_entries(view),
        SettingsMenu::SampleRate => with_current(&view.sample_rates, view.sample_rate)
            .into_iter()
            .map(|rate| {
                item(
                    format!("{rate} Hz"),
                    rate == view.sample_rate,
                    SettingsAction::SampleRate(rate),
                )
            })
            .collect(),
        SettingsMenu::BufferSize => view
            .periods
            .iter()
            .map(|&period| {
                item(
                    format!("{period} samples"),
                    period == view.period,
                    SettingsAction::Period(period),
                )
            })
            .collect(),
        SettingsMenu::MidiInputs => port_entries(
            view.midi.as_ref().map(|midi| midi.inputs.as_slice()),
            "No MIDI inputs",
            SettingsAction::ToggleMidiInput,
        ),
        SettingsMenu::MidiOutputs => port_entries(
            view.midi.as_ref().map(|midi| midi.outputs.as_slice()),
            "No MIDI outputs",
            SettingsAction::ToggleMidiOutput,
        ),
        SettingsMenu::Tempo => with_current(&TEMPOS, view.tempo)
            .into_iter()
            .map(|tempo| {
                item(
                    format!("{} BPM", format_tempo(tempo)),
                    tempo == view.tempo,
                    SettingsAction::Tempo(tempo),
                )
            })
            .collect(),
        SettingsMenu::TimeSignature => with_current(&TIME_SIGNATURES, view.time_signature)
            .into_iter()
            .map(|(numerator, denominator)| {
                item(
                    format!("{numerator}/{denominator}"),
                    (numerator, denominator) == view.time_signature,
                    SettingsAction::TimeSignature(numerator, denominator),
                )
            })
            .collect(),
    }
}

/// 120 as "120", 98.5 as "98.5".
fn format_tempo(tempo: f64) -> String {
    let text = format!("{tempo:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn device_entries(view: &SettingsView) -> Vec<Entry> {
    let mut entries = Vec::new();
    if let Some(error) = &view.error {
        entries.push(label(format!("Not running: {error}")));
        entries.push(Entry::Separator);
    }
    if view.apis.len() > 1 {
        entries.push(label("Driver"));
        entries.extend(view.apis.iter().map(|&api| {
            item(
                api.display_name(),
                api == view.api,
                SettingsAction::Api(api),
            )
        }));
        entries.push(Entry::Separator);
    }
    entries.push(label("Output"));
    let outputs: Vec<Entry> = view
        .outputs()
        .map(|device| {
            item(
                device.name.clone(),
                view.output_device.as_ref() == Some(&device.id),
                SettingsAction::OutputDevice(device.id.clone()),
            )
        })
        .collect();
    if outputs.is_empty() {
        entries.push(label("No output devices"));
    }
    entries.extend(outputs);
    if view.takes_input {
        entries.push(Entry::Separator);
        entries.push(label("Input"));
        entries.push(item(
            "None",
            view.input_device.is_none(),
            SettingsAction::InputDevice(None),
        ));
        entries.extend(view.inputs().map(|device| {
            item(
                device.name.clone(),
                view.input_device.as_ref() == Some(&device.id),
                SettingsAction::InputDevice(Some(device.id.clone())),
            )
        }));
    }
    if view.supports_share_mode {
        entries.push(Entry::Separator);
        entries.push(item(
            "Shared Mode",
            view.shared_mode,
            SettingsAction::SharedMode(!view.shared_mode),
        ));
    }
    match view.microphone {
        Microphone::Undetermined => {
            entries.push(Entry::Separator);
            entries.push(item(
                "Allow Microphone Access…",
                false,
                SettingsAction::RequestMicrophone,
            ));
        }
        Microphone::Denied => {
            entries.push(Entry::Separator);
            entries.push(label(
                "Microphone access is denied: allow it in the system's privacy settings",
            ));
        }
        Microphone::NotNeeded | Microphone::Granted => {}
    }
    entries
}

fn port_entries(
    ports: Option<&[PortView]>,
    none: &str,
    toggle: fn(String) -> SettingsAction,
) -> Vec<Entry> {
    let Some(ports) = ports else {
        return vec![label("No MIDI on this system")];
    };
    if ports.is_empty() {
        return vec![label(none)];
    }
    ports
        .iter()
        .map(|port| {
            let title = if port.wanted && !port.open {
                format!("{} (not connected)", port.name)
            } else {
                port.name.clone()
            };
            item(title, port.wanted, toggle(port.id.clone()))
        })
        .collect()
}

/// The IDs of the ports wanted, with `toggle` (if any) switched.
fn toggled(ports: &[PortView], toggle: Option<&str>) -> Vec<String> {
    let mut wanted: Vec<String> = ports
        .iter()
        .filter(|port| port.wanted)
        .map(|port| port.id.clone())
        .collect();
    if let Some(id) = toggle {
        match wanted.iter().position(|wanted| wanted == id) {
            Some(index) => {
                wanted.remove(index);
            }
            None => wanted.push(id.to_owned()),
        }
    }
    wanted
}

impl App {
    /// Applies a choice from a settings menu.
    pub(crate) fn apply_settings_action(&mut self, action: SettingsAction) {
        match action {
            SettingsAction::Api(api) => self.set_audio(AudioRequest {
                api: Some(api.id().to_owned()),
                ..AudioRequest::default()
            }),
            SettingsAction::OutputDevice(id) => self.set_audio(AudioRequest {
                output_device: Some(Some(id)),
                ..AudioRequest::default()
            }),
            SettingsAction::InputDevice(id) => self.set_audio(AudioRequest {
                input_device: Some(id),
                ..AudioRequest::default()
            }),
            SettingsAction::SampleRate(rate) => self.set_audio(AudioRequest {
                sample_rate: Some(rate),
                ..AudioRequest::default()
            }),
            SettingsAction::Period(period) => self.set_audio(AudioRequest {
                period: Some(period),
                ..AudioRequest::default()
            }),
            SettingsAction::SharedMode(shared) => self.set_audio(AudioRequest {
                shared_mode: Some(shared),
                ..AudioRequest::default()
            }),
            SettingsAction::ToggleMidiInput(id) => {
                let midi = self.settings_view().midi.unwrap_or_default();
                self.set_midi(MidiRequest {
                    inputs: toggled(&midi.inputs, Some(&id)),
                    outputs: toggled(&midi.outputs, None),
                });
            }
            SettingsAction::ToggleMidiOutput(id) => {
                let midi = self.settings_view().midi.unwrap_or_default();
                self.set_midi(MidiRequest {
                    inputs: toggled(&midi.inputs, None),
                    outputs: toggled(&midi.outputs, Some(&id)),
                });
            }
            SettingsAction::Tempo(tempo) => self.set_transport(TransportRequest {
                tempo: Some(tempo),
                ..TransportRequest::default()
            }),
            SettingsAction::TimeSignature(numerator, denominator) => {
                self.set_transport(TransportRequest {
                    numerator: Some(numerator),
                    denominator: Some(denominator),
                    ..TransportRequest::default()
                });
            }
            SettingsAction::RequestMicrophone => crate::platform::request_microphone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_view::MidiView;
    use crate::settings_view::tests::device;

    fn view() -> SettingsView {
        SettingsView {
            apis: vec![AudioApi::Null],
            api: AudioApi::Null,
            devices: vec![
                device("speakers", 0, 2),
                device("mic", 1, 0),
                device("box", 2, 2),
            ],
            output_device: Some("box".into()),
            input_device: None,
            sample_rates: vec![44_100, 48_000],
            sample_rate: 48_000,
            periods: vec![128, 256, 512],
            period: 256,
            supports_share_mode: false,
            shared_mode: true,
            takes_input: true,
            mute_input: false,
            stream: None,
            error: None,
            xruns: 0,
            midi: Some(MidiView {
                inputs: vec![
                    port("keys", true, true),
                    port("pads", false, false),
                    port("gone", false, true),
                ],
                outputs: Vec::new(),
            }),
            tempo: 98.5,
            time_signature: (4, 4),
            playing: false,
            microphone: Microphone::Granted,
        }
    }

    fn port(id: &str, open: bool, wanted: bool) -> PortView {
        PortView {
            id: id.into(),
            name: id.to_uppercase(),
            open,
            wanted,
        }
    }

    /// Each entry as `title`, `[x] title` (checked), `(title)` (disabled) or `-`.
    fn lines(entries: &[Entry]) -> Vec<String> {
        entries
            .iter()
            .map(|entry| match entry {
                Entry::Separator => "-".to_owned(),
                Entry::Item {
                    title,
                    action: None,
                    ..
                } => format!("({title})"),
                Entry::Item {
                    title,
                    checked: true,
                    ..
                } => format!("[x] {title}"),
                Entry::Item { title, .. } => title.clone(),
            })
            .collect()
    }

    #[test]
    fn the_device_menu_lists_outputs_and_inputs_with_the_ones_in_use_checked() {
        assert_eq!(
            lines(&entries(SettingsMenu::Device, &view())),
            [
                "(Output)", "SPEAKERS", "[x] BOX", "-", "(Input)", "[x] None", "MIC", "BOX"
            ]
        );
    }

    #[test]
    fn the_device_menu_shows_the_error_drivers_share_mode_and_microphone_access() {
        let view = SettingsView {
            apis: vec![AudioApi::Null, AudioApi::Null],
            error: Some("the device is gone".into()),
            takes_input: false,
            input_device: None,
            supports_share_mode: true,
            microphone: Microphone::Undetermined,
            ..view()
        };
        let entries = entries(SettingsMenu::Device, &view);
        assert_eq!(
            lines(&entries)[..3],
            ["(Not running: the device is gone)", "-", "(Driver)"]
        );
        assert!(lines(&entries).iter().all(|line| line != "(Input)"));
        assert!(entries.contains(&item(
            "Shared Mode",
            true,
            SettingsAction::SharedMode(false)
        )));
        assert_eq!(
            entries.last(),
            Some(&item(
                "Allow Microphone Access…",
                false,
                SettingsAction::RequestMicrophone
            ))
        );
    }

    #[test]
    fn rates_buffer_sizes_tempos_and_meters_check_the_current_one_and_list_it_when_unusual() {
        let view = view();
        assert_eq!(
            lines(&entries(SettingsMenu::SampleRate, &view)),
            ["44100 Hz", "[x] 48000 Hz"]
        );
        let unusual_rate = SettingsView {
            sample_rate: 96_000,
            ..view.clone()
        };
        assert_eq!(
            lines(&entries(SettingsMenu::SampleRate, &unusual_rate)),
            ["44100 Hz", "48000 Hz", "[x] 96000 Hz"]
        );
        assert_eq!(
            lines(&entries(SettingsMenu::BufferSize, &view)),
            ["128 samples", "[x] 256 samples", "512 samples"]
        );
        let tempos = lines(&entries(SettingsMenu::Tempo, &view));
        assert_eq!(tempos[3..6], ["90 BPM", "[x] 98.5 BPM", "100 BPM"]);
        let meters = lines(&entries(SettingsMenu::TimeSignature, &view));
        assert!(meters.contains(&"[x] 4/4".to_owned()));
        let odd = SettingsView {
            time_signature: (11, 16),
            ..view
        };
        assert!(
            lines(&entries(SettingsMenu::TimeSignature, &odd)).contains(&"[x] 11/16".to_owned())
        );
    }

    #[test]
    fn midi_ports_are_checked_when_chosen_and_say_when_a_chosen_one_isnt_connected() {
        let view = view();
        assert_eq!(
            lines(&entries(SettingsMenu::MidiInputs, &view)),
            ["[x] KEYS", "PADS", "[x] GONE (not connected)"]
        );
        assert_eq!(
            lines(&entries(SettingsMenu::MidiOutputs, &view)),
            ["(No MIDI outputs)"]
        );
        let no_midi = SettingsView { midi: None, ..view };
        assert_eq!(
            lines(&entries(SettingsMenu::MidiInputs, &no_midi)),
            ["(No MIDI on this system)"]
        );
    }

    #[test]
    fn toggling_a_port_keeps_the_other_chosen_ports() {
        let inputs = view().midi.unwrap().inputs;
        assert_eq!(toggled(&inputs, Some("pads")), ["keys", "gone", "pads"]);
        assert_eq!(toggled(&inputs, Some("keys")), ["gone"]);
        assert_eq!(toggled(&inputs, None), ["keys", "gone"]);
    }
}
