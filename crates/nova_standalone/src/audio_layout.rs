//! The port layouts the user picks in the Audio menu: the plugin's named bus
//! configurations, and the main ports' channel layouts for a plugin that takes several
//! (mono, stereo, surround widths, ambisonics). Either changes only while the plugin is
//! inactive: the stream closes, the choice is applied, the ports are read again and the
//! stream opens for them. Both are saved and applied again at the next launch.

use nova_plugin_api::{
    AudioPortConfigRequest, AudioPortType, AudioPortsConfig, PluginConfigurableAudioPortsExtension,
    PluginInstance,
};
use serde::{Deserialize, Serialize};

use crate::app::App;
use crate::menu::{MenuAction, MenuEntry, MenuOutcome};

/// A layout of the main ports, by channel count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MainLayout {
    /// Channels of the main input; 0 for a plugin without one.
    pub input: u32,
    /// Channels of the main output.
    pub output: u32,
    /// Ambisonic components rather than speakers or plain channels.
    pub ambisonic: bool,
}

/// The widths asked for speakers or plain channels: mono, stereo, and up to 7.1.4 and
/// beyond.
const WIDTHS: [u32; 12] = [1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 16, 24];
/// The ambisonic widths asked for: orders 1 to 3.
const AMBISONIC_WIDTHS: [u32; 3] = [4, 9, 16];

impl MainLayout {
    /// How the menu names it: "Stereo", "6 Channels", "Ambisonic (4 Channels)", and
    /// "Mono → Stereo" when the input differs.
    pub(crate) fn title(self) -> String {
        let width = |channels| match (channels, self.ambisonic) {
            (_, true) => format!("Ambisonic ({channels} Channels)"),
            (1, false) => "Mono".to_string(),
            (2, false) => "Stereo".to_string(),
            (channels, false) => format!("{channels} Channels"),
        };
        if self.input == 0 || self.input == self.output {
            width(self.output)
        } else {
            format!("{} → {}", width(self.input), width(self.output))
        }
    }

    /// The requests that ask for it, with the main ports at `main_input` and
    /// `main_output`.
    fn requests(self, main_input: Option<u32>, main_output: u32) -> Vec<AudioPortConfigRequest> {
        let request = |is_input, port_index, channels| AudioPortConfigRequest {
            is_input,
            port_index,
            channel_count: channels,
            port_type: match (channels, self.ambisonic) {
                (_, true) => AudioPortType::Ambisonic,
                (1, false) => AudioPortType::Mono,
                (2, false) => AudioPortType::Stereo,
                _ => AudioPortType::Unspecified,
            },
            speakers: nova_plugin_api::layout::SpeakerMask::empty(),
            ambisonic: None,
        };
        let mut requests = Vec::with_capacity(2);
        if let Some(port) = main_input.filter(|_| self.input > 0) {
            requests.push(request(true, port, self.input));
        }
        requests.push(request(false, main_output, self.output));
        requests
    }
}

/// The main ports' indices: the input's (if any) and the output's.
fn main_ports(instance: &dyn PluginInstance) -> Option<(Option<u32>, u32)> {
    let ports = instance.audio_ports()?;
    let main = |is_input| {
        (0..ports.audio_port_count(is_input)).find(|&index| {
            ports
                .audio_port_info(index, is_input)
                .is_some_and(|info| info.flags.is_main)
        })
    };
    Some((main(true), main(false)?))
}

/// The main layouts `configurable` takes, asked without applying any: mono, stereo,
/// plain widths and ambisonic orders, each input width with each output width.
pub(crate) fn probe(
    configurable: &dyn PluginConfigurableAudioPortsExtension,
    main_input: Option<u32>,
    main_output: u32,
) -> Vec<MainLayout> {
    let mut layouts = Vec::new();
    for ambisonic in [false, true] {
        let widths: &[u32] = if ambisonic {
            &AMBISONIC_WIDTHS
        } else {
            &WIDTHS
        };
        let inputs: Vec<u32> = if main_input.is_some() {
            widths.to_vec()
        } else {
            vec![0]
        };
        for &output in widths {
            for &input in &inputs {
                let layout = MainLayout {
                    input,
                    output,
                    ambisonic,
                };
                if configurable
                    .can_apply_audio_port_configuration(&layout.requests(main_input, main_output))
                {
                    layouts.push(layout);
                }
            }
        }
    }
    layouts
}

