//! One interface over every hosted format: a plugin instance made from a description.

mod in_process;

use std::path::Path;

use nova_graph::Node;

pub use self::in_process::InProcessPlugin;
use crate::description::{NotePorts, PluginDescription, PluginFormat};
use crate::error::HostError;
use crate::extensions::{
    MenuChoice, MenuItem, NoteName, PopupMenu, PortRequest, PortShapes, RemoteControlsPage,
    VoiceInfo,
};
use crate::host::{ContextMenuTarget, HostInfo, HostRequest, TrackInfo};
use crate::instance::{ClapInstance, Tail};
use crate::params::ParamInfo;
#[cfg(any(feature = "vst3", target_os = "macos"))]
use crate::plugin_presets::read_preset_file;
use crate::plugin_presets::{PluginPreset, PresetRef};

/// A hosted plugin of any format, main-thread half. Values are in the format's own
/// units: CLAP's and AU's plain values, VST3's normalised ones (see each
/// [`ParamInfo`]'s range).
pub trait HostedPlugin {
    /// The plugin's format.
    fn format(&self) -> PluginFormat;
    /// The plugin's display name.
    fn name(&self) -> String;
    /// The plugin's parameters, read from the plugin on each call.
    fn params(&self) -> Vec<ParamInfo>;
    /// A parameter's current value; `None` for an ID the plugin doesn't know (a VST3
    /// plugin always answers).
    fn param_value(&self, id: u32) -> Option<f64>;
    /// Sets a parameter. While active it reaches the audio half at its next block.
    ///
    /// # Errors
    ///
    /// [`HostError::InvalidArgument`] for a non-finite value; otherwise the format's own
    /// refusal (a full change queue, a refused flush, an Audio Unit `OSStatus`).
    fn set_param(&mut self, id: u32, value: f64) -> Result<(), HostError>;
    /// The plugin's text for `value` of parameter `id`; `None` if it gives none.
    fn param_to_text(&self, id: u32, value: f64) -> Option<String>;
    /// The plugin's state, as bytes [`load_state`](Self::load_state) takes back.
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] if the plugin can't save state, or the format's error
    /// when it refuses to.
    fn save_state(&self) -> Result<Vec<u8>, HostError>;
    /// Restores state from [`save_state`](Self::save_state).
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] if the plugin can't load state, [`HostError::State`] if
    /// the bytes aren't a state of this format, or the format's error when the plugin
    /// refuses them.
    fn load_state(&mut self, bytes: &[u8]) -> Result<(), HostError>;
    /// Whether the plugin is active (its audio half exists).
    fn is_active(&self) -> bool;
    /// Activates the plugin and returns its audio half as a graph node. Dropping the node
    /// deactivates the plugin.
    ///
    /// # Errors
    ///
    /// - [`HostError::Active`] if it is already active.
    /// - [`HostError::InvalidArgument`] for a sample rate or block size out of range.
    /// - [`HostError::Misbehaved`] if its ports or latency are out of bounds.
    /// - The format's error when the plugin refuses to activate.
    fn activate(&mut self, sample_rate: f64, max_block: u32) -> Result<Box<dyn Node>, HostError>;
    /// Runs main-thread work and returns what the plugin asked for.
    fn poll(&mut self) -> Vec<HostRequest>;
    /// Asks for audio port layouts, all or none (inactive only); ports not named keep
    /// theirs. Read [`port_shapes`](Self::port_shapes) after: a format may describe what it
    /// took in its own terms (a VST3 bus asked for six channels has 5.1's speakers).
    ///
    /// # Errors
    ///
    /// - [`HostError::Active`] if the plugin is active.
    /// - [`HostError::InvalidArgument`] for a port it doesn't have, two requests for one
    ///   port, a channel count the layout can't have, or a layout the format can't
    ///   express (a VST3 channel map out of speaker order, say).
    /// - [`HostError::Unsupported`] if the plugin can't be configured (a CLAP plugin
    ///   without configurable-audio-ports).
    /// - The format's refusal ([`HostError::Refused`], an Audio Unit's
    ///   [`HostError::Status`]); the ports are then as they were.
    fn configure_ports(&mut self, requests: &[PortRequest]) -> Result<(), HostError>;
    /// Every audio port's channel count and layout, read from the plugin on each call.
    fn port_shapes(&self) -> PortShapes;
    /// The note ports and the dialects they take and send, read from the plugin on each
    /// call (after [`HostRequest::NotePortsRescan`], say): CLAP's note ports, VST3's event
    /// buses (CLAP-style notes and MIDI), an Audio Unit's MIDI (with MPE or MIDI 2.0 when
    /// it takes them), LV2's MIDI atom ports.
    fn note_ports(&self) -> NotePorts;
    /// Renders offline (faster or slower than real time, where the plugin may use costlier
    /// algorithms) or in real time, from now on. A VST3 plugin takes the mode when it is
    /// activated, so while active it applies from the next activation; out of process,
    /// the host also waits for every block offline instead of dropping a late one.
    ///
    /// # Errors
    ///
    /// [`HostError::Refused`] when the plugin refuses the mode (a CLAP plugin with a hard
    /// real-time requirement, an Audio Unit that doesn't take `OfflineRender`); out of
    /// process, the helper's errors.
    fn set_offline(&mut self, offline: bool) -> Result<(), HostError>;
    /// The plugin's own presets, for a browser: CLAP preset discovery, VST3 programs,
    /// Audio Unit factory presets ([`preset_files`](crate::preset_files) lists the preset
    /// files in the format's folders). None by default.
    fn presets(&mut self) -> Vec<PluginPreset> {
        Vec::new()
    }
    /// Loads a preset that [`presets`](Self::presets) or
    /// [`preset_files`](crate::preset_files) listed.
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] for a preset of another format or one the plugin can't
    /// load; a file that can't be read or is too big; the plugin's refusal.
    fn load_preset(&mut self, preset: &PresetRef) -> Result<(), HostError> {
        let _ = preset;
        Err(HostError::Unsupported("presets"))
    }
    /// Sets the host's own items for the plugin's context menus (CLAP context-menu, VST3
    /// `IComponentHandler3`): a plugin that builds its menu shows them with its own, and a
    /// menu it asks the host to show has them first ([`popup_menu`](Self::popup_menu)).
    /// Picking one comes back from [`poll`](Self::poll) as
    /// [`HostRequest::ContextMenuAction`]. Formats without context menus ignore them.
    fn set_context_menu_items(&mut self, items: &[MenuItem]) {
        let _ = items;
    }
    /// The menu to show after the plugin asked for one with
    /// [`HostRequest::ContextMenu`]: the host's items and the plugin's own for `target`.
    /// `None` when there is nothing to show.
    fn popup_menu(&mut self, target: ContextMenuTarget) -> Option<PopupMenu> {
        let _ = target;
        None
    }
    /// Carries out what the user did with a [`popup_menu`](Self::popup_menu): a plugin
    /// item reaches the plugin; a host item comes back from [`poll`](Self::poll) as
    /// [`HostRequest::ContextMenuAction`].
    ///
    /// # Errors
    ///
    /// The plugin's refusal of its item, or [`HostError::Unsupported`] for a format
    /// without context menus.
    fn choose_context_menu_item(
        &mut self,
        target: ContextMenuTarget,
        choice: MenuChoice,
    ) -> Result<(), HostError> {
        let _ = (target, choice);
        Err(HostError::Unsupported("context menus"))
    }
    /// The value `text` names for parameter `id`, in [`param_value`](Self::param_value)'s
    /// units: the plugin's own parser (CLAP, VST3, Audio Units), or the parameter's
    /// description (LV2: a value's label, or a number with or without its unit). `None`
    /// when it can't be read.
    fn text_to_param(&self, id: u32, text: &str) -> Option<f64> {
        let _ = (id, text);
        None
    }
    /// How long the plugin sounds after its input stops, at `sample_rate`; `None` when it
    /// doesn't say. Where the format has no way to report one (LV2) this is
    /// [`default_tail`](crate::default_tail), and [`tail_is_estimate`](Self::tail_is_estimate)
    /// says so. [`HostRequest::TailChanged`] means it changed.
    fn tail(&self, sample_rate: f64) -> Option<Tail> {
        let _ = sample_rate;
        None
    }
    /// Whether [`tail`](Self::tail) is the host's estimate rather than the plugin's own: a
    /// host may end it once the output has gone silent ([`TailWatch`](crate::TailWatch)).
    fn tail_is_estimate(&self) -> bool {
        false
    }
    /// The plugin's pages of parameters for a controller (CLAP remote-controls); none by
    /// default. [`HostRequest::RemoteControlsChanged`] means they changed.
    fn remote_control_pages(&self) -> Vec<RemoteControlsPage> {
        Vec::new()
    }
    /// The plugin's names for its notes (CLAP note-name; a drum map); none by default.
    fn note_names(&self) -> Vec<NoteName> {
        Vec::new()
    }
    /// An instrument's voice count and capacity (CLAP voice-info, read while active).
    fn voice_info(&self) -> Option<VoiceInfo> {
        None
    }
    /// Tells the plugin about the track it is on (CLAP track-info, VST3
    /// `IInfoListener`). Returns whether it listens.
    fn set_track_info(&mut self, info: &TrackInfo) -> bool {
        let _ = info;
        false
    }
    /// Whether the plugin keeps presets the user saves through it (Audio Unit v3 user
    /// presets; LV2 preset bundles in the user's LV2 folder). Other formats' user presets
    /// are files ([`preset_files`](crate::preset_files)) or the host's own.
    fn can_save_presets(&self) -> bool {
        false
    }
    /// Saves the plugin's current state as a preset named `name`, replacing one of the
    /// user's of that name; returns it as [`presets`](Self::presets) lists it.
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] when [`can_save_presets`](Self::can_save_presets) is
    /// false; [`HostError::InvalidArgument`] for an empty name; the format's refusal or
    /// an error writing the preset.
    fn save_preset(&mut self, name: &str) -> Result<PluginPreset, HostError> {
        let _ = name;
        Err(HostError::Unsupported("saving presets"))
    }
    /// Deletes a preset [`save_preset`](Self::save_preset) made.
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] for a preset that isn't a user preset of the plugin's;
    /// the format's refusal or an error removing it.
    fn delete_preset(&mut self, preset: &PresetRef) -> Result<(), HostError> {
        let _ = preset;
        Err(HostError::Unsupported("deleting presets"))
    }
}

