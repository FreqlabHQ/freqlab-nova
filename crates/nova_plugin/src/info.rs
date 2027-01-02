//! Static plugin descriptions, generated from plugin.toml by nova_codegen.

use nova_params::ParamSpec;
pub use nova_signal::SignalKind;

/// plugin.toml `kind`: what the plugin's main ports carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PluginKind {
    /// Audio in, audio out.
    Effect,
    /// Notes in, audio out: no main input.
    Instrument,
    /// MIDI effect: notes in and out, no audio.
    NoteEffect,
}

pub use nova_plugin_api::layout::{
    BusDecl, BusDirection, ChannelLayout, ChannelType, IoConfig, LayoutKind,
};

/// A factory preset from `presets/<key>.json`, embedded at build time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Preset {
    /// The file stem: a stable key hosts store to reload it.
    pub key: &'static str,
    /// The file's `name`: what hosts and the editor show.
    pub name: &'static str,
    /// The file's `category`, for grouping in preset browsers; empty for none.
    pub category: &'static str,
    /// The file's `description`: the preset's comment in hosts; empty for none.
    pub description: &'static str,
    /// Plain values for the parameters it sets; the others take their defaults.
    pub params: &'static [(&'static str, f64)],
    /// Plugin data as JSON (`{}` when the preset has none).
    pub data: &'static str,
}

/// One `[audio] bus_configs` entry: the first `inputs` extra input buses and the first
/// `outputs` extra output buses are present (CLAP audio-ports-config). A bus left out
/// has no port, and [`crate::Block::aux_input`] / `aux_output_mut` return `None` for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BusConfig {
    /// The name hosts show for this set.
    pub name: &'static str,
    /// How many of the extra input buses are present.
    pub inputs: u32,
    /// How many of the extra output buses are present.
    pub outputs: u32,
}

/// One `[[signal]]` from plugin.toml.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignalDecl {
    /// The key the editor subscribes with.
    pub key: &'static str,
    /// What is measured: a peak, an FFT, a waveform, the held notes...
    pub kind: SignalKind,
    /// `input` (before the DSP) or `output` (after it). Ignored for `notes`.
    pub source: &'static str,
    /// FFT bins or waveform points.
    pub size: usize,
}

/// What kind of editor a plugin has (plugin.toml `[ui] option`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum UiOption {
    /// A web page of ordinary DOM controls.
    Dom,
    /// A web page with a 3D scene behind DOM controls.
    R3fHybrid,
    /// A web page that is one 3D scene.
    R3fFull,
    /// The plugin's own native editor (`Dsp::editor`, the `native-editor` feature).
    Native,
    /// No editor: the host shows its generic controls.
    None,
}

impl UiOption {
    /// The plugin.toml spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dom => "dom",
            Self::R3fHybrid => "r3f-hybrid",
            Self::R3fFull => "r3f-full",
            Self::Native => "native",
            Self::None => "none",
        }
    }
}

/// Where an editor's key presses go until the user picks otherwise (plugin.toml
/// `[ui] keyboard`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum UiKeyboard {
    /// To the host (transport, shortcuts) unless the page claims them.
    Host,
    /// To the page while it has focus, except Space.
    Editor,
    /// To the page, which hands focus back to the host after each gesture.
    Js,
}

impl UiKeyboard {
    /// The plugin.toml spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Editor => "editor",
            Self::Js => "js",
        }
    }
}

/// plugin.toml `[ui]`: the editor's kind, size and what it may load.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiInfo {
    /// The kind of editor.
    pub option: UiOption,
    /// The default size, width by height in logical pixels.
    pub size: (u32, u32),
    /// The smallest size a resizable editor takes, in logical pixels; at most `size`.
    pub min_size: (u32, u32),
    /// The largest size (plugin.toml `max_size`), in logical pixels; at least `size`.
    pub max_size: (u32, u32),
    /// Whether the host or user may resize the editor.
    pub resizable: bool,
    /// Keep the width:height ratio of `size` while resizing.
    pub keep_aspect_ratio: bool,
    /// Where key presses go until the user picks otherwise.
    pub keyboard: UiKeyboard,
    /// Origins the page may fetch from (plugin.toml `ui.network`); none by default.
    pub allowed_origins: &'static [&'static str],
    /// Origins the page may load images from (plugin.toml `ui.network.images`).
    pub image_origins: &'static [&'static str],
    /// The editor's background colour before the page draws (plugin.toml `ui.background`).
    pub background: Option<(u8, u8, u8)>,
    /// Keep the web editor running, hidden, when the host closes it (plugin.toml
    /// `ui.keep_alive`).
    pub keep_alive: bool,
}

