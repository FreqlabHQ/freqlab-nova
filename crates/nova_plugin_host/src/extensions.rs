//! A hosted CLAP plugin's optional extensions, host side: bus layouts (audio-ports-config,
//! configurable-audio-ports, surround, ambisonic), presets (preset-load), remote controls,
//! note names, voice info, track info, parameter indication, state contexts and
//! posix-fd support; the context menu, both ways, is in `context_menu`.

use std::ffi::{CString, c_void};

use clap_sys::color::clap_color;
use clap_sys::ext::ambisonic::{
    CLAP_AMBISONIC_NORMALIZATION_MAXN, CLAP_AMBISONIC_NORMALIZATION_N2D,
    CLAP_AMBISONIC_NORMALIZATION_N3D, CLAP_AMBISONIC_NORMALIZATION_SN2D,
    CLAP_AMBISONIC_NORMALIZATION_SN3D, CLAP_AMBISONIC_ORDERING_ACN, CLAP_AMBISONIC_ORDERING_FUMA,
    CLAP_EXT_AMBISONIC, CLAP_EXT_AMBISONIC_COMPAT, CLAP_PORT_AMBISONIC, clap_ambisonic_config,
    clap_plugin_ambisonic,
};
use clap_sys::ext::audio_ports::{CLAP_PORT_MONO, CLAP_PORT_STEREO};
use clap_sys::ext::audio_ports_config::{
    CLAP_EXT_AUDIO_PORTS_CONFIG, CLAP_EXT_AUDIO_PORTS_CONFIG_INFO,
    CLAP_EXT_AUDIO_PORTS_CONFIG_INFO_COMPAT, clap_audio_ports_config,
    clap_plugin_audio_ports_config, clap_plugin_audio_ports_config_info,
};
use clap_sys::ext::configurable_audio_ports::{
    CLAP_EXT_CONFIGURABLE_AUDIO_PORTS, CLAP_EXT_CONFIGURABLE_AUDIO_PORTS_COMPAT,
    clap_audio_port_configuration_request, clap_plugin_configurable_audio_ports,
};
use clap_sys::ext::note_name::{CLAP_EXT_NOTE_NAME, clap_note_name, clap_plugin_note_name};
use clap_sys::ext::param_indication::{
    CLAP_EXT_PARAM_INDICATION, CLAP_EXT_PARAM_INDICATION_COMPAT,
    CLAP_PARAM_INDICATION_AUTOMATION_NONE, CLAP_PARAM_INDICATION_AUTOMATION_OVERRIDING,
    CLAP_PARAM_INDICATION_AUTOMATION_PLAYING, CLAP_PARAM_INDICATION_AUTOMATION_PRESENT,
    CLAP_PARAM_INDICATION_AUTOMATION_RECORDING, clap_plugin_param_indication,
};
use clap_sys::ext::preset_load::{
    CLAP_EXT_PRESET_LOAD, CLAP_EXT_PRESET_LOAD_COMPAT, clap_plugin_preset_load,
};
use clap_sys::ext::remote_controls::{
    CLAP_EXT_REMOTE_CONTROLS, CLAP_EXT_REMOTE_CONTROLS_COMPAT, clap_plugin_remote_controls,
    clap_remote_controls_page,
};
use clap_sys::ext::state_context::{
    CLAP_EXT_STATE_CONTEXT, CLAP_STATE_CONTEXT_FOR_DUPLICATE, CLAP_STATE_CONTEXT_FOR_PRESET,
    CLAP_STATE_CONTEXT_FOR_PROJECT, clap_plugin_state_context,
};
use clap_sys::ext::surround::{
    CLAP_EXT_SURROUND, CLAP_EXT_SURROUND_COMPAT, CLAP_PORT_SURROUND, clap_plugin_surround,
};
use clap_sys::ext::track_info::{
    CLAP_EXT_TRACK_INFO, CLAP_EXT_TRACK_INFO_COMPAT, clap_plugin_track_info,
};
use clap_sys::ext::voice_info::{
    CLAP_EXT_VOICE_INFO, CLAP_VOICE_INFO_SUPPORTS_OVERLAPPING_NOTES, clap_plugin_voice_info,
    clap_voice_info,
};
use clap_sys::stream::{clap_istream, clap_ostream};
use nova_speakers::{AmbisonicConfig, AmbisonicNormalization, AmbisonicOrdering};
use serde::{Deserialize, Serialize};

use crate::error::{HostError, accepted};
use crate::host::TrackInfo;
use crate::instance::{AudioPortInfo, ClapInstance};
use crate::limits::MAX_PORT_CHANNELS;
use crate::presets::{PresetLocation, location_text, optional_ptr};
use crate::strings::{c_string, fixed_text, text};