/// The error for a preset of another format than the plugin's.
fn other_format() -> HostError {
    HostError::Unsupported("a preset of another format")
}

impl HostedPlugin for ClapInstance {
    fn format(&self) -> PluginFormat {
        PluginFormat::Clap
    }
    fn name(&self) -> String {
        self.descriptor().name.clone()
    }
    fn params(&self) -> Vec<ParamInfo> {
        ClapInstance::params(self)
    }
    fn param_value(&self, id: u32) -> Option<f64> {
        ClapInstance::param_value(self, id)
    }
    fn set_param(&mut self, id: u32, value: f64) -> Result<(), HostError> {
        ClapInstance::set_param(self, id, value)
    }
    fn param_to_text(&self, id: u32, value: f64) -> Option<String> {
        ClapInstance::param_to_text(self, id, value)
    }
    fn save_state(&self) -> Result<Vec<u8>, HostError> {
        ClapInstance::save_state(self)
    }
    fn load_state(&mut self, bytes: &[u8]) -> Result<(), HostError> {
        ClapInstance::load_state(self, bytes)
    }
    fn is_active(&self) -> bool {
        ClapInstance::is_active(self)
    }
    fn activate(&mut self, sample_rate: f64, max_block: u32) -> Result<Box<dyn Node>, HostError> {
        Ok(Box::new(ClapInstance::activate(
            self,
            sample_rate,
            1,
            max_block,
        )?))
    }
    fn poll(&mut self) -> Vec<HostRequest> {
        ClapInstance::poll(self)
    }
    fn configure_ports(&mut self, requests: &[PortRequest]) -> Result<(), HostError> {
        ClapInstance::configure_audio_ports(self, requests)
    }
    fn port_shapes(&self) -> PortShapes {
        ClapInstance::port_shapes(self)
    }
    fn note_ports(&self) -> NotePorts {
        let (inputs, outputs) = (
            ClapInstance::note_ports(self, true),
            ClapInstance::note_ports(self, false),
        );
        let dialects = |ports: &[crate::NotePortInfo]| {
            ports
                .iter()
                .fold(0, |all, port| all | port.supported_dialects)
        };
        NotePorts {
            inputs: inputs.len() as u32,
            outputs: outputs.len() as u32,
            dialects_in: dialects(&inputs),
            dialects_out: dialects(&outputs),
        }
    }
    fn set_offline(&mut self, offline: bool) -> Result<(), HostError> {
        // A plugin without the render extension has nothing to be told.
        if self
            .extension::<clap_sys::ext::render::clap_plugin_render>(
                clap_sys::ext::render::CLAP_EXT_RENDER,
            )
            .is_none()
        {
            return Ok(());
        }
        crate::error::accepted(ClapInstance::set_offline(self, offline), "render.set")
    }
    fn presets(&mut self) -> Vec<PluginPreset> {
        let id = &self.descriptor().id;
        self.handle
            .library
            .discover_presets()
            .presets
            .into_iter()
            .filter(|preset| preset.plugin_ids.is_empty() || preset.plugin_ids.contains(id))
            .map(PluginPreset::from_clap)
            .collect()
    }
    fn load_preset(&mut self, preset: &PresetRef) -> Result<(), HostError> {
        match preset {
            PresetRef::Clap { location, load_key } => {
                ClapInstance::load_preset(self, location, load_key)
            }
            _ => Err(other_format()),
        }
    }
    fn set_context_menu_items(&mut self, items: &[MenuItem]) {
        ClapInstance::set_context_menu_items(self, items.to_vec());
    }
    fn popup_menu(&mut self, target: ContextMenuTarget) -> Option<PopupMenu> {
        // A plugin without context-menu of its own still shows the host's items.
        let plugin = self.context_menu(target).unwrap_or_default();
        Some(PopupMenu {
            target,
            host: self.host_menu_items(),
            plugin,
        })
    }
    fn choose_context_menu_item(
        &mut self,
        target: ContextMenuTarget,
        choice: MenuChoice,
    ) -> Result<(), HostError> {
        match choice {
            MenuChoice::Host(action) => {
                self.host_menu_action(target, action);
                Ok(())
            }
            MenuChoice::Plugin(action) => self.perform_context_menu_action(target, action),
            MenuChoice::Dismissed => Ok(()),
        }
    }
    fn text_to_param(&self, id: u32, text: &str) -> Option<f64> {
        ClapInstance::text_to_param(self, id, text)
    }
    fn tail(&self, _sample_rate: f64) -> Option<Tail> {
        ClapInstance::tail(self)
    }
    fn remote_control_pages(&self) -> Vec<RemoteControlsPage> {
        ClapInstance::remote_control_pages(self)
    }
    fn note_names(&self) -> Vec<NoteName> {
        ClapInstance::note_names(self)
    }
    fn voice_info(&self) -> Option<VoiceInfo> {
        ClapInstance::voice_info(self)
    }
    fn set_track_info(&mut self, info: &TrackInfo) -> bool {
        ClapInstance::set_track_info(self, info.clone())
    }
}