#[cfg_attr(
    target_os = "linux",
    allow(dead_code, reason = "Linux runs without a window, so without menus")
)]
impl App {
    /// The plugin's named port configurations; empty when it has none to pick from.
    pub(crate) fn bus_configs(&self) -> Vec<AudioPortsConfig> {
        let Some(configs) = self
            .instance()
            .and_then(|instance| instance.audio_ports_config())
        else {
            return Vec::new();
        };
        (0..configs.config_count())
            .filter_map(|index| configs.config(index))
            .collect()
    }

    pub(crate) fn bus_config_entries(&self) -> Vec<MenuEntry> {
        let current = self
            .instance()
            .and_then(|instance| instance.audio_ports_config())
            .and_then(|configs| configs.current_config());
        self.bus_configs()
            .into_iter()
            .map(|config| {
                MenuEntry::item(
                    config.name,
                    current == Some(config.id),
                    MenuAction::BusConfig(config.id),
                )
            })
            .collect()
    }

    /// The main layouts the plugin takes, as probed while it was last inactive.
    pub(crate) fn layout_choices(&self) -> &[MainLayout] {
        &self.layout_choices
    }

    pub(crate) fn layout_entries(&self) -> Vec<MenuEntry> {
        let current = self.current_main_layout();
        self.layout_choices
            .iter()
            .map(|&layout| {
                MenuEntry::item(
                    layout.title(),
                    Some(layout) == current,
                    MenuAction::MainLayout(layout),
                )
            })
            .collect()
    }

    /// The main ports' layout now.
    fn current_main_layout(&self) -> Option<MainLayout> {
        let instance = self.instance()?;
        let ports = instance.audio_ports()?;
        let (main_input, main_output) = main_ports(instance)?;
        let output = ports.audio_port_info(main_output, false)?;
        let input = main_input.and_then(|index| ports.audio_port_info(index, true));
        Some(MainLayout {
            input: input.map_or(0, |info| info.channel_count),
            output: output.channel_count,
            ambisonic: output.port_type == AudioPortType::Ambisonic,
        })
    }

    /// Reads which main layouts the plugin takes. Call while it is inactive.
    pub(crate) fn probe_layouts(&mut self) {
        let choices = self.instance().and_then(|instance| {
            let configurable = instance.configurable_audio_ports()?;
            let (main_input, main_output) = main_ports(instance)?;
            Some(probe(configurable.as_ref(), main_input, main_output))
        });
        self.layout_choices = choices.unwrap_or_default();
    }

    /// Applies the saved bus configuration and main layout, as the app starts.
    pub(crate) fn restore_port_choices(&mut self) {
        if let Some(id) = self.settings.bus_config
            && let Some(configs) = self
                .instance()
                .and_then(|instance| instance.audio_ports_config())
            && !configs.select(id)
        {
            log::warn!("the saved bus configuration {id} is no longer the plugin's");
            self.settings.bus_config = None;
        }
        self.probe_layouts();
        if let Some(layout) = self.settings.main_layout
            && let Err(error) = self.apply_main_layout(layout)
        {
            log::warn!(
                "the saved channel layout {} wasn't applied: {error}",
                layout.title()
            );
            self.settings.main_layout = None;
        }
    }

    fn apply_main_layout(&self, layout: MainLayout) -> Result<(), String> {
        let instance = self.instance().ok_or("the plugin is gone")?;
        let configurable = instance
            .configurable_audio_ports()
            .ok_or("the plugin has one layout")?;
        let (main_input, main_output) =
            main_ports(instance).ok_or("the plugin has no main output")?;
        configurable
            .apply_audio_port_configuration(&layout.requests(main_input, main_output))
            .map_err(|error| error.to_string())
    }