mod context_menu;

pub use context_menu::MenuItem;

/// One of the plugin's audio-port configurations (CLAP audio-ports-config).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioPortsConfig {
    /// The configuration's ID, for [`ClapInstance::select_audio_port_config`].
    pub id: u32,
    /// Display name (`"Stereo"`, `"5.1"`...).
    pub name: String,
    /// Number of audio input ports.
    pub input_ports: u32,
    /// Number of audio output ports.
    pub output_ports: u32,
    /// The main input's channel count and port type, if it has one.
    pub main_input: Option<(u32, String)>,
    /// The main output's channel count and port type, if it has one.
    pub main_output: Option<(u32, String)>,
}

/// The layout asked of one port, or that a port has (CLAP configurable-audio-ports'
/// terms, which every format is translated to).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PortLayout {
    /// A bare channel count.
    Channels,
    /// CLAP's mono port type (one channel).
    Mono,
    /// CLAP's stereo port type (two channels).
    Stereo,
    /// Surround with this CLAP channel map (`CLAP_SURROUND_*` per channel).
    Surround(Vec<u8>),
    /// Ambisonic with CLAP's ordering and normalisation (`CLAP_AMBISONIC_*`).
    Ambisonic {
        /// Channel ordering (`CLAP_AMBISONIC_ORDERING_*`).
        ordering: u32,
        /// Normalisation (`CLAP_AMBISONIC_NORMALIZATION_*`).
        normalization: u32,
    },
}

impl PortLayout {
    /// The layout of an ambisonic configuration.
    pub fn ambisonic(config: AmbisonicConfig) -> Self {
        Self::Ambisonic {
            ordering: match config.ordering {
                AmbisonicOrdering::FuMa => CLAP_AMBISONIC_ORDERING_FUMA,
                AmbisonicOrdering::Acn => CLAP_AMBISONIC_ORDERING_ACN,
            },
            normalization: match config.normalization {
                AmbisonicNormalization::MaxN => CLAP_AMBISONIC_NORMALIZATION_MAXN,
                AmbisonicNormalization::Sn3d => CLAP_AMBISONIC_NORMALIZATION_SN3D,
                AmbisonicNormalization::N3d => CLAP_AMBISONIC_NORMALIZATION_N3D,
                AmbisonicNormalization::Sn2d => CLAP_AMBISONIC_NORMALIZATION_SN2D,
                AmbisonicNormalization::N2d => CLAP_AMBISONIC_NORMALIZATION_N2D,
            },
        }
    }

    /// An ambisonic layout's configuration; `None` for any other layout, or CLAP numbers
    /// that name no ordering or normalisation.
    pub fn ambisonic_config(&self) -> Option<AmbisonicConfig> {
        let Self::Ambisonic {
            ordering,
            normalization,
        } = *self
        else {
            return None;
        };
        Some(AmbisonicConfig {
            ordering: match ordering {
                CLAP_AMBISONIC_ORDERING_FUMA => AmbisonicOrdering::FuMa,
                CLAP_AMBISONIC_ORDERING_ACN => AmbisonicOrdering::Acn,
                _ => return None,
            },
            normalization: match normalization {
                CLAP_AMBISONIC_NORMALIZATION_MAXN => AmbisonicNormalization::MaxN,
                CLAP_AMBISONIC_NORMALIZATION_SN3D => AmbisonicNormalization::Sn3d,
                CLAP_AMBISONIC_NORMALIZATION_N3D => AmbisonicNormalization::N3d,
                CLAP_AMBISONIC_NORMALIZATION_SN2D => AmbisonicNormalization::Sn2d,
                CLAP_AMBISONIC_NORMALIZATION_N2D => AmbisonicNormalization::N2d,
                _ => return None,
            },
        })
    }

    /// Whether `channels` channels can be this layout: one for mono, two for stereo, one
    /// position per channel for surround, a full sphere's count for ambisonics.
    pub fn fits(&self, channels: u32) -> bool {
        channels > 0
            && match self {
                Self::Channels => true,
                Self::Mono => channels == 1,
                Self::Stereo => channels == 2,
                Self::Surround(map) => map.len() == channels as usize,
                Self::Ambisonic { .. } => nova_speakers::ambisonic_order(channels).is_some(),
            }
    }
}

/// A request for one port's layout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortRequest {
    /// True for an input port, false for an output port.
    pub is_input: bool,
    /// The port's index on its side.
    pub port_index: u32,
    /// The channel count asked for; a [`PortLayout::Surround`] map must have this many
    /// entries.
    pub channels: u32,
    /// The layout asked for.
    pub layout: PortLayout,
}