#[cfg(feature = "vst3")]
impl HostedPlugin for crate::vst3::Vst3Instance {
    fn format(&self) -> PluginFormat {
        PluginFormat::Vst3
    }
    fn name(&self) -> String {
        self.info().name.clone()
    }
    fn params(&self) -> Vec<ParamInfo> {
        crate::vst3::Vst3Instance::params(self)
    }
    fn param_value(&self, id: u32) -> Option<f64> {
        Some(crate::vst3::Vst3Instance::param_value(self, id))
    }
    fn set_param(&mut self, id: u32, value: f64) -> Result<(), HostError> {
        crate::vst3::Vst3Instance::set_param(self, id, value)
    }
    fn param_to_text(&self, id: u32, value: f64) -> Option<String> {
        crate::vst3::Vst3Instance::param_to_text(self, id, value)
    }
    fn save_state(&self) -> Result<Vec<u8>, HostError> {
        crate::vst3::Vst3Instance::save_state(self)
    }
    fn load_state(&mut self, bytes: &[u8]) -> Result<(), HostError> {
        crate::vst3::Vst3Instance::load_state(self, bytes)
    }
    fn is_active(&self) -> bool {
        crate::vst3::Vst3Instance::is_active(self)
    }
    fn activate(&mut self, sample_rate: f64, max_block: u32) -> Result<Box<dyn Node>, HostError> {
        Ok(Box::new(crate::vst3::Vst3Instance::activate(
            self,
            sample_rate,
            max_block,
        )?))
    }
    fn poll(&mut self) -> Vec<HostRequest> {
        crate::vst3::Vst3Instance::poll(self)
    }
    fn configure_ports(&mut self, requests: &[PortRequest]) -> Result<(), HostError> {
        crate::vst3::Vst3Instance::configure_ports(self, requests)
    }
    fn port_shapes(&self) -> PortShapes {
        crate::vst3::Vst3Instance::port_shapes(self)
    }
    fn note_ports(&self) -> NotePorts {
        crate::vst3::Vst3Instance::note_ports(self)
    }
    fn set_offline(&mut self, offline: bool) -> Result<(), HostError> {
        crate::vst3::Vst3Instance::set_offline(self, offline);
        Ok(())
    }
    fn presets(&mut self) -> Vec<PluginPreset> {
        self.programs()
            .into_iter()
            .enumerate()
            .map(|(index, name)| PluginPreset::factory(name, PresetRef::Program { index }))
            .collect()
    }
    fn load_preset(&mut self, preset: &PresetRef) -> Result<(), HostError> {
        match preset {
            PresetRef::Program { index } => self.select_program(*index),
            PresetRef::File { path } => self.load_preset_file(&read_preset_file(path)?),
            _ => Err(other_format()),
        }
    }
    fn set_context_menu_items(&mut self, items: &[MenuItem]) {
        crate::vst3::Vst3Instance::set_context_menu_items(self, items);
    }
    fn popup_menu(&mut self, target: ContextMenuTarget) -> Option<PopupMenu> {
        // The menu the plugin popped up names its own target.
        let _ = target;
        crate::vst3::Vst3Instance::popup_menu(self)
    }
    fn choose_context_menu_item(
        &mut self,
        target: ContextMenuTarget,
        choice: MenuChoice,
    ) -> Result<(), HostError> {
        let _ = target;
        match choice {
            // The menu runs both kinds: the host's come back from `poll`.
            MenuChoice::Host(action) | MenuChoice::Plugin(action) => {
                self.perform_context_menu_item(action)
            }
            MenuChoice::Dismissed => {
                self.close_context_menu();
                Ok(())
            }
        }
    }
    fn text_to_param(&self, id: u32, text: &str) -> Option<f64> {
        crate::vst3::Vst3Instance::text_to_param(self, id, text)
    }
    fn note_names(&self) -> Vec<NoteName> {
        crate::vst3::Vst3Instance::note_names(self)
    }
    fn tail(&self, _sample_rate: f64) -> Option<Tail> {
        crate::vst3::Vst3Instance::tail(self)
    }
    fn set_track_info(&mut self, info: &TrackInfo) -> bool {
        crate::vst3::Vst3Instance::set_track_info(self, info, None).is_ok()
    }
}