/// Everything Nova needs to know about a plugin, generated from plugin.toml.
#[derive(Debug, Clone, Copy)]
pub struct PluginInfo {
    /// The reverse-DNS plugin ID (`com.you.delay`): the CLAP ID, and what saved state is
    /// checked against.
    pub id: &'static str,
    /// plugin.toml `[plugin] name`: shown in hosts, and the built plugins' file name.
    pub name: &'static str,
    /// plugin.toml `[plugin] vendor`: shown in hosts, and names the user preset folder.
    pub vendor: &'static str,
    /// The plugin crate's Cargo version (`CARGO_PKG_VERSION`), as hosts show it.
    pub version: &'static str,
    /// plugin.toml `[plugin] kind`: whether the main ports carry audio, notes or both.
    pub kind: PluginKind,
    /// plugin.toml `state.version`; older saved state goes through [`crate::Dsp::migrate_state`].
    pub state_version: u32,
    /// Declaration order, with `bypass` last.
    pub params: &'static [ParamSpec],
    /// Every parameter ID in the order hosts list them (`params.lock`: first-release
    /// order, retired IDs included), for AU hosts that store automation by position.
    pub param_order: &'static [u32],
    /// `[[signal]]` declarations, in order.
    pub signals: &'static [SignalDecl],
    /// Extra audio buses, inputs and outputs in declaration order.
    pub buses: &'static [BusDecl],
    /// CLAP remote-controls pages.
    pub remote_pages: &'static [nova_plugin_api::RemoteControlsPage],
    /// Key names (CLAP note-name), e.g. a drum map.
    pub note_names: &'static [nova_plugin_api::NoteName],
    /// Factory presets (`presets/*.json`).
    pub presets: &'static [Preset],
    /// The same presets as C strings, for CLAP preset discovery.
    pub preset_descriptors: &'static [nova_plugin_api::PresetDescriptor],
    /// `[midi] input`: the plugin has a note input port.
    pub midi_input: bool,
    /// `[midi] output`: the plugin has a note output port.
    pub midi_output: bool,
    /// Voice capacity for CLAP voice-info (`[midi] voices`); 0 when not reported.
    pub voices: u32,
    /// `[midi] mpe`: the note input takes MIDI MPE.
    pub mpe: bool,
    /// `[midi] channels`: the MIDI channels (1 to 16) whose controllers a VST3 host may map
    /// to parameters.
    pub midi_channels: u8,
    /// `[midi] learn`: users may teach controllers to parameters.
    pub midi_learn: bool,
    /// `[[midi_map]]`: the controllers mapped to parameters until users teach others.
    pub midi_map: &'static [crate::MidiMapEntry],
    /// `[[keyswitch]]`: articulation key switches for hosts' expression maps.
    pub keyswitches: &'static [nova_plugin_api::Keyswitch],
    /// Main bus configurations the host may choose (`[audio] layouts` or `configs`); the
    /// first is the default.
    pub io_configs: &'static [IoConfig],
    /// `[audio] bus_configs`: the sets of extra buses a CLAP host may pick from; the first is
    /// the default. Empty means one set with every bus.
    pub bus_configs: &'static [BusConfig],
    /// The main input's and output's names for hosts (plugin.toml `[audio]
    /// main_input_name`, `main_output_name`); empty for "Main In" and "Main Out".
    pub main_port_names: (&'static str, &'static str),
    /// `[[group]]` ids and their host paths ("Oscillator/Filter" for nested groups).
    pub groups: &'static [(&'static str, &'static str)],
    /// The editor.
    pub ui: UiInfo,
    /// True when the plugin uses CLAP-only features (polyphonic modulation).
    pub non_portable: bool,
}

impl PluginInfo {
    /// The editor's default size from plugin.toml `[ui] size`; `None` for a plugin with no
    /// editor (`[ui] option = "none"`).
    pub fn editor_size(&self) -> Option<nova_plugin_api::GuiSize> {
        (self.ui.option != UiOption::None).then_some(nova_plugin_api::GuiSize {
            width: self.ui.size.0,
            height: self.ui.size.1,
        })
    }