/// One audio port as the plugin has it now: what its channels carry, and so how much of a
/// [`PortRequest`] the plugin took.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortShape {
    /// Channel count.
    pub channels: u32,
    /// What the channels carry; [`PortLayout::Channels`] when the plugin doesn't say.
    pub layout: PortLayout,
}

impl PortShape {
    /// A port known only by its channel count: mono for one channel, stereo for two, a
    /// bare count otherwise.
    pub fn of_channels(channels: u32) -> Self {
        let layout = match channels {
            1 => PortLayout::Mono,
            2 => PortLayout::Stereo,
            _ => PortLayout::Channels,
        };
        Self { channels, layout }
    }

    /// The speaker position of each channel, when the layout names them (mono has none:
    /// its one channel is every speaker's).
    pub fn positions(&self) -> Option<&[u8]> {
        const STEREO: [u8; 2] = [0, 1];
        match &self.layout {
            PortLayout::Stereo => Some(&STEREO),
            PortLayout::Surround(map) if map.len() == self.channels as usize => Some(map),
            _ => None,
        }
    }
}

/// Every audio port's shape, main port first on each side.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortShapes {
    /// The input ports, in port order.
    pub inputs: Vec<PortShape>,
    /// The output ports, in port order.
    pub outputs: Vec<PortShape>,
}

/// What every format needs of a set of requests before it is asked: one request per
/// port, each a channel count its layout [`fits`](PortLayout::fits), and no more channels
/// than a port may have.
pub(crate) fn check_requests(requests: &[PortRequest]) -> Result<(), HostError> {
    for (index, request) in requests.iter().enumerate() {
        let side = if request.is_input { "input" } else { "output" };
        let port = request.port_index;
        if requests[..index]
            .iter()
            .any(|other| other.is_input == request.is_input && other.port_index == port)
        {
            return Err(HostError::InvalidArgument(format!(
                "two requests for {side} port {port}"
            )));
        }
        if request.channels > MAX_PORT_CHANNELS || !request.layout.fits(request.channels) {
            return Err(HostError::InvalidArgument(format!(
                "{side} port {port}: {} channels can't be {:?}",
                request.channels, request.layout
            )));
        }
    }
    Ok(())
}

/// A page of eight parameters for a controller (CLAP remote-controls).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteControlsPage {
    /// The section the page belongs to, for grouping pages.
    pub section: String,
    /// The page's ID, stable across sessions.
    pub id: u32,
    /// Display name.
    pub name: String,
    /// The parameter in each slot. CLAP doesn't fix a value for an empty slot;
    /// `CLAP_INVALID_ID` (`u32::MAX`) is the convention, and what Nova plugins write.
    pub params: [u32; 8],
    /// Whether the page belongs to the current preset rather than the plugin as a whole.
    pub for_preset: bool,
}

/// A note's name (drum maps).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteName {
    /// The name to show for the note.
    pub name: String,
    /// The note port it applies to; -1 for every port.
    pub port: i16,
    /// The MIDI key (0-127) it applies to; -1 for every key.
    pub key: i16,
    /// The MIDI channel (0-15) it applies to; -1 for every channel.
    pub channel: i16,
}

/// An instrument's voices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoiceInfo {
    /// Voices the instrument plays with now (its polyphony setting).
    pub voice_count: u32,
    /// The most voices it can be set to.
    pub voice_capacity: u32,
    /// Whether it can play the same key on the same channel more than once at a time.
    pub supports_overlapping_notes: bool,
}

/// How a parameter is automated, for the plugin to show (CLAP param-indication).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutomationState {
    /// The parameter has no automation.
    None,
    /// It has automation, but it isn't playing (the transport is stopped, say).
    Present,
    /// Its automation is playing.
    Playing,
    /// Its automation is being recorded.
    Recording,
    /// The user is overriding its automation.
    Overriding,
}

/// What a state is saved for (CLAP state-context).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateContext {
    /// Saved as a preset, to load into another project or instance.
    Preset,
    /// Saved to duplicate the instance within the same project.
    Duplicate,
    /// Saved with the project.
    Project,
}

fn color([red, green, blue, alpha]: [u8; 4]) -> clap_color {
    clap_color {
        alpha,
        red,
        green,
        blue,
    }
}

impl ClapInstance {
    fn ext_either<T>(&self, id: &std::ffi::CStr, compat: &std::ffi::CStr) -> Option<&T> {
        self.extension::<T>(id)
            .or_else(|| self.extension::<T>(compat))
    }