#[cfg(target_os = "macos")]
impl HostedPlugin for crate::au::AuInstance {
    fn format(&self) -> PluginFormat {
        PluginFormat::Au
    }
    fn name(&self) -> String {
        self.info().vendor_and_name().1
    }
    fn params(&self) -> Vec<ParamInfo> {
        crate::au::AuInstance::params(self)
    }
    fn param_value(&self, id: u32) -> Option<f64> {
        crate::au::AuInstance::param_value(self, id).map(f64::from)
    }
    fn set_param(&mut self, id: u32, value: f64) -> Result<(), HostError> {
        crate::au::AuInstance::set_param(self, id, value as f32)
    }
    fn param_to_text(&self, id: u32, value: f64) -> Option<String> {
        crate::au::AuInstance::param_to_text(self, id, value as f32)
    }
    fn save_state(&self) -> Result<Vec<u8>, HostError> {
        crate::au::AuInstance::save_state(self)
    }
    fn load_state(&mut self, bytes: &[u8]) -> Result<(), HostError> {
        crate::au::AuInstance::load_state(self, bytes)
    }
    fn is_active(&self) -> bool {
        crate::au::AuInstance::is_active(self)
    }
    fn activate(&mut self, sample_rate: f64, max_block: u32) -> Result<Box<dyn Node>, HostError> {
        Ok(Box::new(crate::au::AuInstance::activate(
            self,
            sample_rate,
            max_block,
        )?))
    }
    fn poll(&mut self) -> Vec<HostRequest> {
        crate::au::AuInstance::poll(self)
    }
    fn configure_ports(&mut self, requests: &[PortRequest]) -> Result<(), HostError> {
        crate::au::AuInstance::configure_ports(self, requests)
    }
    fn port_shapes(&self) -> PortShapes {
        crate::au::AuInstance::port_shapes(self)
    }
    fn note_ports(&self) -> NotePorts {
        crate::au::AuInstance::note_ports(self)
    }
    fn set_offline(&mut self, offline: bool) -> Result<(), HostError> {
        crate::error::accepted(
            crate::au::AuInstance::set_offline(self, offline),
            "kAudioUnitProperty_OfflineRender",
        )
    }
    /// Factory presets, then a v3 unit's user presets.
    fn presets(&mut self) -> Vec<PluginPreset> {
        self.factory_presets()
            .into_iter()
            .map(|(number, name)| PluginPreset::factory(name, PresetRef::Factory { number }))
            .chain(self.user_presets().into_iter().map(PluginPreset::au_user))
            .collect()
    }
    fn load_preset(&mut self, preset: &PresetRef) -> Result<(), HostError> {
        match preset {
            PresetRef::Factory { number } => self.load_factory_preset(*number),
            PresetRef::AuUser { number } => self.load_user_preset(*number),
            // An `.aupreset` is the unit's class info, as a property list.
            PresetRef::File { path } => self.load_preset_file(&read_preset_file(path)?),
            _ => Err(other_format()),
        }
    }
    fn text_to_param(&self, id: u32, text: &str) -> Option<f64> {
        crate::au::AuInstance::text_to_param(self, id, text).map(f64::from)
    }
    fn tail(&self, sample_rate: f64) -> Option<Tail> {
        crate::au::AuInstance::tail(self, sample_rate)
    }
    fn can_save_presets(&self) -> bool {
        self.supports_user_presets()
    }
    fn save_preset(&mut self, name: &str) -> Result<PluginPreset, HostError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(HostError::InvalidArgument("a preset needs a name".into()));
        }
        let number = self.save_user_preset(name)?;
        Ok(PluginPreset::au_user(crate::au::AuUserPreset {
            number,
            name: name.to_owned(),
        }))
    }
    fn delete_preset(&mut self, preset: &PresetRef) -> Result<(), HostError> {
        match preset {
            PresetRef::AuUser { number } => self.delete_user_preset(*number),
            _ => Err(HostError::Unsupported(
                "deleting a preset that isn't a user preset",
            )),
        }
    }
}