    /// The index of the bypass parameter Nova adds, if the plugin has one.
    pub fn bypass_index(&self) -> Option<usize> {
        self.params.iter().position(|spec| spec.bypass)
    }

    /// `kind = "instrument"`.
    pub fn is_instrument(&self) -> bool {
        self.kind == PluginKind::Instrument
    }

    /// Effects have a main audio input; instruments and note effects don't.
    pub fn has_main_input(&self) -> bool {
        self.kind == PluginKind::Effect
    }

    /// Note effects have no audio at all.
    pub fn has_main_output(&self) -> bool {
        self.kind != PluginKind::NoteEffect
    }

    /// Bus set `index` of [`PluginInfo::bus_configs`]; with none declared, index 0 is every bus.
    pub fn bus_config(&self, index: usize) -> Option<BusConfig> {
        if self.bus_configs.is_empty() {
            return (index == 0).then(|| BusConfig {
                name: "Default",
                inputs: self.aux_buses(BusDirection::Input).count() as u32,
                outputs: self.aux_buses(BusDirection::Output).count() as u32,
            });
        }
        self.bus_configs.get(index).copied()
    }

    /// How many bus sets a host may choose from (at least one).
    pub fn bus_config_count(&self) -> usize {
        self.bus_configs.len().max(1)
    }

    /// Extra buses of one direction, in their `nova_generated::bus` index order.
    pub fn aux_buses(&self, direction: BusDirection) -> impl Iterator<Item = &'static BusDecl> {
        self.buses
            .iter()
            .filter(move |bus| bus.direction == direction)
    }
}

/// The signal specs for a plugin's declarations (skipping any that can't be built).
pub(crate) fn signal_specs(
    decls: &[SignalDecl],
    sources: &nova_signal::SignalSources,
) -> Vec<nova_signal::SignalSpec> {
    decls
        .iter()
        .filter_map(|decl| {
            nova_signal::SignalSpec::new(decl.key, decl.kind, decl.source, decl.size, sources)
                .map_err(|error| log::warn!("skipping signal: {error}"))
                .ok()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    static FIVE_ONE: ChannelLayout = ChannelLayout {
        name: "5.1",
        channels: 6,
        kind: LayoutKind::Surround(&[0, 1, 2, 3, 4, 5]),
    };

    fn abbreviations(layout: &ChannelLayout) -> Vec<String> {
        layout
            .channel_types()
            .map(|channel| channel.abbreviation().into_owned())
            .collect()
    }

    #[test]
    fn channel_types_name_every_channel_of_a_layout() {
        assert_eq!(abbreviations(&FIVE_ONE), ["L", "R", "C", "LFE", "Ls", "Rs"]);
        assert_eq!(abbreviations(&ChannelLayout::STEREO), ["L", "R"]);
        assert_eq!(abbreviations(&ChannelLayout::MONO), ["M"]);
        let seven_one_four = ChannelLayout {
            name: "7.1.4",
            channels: 12,
            kind: LayoutKind::Surround(&[0, 1, 2, 3, 4, 5, 9, 10, 12, 14, 15, 17]),
        };
        assert_eq!(
            abbreviations(&seven_one_four),
            [
                "L", "R", "C", "LFE", "Ls", "Rs", "Lss", "Rss", "Tfl", "Tfr", "Trl", "Trr"
            ]
        );
        let ambisonic = ChannelLayout {
            name: "ambisonic-1",
            channels: 4,
            kind: LayoutKind::Ambisonic(1),
        };
        assert_eq!(abbreviations(&ambisonic), ["ACN0", "ACN1", "ACN2", "ACN3"]);
        assert_eq!(ambisonic.channel_type(2).unwrap().name(), "Ambisonic 2");
        let discrete = ChannelLayout {
            name: "discrete-3",
            channels: 3,
            kind: LayoutKind::Discrete,
        };
        assert_eq!(abbreviations(&discrete), ["1", "2", "3"]);
        assert_eq!(discrete.channel_type(0).unwrap().name(), "Discrete 1");
        assert_eq!(discrete.channel_mask(), 0);
        assert!(discrete.channel_type(3).is_none());
        assert_eq!(FIVE_ONE.channel_type(3).unwrap().name(), "LFE");
        assert_eq!(ChannelType::Speaker(8).name(), "Centre Surround");
        assert_eq!(ChannelType::Speaker(19).abbreviation(), "Tsr");
    }
}