    /// The plugin's audio-port configurations: the bus layouts it supports, as named sets.
    pub fn audio_port_configs(&self) -> Vec<AudioPortsConfig> {
        let Some(ext) =
            self.extension::<clap_plugin_audio_ports_config>(CLAP_EXT_AUDIO_PORTS_CONFIG)
        else {
            return Vec::new();
        };
        let (Some(count), Some(get)) = (ext.count, ext.get) else {
            return Vec::new();
        };
        // SAFETY: main thread, a live plugin; `count` takes no pointers.
        let count = unsafe { count(self.plugin()) }.min(crate::instance::MAX_LISTED);
        (0..count)
            .filter_map(|index| {
                // SAFETY: plain data for the plugin to fill.
                let mut config: clap_audio_ports_config = unsafe { std::mem::zeroed() };
                // SAFETY: main thread, a live plugin; `config` is a local the plugin fills during
                // the call.
                unsafe { get(self.plugin(), index, &mut config) }.then(|| AudioPortsConfig {
                    id: config.id,
                    name: fixed_text(&config.name),
                    input_ports: config.input_port_count,
                    output_ports: config.output_port_count,
                    main_input: config.has_main_input.then(|| {
                        (
                            config.main_input_channel_count,
                            text(config.main_input_port_type),
                        )
                    }),
                    main_output: config.has_main_output.then(|| {
                        (
                            config.main_output_channel_count,
                            text(config.main_output_port_type),
                        )
                    }),
                })
            })
            .collect()
    }

    /// The configuration in use (CLAP audio-ports-config-info), if the plugin says.
    pub fn current_audio_port_config(&self) -> Option<u32> {
        let ext = self.ext_either::<clap_plugin_audio_ports_config_info>(
            CLAP_EXT_AUDIO_PORTS_CONFIG_INFO,
            CLAP_EXT_AUDIO_PORTS_CONFIG_INFO_COMPAT,
        )?;
        // SAFETY: main thread, a live plugin; `current_config` takes no pointers.
        Some(unsafe { (ext.current_config?)(self.plugin()) })
    }

    /// Switches to a configuration (inactive only). The ports change: read them again.
    ///
    /// # Errors
    ///
    /// - [`HostError::Active`] if the plugin is active.
    /// - [`HostError::Unsupported`] if it lacks audio-ports-config or its `select`.
    /// - [`HostError::Refused`] if it refuses the ID.
    pub fn select_audio_port_config(&mut self, id: u32) -> Result<(), HostError> {
        if self.is_active() {
            return Err(HostError::Active);
        }
        let ext = self
            .extension::<clap_plugin_audio_ports_config>(CLAP_EXT_AUDIO_PORTS_CONFIG)
            .ok_or(HostError::Unsupported("clap.audio-ports-config"))?;
        let select = ext
            .select
            .ok_or(HostError::Unsupported("audio-ports-config.select"))?;
        accepted(
            // SAFETY: main thread, a live plugin; `select` takes the ID by value (the plugin
            // refuses one it doesn't know).
            unsafe { select(self.plugin(), id) },
            "audio-ports-config.select",
        )
    }

    fn port_requests<R>(
        &self,
        requests: &[PortRequest],
        call: impl FnOnce(&[clap_audio_port_configuration_request]) -> R,
    ) -> R {
        let ambisonic: Vec<clap_ambisonic_config> = requests
            .iter()
            .map(|request| match request.layout {
                PortLayout::Ambisonic {
                    ordering,
                    normalization,
                } => clap_ambisonic_config {
                    ordering,
                    normalization,
                },
                _ => clap_ambisonic_config {
                    ordering: 0,
                    normalization: 0,
                },
            })
            .collect();
        let raw: Vec<clap_audio_port_configuration_request> = requests
            .iter()
            .zip(&ambisonic)
            .map(|(request, ambisonic)| {
                let (port_type, details) = match &request.layout {
                    PortLayout::Channels => (std::ptr::null(), std::ptr::null()),
                    PortLayout::Mono => (CLAP_PORT_MONO.as_ptr(), std::ptr::null()),
                    PortLayout::Stereo => (CLAP_PORT_STEREO.as_ptr(), std::ptr::null()),
                    PortLayout::Surround(map) => {
                        (CLAP_PORT_SURROUND.as_ptr(), map.as_ptr() as *const c_void)
                    }
                    PortLayout::Ambisonic { .. } => (
                        CLAP_PORT_AMBISONIC.as_ptr(),
                        ambisonic as *const clap_ambisonic_config as *const c_void,
                    ),
                };
                clap_audio_port_configuration_request {
                    is_input: request.is_input,
                    port_index: request.port_index,
                    channel_count: request.channels,
                    port_type,
                    port_details: details,
                }
            })
            .collect();
        call(&raw)
    }