/// A plugin of any format this build hosts, as its format's own type: for code that needs
/// a call only one format has. [`InProcessPlugin`] wraps it with the calls every format
/// has under one name.
#[allow(
    clippy::large_enum_variant,
    reason = "made once per load and moved once, so boxing a variant would buy nothing; \
              the lint fires only for some sets of formats"
)]
#[derive(Debug)]
#[non_exhaustive]
pub enum FormatInstance {
    /// A CLAP plugin.
    Clap(ClapInstance),
    /// A VST3 plugin.
    #[cfg(feature = "vst3")]
    Vst3(crate::vst3::Vst3Instance),
    /// An Audio Unit (v2, or v3 through the v2 API).
    #[cfg(target_os = "macos")]
    Au(crate::au::AuInstance),
    /// An LV2 plugin.
    Lv2(crate::lv2::Lv2Instance),
}

impl FormatInstance {
    /// Creates the plugin a description names, in its format. Audio Units come from the
    /// system registry, or, when the description has a bundle path, from that bundle
    /// registered for this process.
    ///
    /// # Errors
    ///
    /// As [`load_from`](Self::load_from).
    pub fn load(description: &PluginDescription, host: &HostInfo) -> Result<Self, HostError> {
        Self::load_from(&description.path, description, host)
    }