    /// Picks a named port configuration: the stream stops, the plugin takes it, and the
    /// stream opens again for the new ports.
    pub(crate) fn select_bus_config(&mut self, id: u32) -> MenuOutcome {
        self.stop_audio();
        let selected = self
            .instance()
            .and_then(|instance| instance.audio_ports_config())
            .is_some_and(|configs| configs.select(id));
        let outcome = if selected {
            self.settings.bus_config = Some(id);
            // The layouts the new configuration takes.
            self.probe_layouts();
            if self
                .settings
                .main_layout
                .is_some_and(|layout| !self.layout_choices.contains(&layout))
            {
                self.settings.main_layout = None;
            }
            self.save_settings();
            MenuOutcome::Done
        } else {
            MenuOutcome::Failed(
                "The bus configuration didn't change",
                "The plugin refused it.".to_string(),
            )
        };
        self.reread_ports();
        self.start_audio();
        outcome
    }

    /// Picks a main layout, as [`select_bus_config`](Self::select_bus_config) does.
    pub(crate) fn select_main_layout(&mut self, layout: MainLayout) -> MenuOutcome {
        self.stop_audio();
        let outcome = match self.apply_main_layout(layout) {
            Ok(()) => {
                self.settings.main_layout = Some(layout);
                self.save_settings();
                MenuOutcome::Done
            }
            Err(error) => MenuOutcome::Failed("The channel layout didn't change", error),
        };
        self.reread_ports();
        self.start_audio();
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_plugin_api::PluginResult;

    /// Takes a main output of 1, 2 or 6 channels or first-order ambisonics, with an input
    /// as wide or mono.
    struct Surround;

    impl PluginConfigurableAudioPortsExtension for Surround {
        fn can_apply_audio_port_configuration(&self, requests: &[AudioPortConfigRequest]) -> bool {
            let output = requests.iter().find(|request| !request.is_input);
            let input = requests.iter().find(|request| request.is_input);
            let Some(output) = output else {
                return false;
            };
            let ambisonic = output.port_type == AudioPortType::Ambisonic;
            let output_ok = if ambisonic {
                output.channel_count == 4
            } else {
                [1, 2, 6].contains(&output.channel_count)
            };
            output_ok
                && input.is_none_or(|input| {
                    (input.port_type == AudioPortType::Ambisonic) == ambisonic
                        && (input.channel_count == output.channel_count
                            || (!ambisonic && input.channel_count == 1))
                })
        }

        fn apply_audio_port_configuration(&self, _: &[AudioPortConfigRequest]) -> PluginResult<()> {
            Ok(())
        }
    }

    #[test]
    fn the_layouts_a_plugin_takes_are_found_without_applying_any() {
        let layout = |input, output, ambisonic| MainLayout {
            input,
            output,
            ambisonic,
        };
        assert_eq!(
            probe(&Surround, Some(0), 0),
            vec![
                layout(1, 1, false),
                layout(1, 2, false),
                layout(2, 2, false),
                layout(1, 6, false),
                layout(6, 6, false),
                layout(4, 4, true),
            ]
        );
        // An instrument: outputs only.
        assert_eq!(
            probe(&Surround, None, 0),
            vec![
                layout(0, 1, false),
                layout(0, 2, false),
                layout(0, 6, false),
                layout(0, 4, true),
            ]
        );
    }

    #[test]
    fn layouts_are_named_by_width() {
        let layout = |input, output, ambisonic| MainLayout {
            input,
            output,
            ambisonic,
        };
        assert_eq!(layout(2, 2, false).title(), "Stereo");
        assert_eq!(layout(0, 1, false).title(), "Mono");
        assert_eq!(layout(1, 2, false).title(), "Mono → Stereo");
        assert_eq!(layout(6, 6, false).title(), "6 Channels");
        assert_eq!(layout(4, 4, true).title(), "Ambisonic (4 Channels)");
    }

    #[test]
    fn a_layout_is_asked_for_on_the_main_ports() {
        let requests = MainLayout {
            input: 1,
            output: 6,
            ambisonic: false,
        }
        .requests(Some(0), 1);
        assert_eq!(requests.len(), 2);
        assert!(requests[0].is_input && requests[0].channel_count == 1);
        assert_eq!(requests[0].port_type, AudioPortType::Mono);
        assert!(!requests[1].is_input && requests[1].port_index == 1);
        assert_eq!(requests[1].port_type, AudioPortType::Unspecified);
        // No main input: the output alone.
        let requests = MainLayout {
            input: 0,
            output: 2,
            ambisonic: false,
        }
        .requests(None, 0);
        assert_eq!(requests.len(), 1);
    }
}