    fn configurable(&self) -> Option<&clap_plugin_configurable_audio_ports> {
        self.ext_either(
            CLAP_EXT_CONFIGURABLE_AUDIO_PORTS,
            CLAP_EXT_CONFIGURABLE_AUDIO_PORTS_COMPAT,
        )
    }

    /// Whether the plugin would take these port layouts.
    pub fn can_configure_audio_ports(&self, requests: &[PortRequest]) -> bool {
        let Some(can) = self
            .configurable()
            .and_then(|ext| ext.can_apply_configuration)
        else {
            return false;
        };
        check_requests(requests).is_ok()
            // SAFETY: main thread, a live plugin; `raw` is the request array `port_requests` built,
            // alive for the call with its channel maps, and the length passed is its own.
            && self.port_requests(requests, |raw| unsafe {
                can(self.plugin(), raw.as_ptr(), raw.len() as u32)
            })
    }

    /// Applies port layouts, all or none (inactive only); ports not named keep theirs.
    /// The ports change: read them again.
    ///
    /// # Errors
    ///
    /// - [`HostError::Active`] if the plugin is active.
    /// - [`HostError::InvalidArgument`] for two requests for one port, or a channel count
    ///   the layout can't have (a surround map's length isn't it, say).
    /// - [`HostError::Unsupported`] if it lacks configurable-audio-ports or its
    ///   `apply_configuration`.
    /// - [`HostError::Refused`] if it refuses the layouts.
    pub fn configure_audio_ports(&mut self, requests: &[PortRequest]) -> Result<(), HostError> {
        if self.is_active() {
            return Err(HostError::Active);
        }
        check_requests(requests)?;
        let apply = self
            .configurable()
            .ok_or(HostError::Unsupported("clap.configurable-audio-ports"))?
            .apply_configuration
            .ok_or(HostError::Unsupported(
                "configurable-audio-ports.apply_configuration",
            ))?;
        // SAFETY: main thread, a live plugin; `raw` is the request array `port_requests` built,
        // alive for the call with its channel maps, and the length passed is its own.
        let applied = self.port_requests(requests, |raw| unsafe {
            apply(self.plugin(), raw.as_ptr(), raw.len() as u32)
        });
        accepted(applied, "configurable-audio-ports.apply_configuration")
    }

    /// Every audio port's shape: its port type, with the surround extension's channel
    /// map or the ambisonic extension's configuration.
    pub fn port_shapes(&self) -> PortShapes {
        let side = |is_input| {
            self.audio_ports(is_input)
                .iter()
                .enumerate()
                .map(|(index, port)| self.port_shape(is_input, index as u32, port))
                .collect()
        };
        PortShapes {
            inputs: side(true),
            outputs: side(false),
        }
    }

    fn port_shape(&self, is_input: bool, index: u32, port: &AudioPortInfo) -> PortShape {
        let channels = port.channels;
        let layout = match port.port_type.as_str() {
            "mono" => Some(PortLayout::Mono),
            "stereo" => Some(PortLayout::Stereo),
            "surround" => self.channel_map(is_input, index).map(PortLayout::Surround),
            "ambisonic" => {
                self.ambisonic_config(is_input, index)
                    .map(|(ordering, normalization)| PortLayout::Ambisonic {
                        ordering,
                        normalization,
                    })
            }
            _ => None,
        };
        PortShape {
            channels,
            layout: layout
                .filter(|layout| layout.fits(channels))
                .unwrap_or(PortLayout::Channels),
        }
    }

    /// A surround port's channel map (`CLAP_SURROUND_*` per channel).
    pub fn channel_map(&self, is_input: bool, port: u32) -> Option<Vec<u8>> {
        let ext =
            self.ext_either::<clap_plugin_surround>(CLAP_EXT_SURROUND, CLAP_EXT_SURROUND_COMPAT)?;
        let get = ext.get_channel_map?;
        let mut map = vec![0_u8; 64];
        // SAFETY: main thread, a live plugin; the plugin writes at most the capacity passed, which
        // is `map`'s length.
        let count = unsafe {
            get(
                self.plugin(),
                is_input,
                port,
                map.as_mut_ptr(),
                map.len() as u32,
            )
        };
        map.truncate((count as usize).min(64));
        (!map.is_empty()).then_some(map)
    }