    /// [`load`](Self::load) from `path` instead of the description's own (a copy of its
    /// bundle).
    ///
    /// # Errors
    ///
    /// - [`HostError::Unsupported`] if this build doesn't host the description's format.
    /// - [`HostError::UnknownPlugin`] if an Audio Unit ID doesn't parse, or the file has no
    ///   plugin with the ID.
    /// - Any error of the format's own load: the library or bundle failing to load
    ///   ([`HostError::Scan`]), the plugin failing to be created or initialised.
    pub fn load_from(
        path: &Path,
        description: &PluginDescription,
        host: &HostInfo,
    ) -> Result<Self, HostError> {
        match description.format {
            PluginFormat::Clap => Ok(Self::Clap(ClapInstance::load(path, &description.id, host)?)),
            #[cfg(feature = "vst3")]
            PluginFormat::Vst3 => Ok(Self::Vst3(crate::vst3::Vst3Instance::load(
                path,
                Some(&description.id),
            )?)),
            #[cfg(target_os = "macos")]
            PluginFormat::Au => {
                let au = crate::au::AuDescription::from_id(&description.id)
                    .ok_or_else(|| HostError::UnknownPlugin(description.id.clone()))?;
                Ok(Self::Au(if path.as_os_str().is_empty() {
                    crate::au::AuInstance::new(au)?
                } else {
                    crate::au::AuInstance::from_bundle(path, Some(au))?
                }))
            }
            PluginFormat::Lv2 => Ok(Self::Lv2(crate::lv2::Lv2Instance::load(
                path,
                &description.id,
            )?)),
            // A format this build leaves out (no VST3 feature; Audio Units off macOS).
            #[cfg(not(all(feature = "vst3", target_os = "macos")))]
            _ => Err(HostError::Unsupported("this plugin format in this build")),
        }
    }