    /// An ambisonic port's `(ordering, normalization)` (`CLAP_AMBISONIC_*`).
    pub fn ambisonic_config(&self, is_input: bool, port: u32) -> Option<(u32, u32)> {
        let ext = self
            .ext_either::<clap_plugin_ambisonic>(CLAP_EXT_AMBISONIC, CLAP_EXT_AMBISONIC_COMPAT)?;
        let mut config = clap_ambisonic_config {
            ordering: 0,
            normalization: 0,
        };
        // SAFETY: main thread, a live plugin; `config` is a local the plugin fills during the call.
        unsafe { (ext.get_config?)(self.plugin(), is_input, port, &mut config) }
            .then_some((config.ordering, config.normalization))
    }

    /// Loads a preset (CLAP preset-load: a factory preset by key with
    /// [`PresetLocation::Plugin`], or a preset file). The plugin confirms through
    /// [`HostRequest::PresetLoaded`](crate::HostRequest::PresetLoaded) at the next `poll`.
    ///
    /// # Errors
    ///
    /// - [`HostError::Unsupported`] if the plugin lacks preset-load or its `from_location`.
    /// - [`HostError::InvalidArgument`] if the path or the key contains a NUL.
    /// - [`HostError::Refused`] if the plugin refuses the preset.
    pub fn load_preset(
        &mut self,
        location: &PresetLocation,
        load_key: &str,
    ) -> Result<(), HostError> {
        let ext = self
            .ext_either::<clap_plugin_preset_load>(
                CLAP_EXT_PRESET_LOAD,
                CLAP_EXT_PRESET_LOAD_COMPAT,
            )
            .ok_or(HostError::Unsupported("clap.preset-load"))?;
        let load = ext
            .from_location
            .ok_or(HostError::Unsupported("preset-load.from_location"))?;
        let path = location_text(location);
        if matches!(location, PresetLocation::File(_)) && path.is_none() {
            return Err(HostError::InvalidArgument(
                "preset path contains NUL".into(),
            ));
        }
        let key = CString::new(load_key)
            .map_err(|_| HostError::InvalidArgument("load key contains NUL".into()))?;
        // SAFETY: main thread, a live plugin; the location (null or a NUL-terminated path) and the
        // key are owned by this frame and outlive the call.
        let ok = unsafe {
            load(
                self.plugin(),
                location.kind(),
                optional_ptr(&path),
                key.as_ptr(),
            )
        };
        accepted(ok, "preset-load.from_location")
    }

    /// The plugin's remote-control pages.
    pub fn remote_control_pages(&self) -> Vec<RemoteControlsPage> {
        let Some(ext) = self.ext_either::<clap_plugin_remote_controls>(
            CLAP_EXT_REMOTE_CONTROLS,
            CLAP_EXT_REMOTE_CONTROLS_COMPAT,
        ) else {
            return Vec::new();
        };
        let (Some(count), Some(get)) = (ext.count, ext.get) else {
            return Vec::new();
        };
        // SAFETY: main thread, a live plugin; `count` takes no pointers.
        let count = unsafe { count(self.plugin()) }.min(crate::instance::MAX_LISTED);
        (0..count)
            .filter_map(|index| {
                // SAFETY: plain data for the plugin to fill.
                let mut page: clap_remote_controls_page = unsafe { std::mem::zeroed() };
                // SAFETY: main thread, a live plugin; `page` is a local the plugin fills during the
                // call.
                unsafe { get(self.plugin(), index, &mut page) }.then(|| RemoteControlsPage {
                    section: fixed_text(&page.section_name),
                    id: page.page_id,
                    name: fixed_text(&page.page_name),
                    params: page.param_ids,
                    for_preset: page.is_for_preset,
                })
            })
            .collect()
    }

    /// The plugin's note names (a drum map).
    pub fn note_names(&self) -> Vec<NoteName> {
        let Some(ext) = self.extension::<clap_plugin_note_name>(CLAP_EXT_NOTE_NAME) else {
            return Vec::new();
        };
        let (Some(count), Some(get)) = (ext.count, ext.get) else {
            return Vec::new();
        };
        // SAFETY: main thread, a live plugin; `count` takes no pointers.
        let count = unsafe { count(self.plugin()) }.min(crate::instance::MAX_LISTED);
        (0..count)
            .filter_map(|index| {
                // SAFETY: plain data for the plugin to fill.
                let mut name: clap_note_name = unsafe { std::mem::zeroed() };
                // SAFETY: main thread, a live plugin; `name` is a local the plugin fills during the
                // call.
                unsafe { get(self.plugin(), index, &mut name) }.then(|| NoteName {
                    name: fixed_text(&name.name),
                    port: name.port,
                    key: name.key,
                    channel: name.channel,
                })
            })
            .collect()
    }

    /// An instrument's voice count and capacity (CLAP voice-info; read it while active).
    pub fn voice_info(&self) -> Option<VoiceInfo> {
        let ext = self.extension::<clap_plugin_voice_info>(CLAP_EXT_VOICE_INFO)?;
        let mut info = clap_voice_info {
            voice_count: 0,
            voice_capacity: 0,
            flags: 0,
        };
        // SAFETY: main thread, a live plugin; `info` is a local the plugin fills during the call.
        unsafe { (ext.get?)(self.plugin(), &mut info) }.then_some(VoiceInfo {
            voice_count: info.voice_count,
            voice_capacity: info.voice_capacity,
            supports_overlapping_notes: info.flags & CLAP_VOICE_INFO_SUPPORTS_OVERLAPPING_NOTES
                != 0,
        })
    }

    /// Tells the plugin about its track (name, colour, channels): it reads it through the
    /// host's track-info extension, and is told it changed. Returns whether the plugin
    /// listens for track info.
    pub fn set_track_info(&mut self, info: TrackInfo) -> bool {
        *self
            .handle
            .shared
            .track
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(info);
        match self
            .ext_either::<clap_plugin_track_info>(CLAP_EXT_TRACK_INFO, CLAP_EXT_TRACK_INFO_COMPAT)
            .and_then(|ext| ext.changed)
        {
            Some(changed) => {
                // SAFETY: main thread.
                unsafe { changed(self.plugin()) };
                true
            }
            None => false,
        }
    }

    fn indication(&self) -> Option<&clap_plugin_param_indication> {
        self.ext_either(CLAP_EXT_PARAM_INDICATION, CLAP_EXT_PARAM_INDICATION_COMPAT)
    }

    /// Tells the plugin a parameter is (or no longer is) mapped to a hardware control,
    /// with the control's colour, label and description. Returns whether it listens.
    pub fn indicate_mapping(
        &mut self,
        param_id: u32,
        mapping: Option<(Option<[u8; 4]>, &str, &str)>,
    ) -> bool {
        let Some(set) = self.indication().and_then(|ext| ext.set_mapping) else {
            return false;
        };
        let (rgba, label, description) = mapping.unwrap_or((None, "", ""));
        let label = c_string(label);
        let description = c_string(description);
        let rgba = rgba.map(color);
        // SAFETY: main thread; the strings and colour outlive the call.
        unsafe {
            set(
                self.plugin(),
                param_id,
                mapping.is_some(),
                rgba.as_ref()
                    .map_or(std::ptr::null(), |c| c as *const clap_color),
                label.as_ptr(),
                description.as_ptr(),
            )
        };
        true
    }

    /// Tells the plugin how a parameter is automated. Returns whether it listens.
    pub fn indicate_automation(
        &mut self,
        param_id: u32,
        state: AutomationState,
        rgba: Option<[u8; 4]>,
    ) -> bool {
        let Some(set) = self.indication().and_then(|ext| ext.set_automation) else {
            return false;
        };
        let state = match state {
            AutomationState::None => CLAP_PARAM_INDICATION_AUTOMATION_NONE,
            AutomationState::Present => CLAP_PARAM_INDICATION_AUTOMATION_PRESENT,
            AutomationState::Playing => CLAP_PARAM_INDICATION_AUTOMATION_PLAYING,
            AutomationState::Recording => CLAP_PARAM_INDICATION_AUTOMATION_RECORDING,
            AutomationState::Overriding => CLAP_PARAM_INDICATION_AUTOMATION_OVERRIDING,
        };
        let rgba = rgba.map(color);
        // SAFETY: main thread; the colour outlives the call.
        unsafe {
            set(
                self.plugin(),
                param_id,
                state,
                rgba.as_ref()
                    .map_or(std::ptr::null(), |c| c as *const clap_color),
            )
        };
        true
    }

    fn state_context(&self) -> Option<&clap_plugin_state_context> {
        self.extension::<clap_plugin_state_context>(CLAP_EXT_STATE_CONTEXT)
    }

    /// Saves state for a purpose (CLAP state-context); plugins without it save their
    /// plain state.
    ///
    /// # Errors
    ///
    /// [`HostError::Refused`] if the plugin refuses to save; without state-context, the
    /// errors of [`save_state`](Self::save_state).
    pub fn save_state_for(&self, context: StateContext) -> Result<Vec<u8>, HostError> {
        let Some(save) = self.state_context().and_then(|ext| ext.save) else {
            return self.save_state();
        };
        let mut bytes = Vec::new();
        let stream = clap_ostream {
            ctx: &mut bytes as *mut Vec<u8> as *mut c_void,
            write: Some(crate::instance::write_stream),
        };
        // SAFETY: main thread, a live plugin; `stream` and the `Vec` its context points at outlive
        // the call, and `write_stream` treats the context as exactly that `Vec`.
        if unsafe { save(self.plugin(), &stream, context_type(context)) } {
            Ok(bytes)
        } else {
            Err(HostError::Refused("state-context.save"))
        }
    }