    /// The plugin behind the interface every format shares.
    pub fn hosted(&self) -> &dyn HostedPlugin {
        match self {
            Self::Clap(plugin) => plugin,
            #[cfg(feature = "vst3")]
            Self::Vst3(plugin) => plugin,
            #[cfg(target_os = "macos")]
            Self::Au(plugin) => plugin,
            Self::Lv2(plugin) => plugin,
        }
    }

    /// The plugin behind the interface every format shares, mutably.
    pub fn hosted_mut(&mut self) -> &mut dyn HostedPlugin {
        match self {
            Self::Clap(plugin) => plugin,
            #[cfg(feature = "vst3")]
            Self::Vst3(plugin) => plugin,
            #[cfg(target_os = "macos")]
            Self::Au(plugin) => plugin,
            Self::Lv2(plugin) => plugin,
        }
    }

    /// The plugin, boxed behind the interface every format shares.
    pub fn into_hosted(self) -> Box<dyn HostedPlugin> {
        match self {
            Self::Clap(plugin) => Box::new(plugin),
            #[cfg(feature = "vst3")]
            Self::Vst3(plugin) => Box::new(plugin),
            #[cfg(target_os = "macos")]
            Self::Au(plugin) => Box::new(plugin),
            Self::Lv2(plugin) => Box::new(plugin),
        }
    }
}

/// [`FormatInstance::load`], behind the interface every format shares.
///
/// # Errors
///
/// As [`FormatInstance::load`].
pub fn create_instance(
    description: &PluginDescription,
    host: &HostInfo,
) -> Result<Box<dyn HostedPlugin>, HostError> {
    FormatInstance::load(description, host).map(FormatInstance::into_hosted)
}