    /// Loads state saved for a purpose; plugins without state-context load it plainly.
    ///
    /// # Errors
    ///
    /// [`HostError::Refused`] if the plugin refuses the state; without state-context, the
    /// errors of [`load_state`](Self::load_state).
    pub fn load_state_for(&mut self, context: StateContext, bytes: &[u8]) -> Result<(), HostError> {
        let Some(load) = self.state_context().and_then(|ext| ext.load) else {
            return self.load_state(bytes);
        };
        let mut cursor = crate::instance::ReadCursor { bytes, position: 0 };
        let stream = clap_istream {
            ctx: &mut cursor as *mut crate::instance::ReadCursor<'_> as *mut c_void,
            read: Some(crate::instance::read_stream),
        };
        accepted(
            // SAFETY: main thread, a live plugin; `stream` and the cursor its context points at
            // outlive the call, and `read_stream` treats the context as exactly that cursor.
            unsafe { load(self.plugin(), &stream, context_type(context)) },
            "state-context.load",
        )
    }
}

impl ClapInstance {
    /// The file descriptors the plugin asked the host to watch (posix-fd-support), with
    /// their `CLAP_POSIX_FD_*` flags: for a host that runs its own event loop. `poll`
    /// polls them otherwise.
    pub fn posix_fds(&self) -> Vec<(i32, u32)> {
        self.handle
            .shared
            .fds
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    /// Tells the plugin an fd it registered is ready (`CLAP_POSIX_FD_*` flags).
    pub fn notify_fd(&mut self, fd: i32, flags: u32) {
        use clap_sys::ext::posix_fd_support::{
            CLAP_EXT_POSIX_FD_SUPPORT, clap_plugin_posix_fd_support,
        };
        if let Some(on_fd) = self
            .extension::<clap_plugin_posix_fd_support>(CLAP_EXT_POSIX_FD_SUPPORT)
            .and_then(|ext| ext.on_fd)
        {
            // SAFETY: main thread.
            unsafe { on_fd(self.plugin(), fd, flags) };
        }
    }

    /// Polls the registered fds without waiting and calls the plugin for the ready ones.
    #[cfg(unix)]
    pub(crate) fn service_fds(&mut self) {
        use clap_sys::ext::posix_fd_support::{
            CLAP_POSIX_FD_ERROR, CLAP_POSIX_FD_READ, CLAP_POSIX_FD_WRITE,
        };
        let fds = self.posix_fds();
        if fds.is_empty() {
            return;
        }
        let mut polled: Vec<libc::pollfd> = fds
            .iter()
            .map(|&(fd, flags)| libc::pollfd {
                fd,
                events: (if flags & CLAP_POSIX_FD_READ != 0 {
                    libc::POLLIN
                } else {
                    0
                }) | (if flags & CLAP_POSIX_FD_WRITE != 0 {
                    libc::POLLOUT
                } else {
                    0
                }),
                revents: 0,
            })
            .collect();
        // SAFETY: a valid array of pollfds; zero timeout.
        let ready = unsafe { libc::poll(polled.as_mut_ptr(), polled.len() as libc::nfds_t, 0) };
        if ready <= 0 {
            return;
        }
        for (entry, &(_, wanted)) in polled.iter().zip(&fds) {
            let mut flags = 0;
            if entry.revents & libc::POLLIN != 0 {
                flags |= CLAP_POSIX_FD_READ;
            }
            if entry.revents & libc::POLLOUT != 0 {
                flags |= CLAP_POSIX_FD_WRITE;
            }
            if entry.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                flags |= CLAP_POSIX_FD_ERROR;
            }
            flags &= wanted | CLAP_POSIX_FD_ERROR;
            if flags != 0 {
                self.notify_fd(entry.fd, flags);
            }
        }
    }
}

fn context_type(context: StateContext) -> u32 {
    match context {
        StateContext::Preset => CLAP_STATE_CONTEXT_FOR_PRESET,
        StateContext::Duplicate => CLAP_STATE_CONTEXT_FOR_DUPLICATE,
        StateContext::Project => CLAP_STATE_CONTEXT_FOR_PROJECT,
    }
}
