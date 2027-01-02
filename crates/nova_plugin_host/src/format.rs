//! One interface over every hosted format: a plugin instance made from a description.

use std::path::Path;

use nova_graph::Node;
use raw_window_handle::RawWindowHandle;

use crate::description::{PluginDescription, PluginFormat};
use crate::error::HostError;
use crate::extensions::{MenuChoice, MenuItem, PopupMenu, PortRequest, PortShapes};
use crate::gui::{GuiApi, GuiResizeHints};
use crate::host::{ContextMenuTarget, HostInfo, HostRequest};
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
    fn set_offline(&mut self, offline: bool) -> Result<(), HostError> {
        crate::error::accepted(
            crate::au::AuInstance::set_offline(self, offline),
            "kAudioUnitProperty_OfflineRender",
        )
    }
    fn presets(&mut self) -> Vec<PluginPreset> {
        self.factory_presets()
            .into_iter()
            .map(|(number, name)| PluginPreset::factory(name, PresetRef::Factory { number }))
            .collect()
    }
    fn load_preset(&mut self, preset: &PresetRef) -> Result<(), HostError> {
        match preset {
            PresetRef::Factory { number } => self.load_factory_preset(*number),
            // An `.aupreset` is the unit's class info, as a property list.
            PresetRef::File { path } => self.load_preset_file(&read_preset_file(path)?),
            _ => Err(other_format()),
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

/// A plugin of any format in this process, with its embedded editor: what the formats
/// name differently (editor, tail) under one name each. Main thread only.
///
/// The format's own type stays reachable ([`instance`](Self::instance)) for calls only
/// one format has.
#[derive(Debug)]
pub struct InProcessPlugin {
    /// An Audio Unit's editor is a view the host holds; the other formats keep theirs.
    /// Declared first, so that it closes before its plugin goes.
    #[cfg(target_os = "macos")]
    au_editor: Option<crate::au::AuGui>,
    instance: FormatInstance,
}

impl From<FormatInstance> for InProcessPlugin {
    fn from(instance: FormatInstance) -> Self {
        Self {
            instance,
            #[cfg(target_os = "macos")]
            au_editor: None,
        }
    }
}

impl From<ClapInstance> for InProcessPlugin {
    fn from(instance: ClapInstance) -> Self {
        FormatInstance::Clap(instance).into()
    }
}

#[cfg(target_os = "macos")]
fn whole((width, height): (f64, f64)) -> (u32, u32) {
    (width.round() as u32, height.round() as u32)
}

impl InProcessPlugin {
    /// [`FormatInstance::load`], wrapped.
    ///
    /// # Errors
    ///
    /// As [`FormatInstance::load`].
    pub fn load(description: &PluginDescription, host: &HostInfo) -> Result<Self, HostError> {
        FormatInstance::load(description, host).map(Self::from)
    }

    /// [`FormatInstance::load_from`], wrapped.
    ///
    /// # Errors
    ///
    /// As [`FormatInstance::load_from`].
    pub fn load_from(
        path: &Path,
        description: &PluginDescription,
        host: &HostInfo,
    ) -> Result<Self, HostError> {
        FormatInstance::load_from(path, description, host).map(Self::from)
    }

    /// The plugin as its format's own type.
    pub fn instance(&self) -> &FormatInstance {
        &self.instance
    }

    /// The plugin as its format's own type, mutably.
    pub fn instance_mut(&mut self) -> &mut FormatInstance {
        &mut self.instance
    }

    /// The plugin behind the interface every format shares.
    pub fn hosted(&self) -> &dyn HostedPlugin {
        self.instance.hosted()
    }

    /// The plugin behind the interface every format shares, mutably.
    pub fn hosted_mut(&mut self) -> &mut dyn HostedPlugin {
        self.instance.hosted_mut()
    }

    /// The tail, where the format reports it outside processing (`sample_rate` turns an
    /// Audio Unit's seconds into samples).
    pub fn tail(
        &self,
        #[cfg_attr(
            not(target_os = "macos"),
            expect(unused_variables, reason = "only an Audio Unit's tail is in seconds")
        )]
        sample_rate: f64,
    ) -> Option<Tail> {
        match &self.instance {
            FormatInstance::Clap(plugin) => plugin.tail(),
            #[cfg(feature = "vst3")]
            FormatInstance::Vst3(plugin) => plugin.tail(),
            #[cfg(target_os = "macos")]
            FormatInstance::Au(plugin) => plugin.tail(sample_rate),
            // LV2 has no way to report one.
            FormatInstance::Lv2(_) => None,
        }
    }

    /// Callbacks the plugin made from a thread its format doesn't allow, as the host
    /// counts them (CLAP, debug builds).
    pub fn thread_violations(&self) -> u32 {
        match &self.instance {
            FormatInstance::Clap(plugin) => plugin
                .thread_violations()
                .iter()
                .map(|violation| violation.count)
                .sum(),
            _ => 0,
        }
    }

    /// Whether the plugin offers an editor this host can embed.
    pub fn has_editor(&self) -> bool {
        match &self.instance {
            FormatInstance::Clap(plugin) => plugin.has_gui(),
            #[cfg(feature = "vst3")]
            FormatInstance::Vst3(plugin) => plugin.has_gui(),
            #[cfg(target_os = "macos")]
            FormatInstance::Au(plugin) => plugin.has_gui(),
            FormatInstance::Lv2(plugin) => plugin.has_gui(),
        }
    }

    /// Whether the editor opens in a window of its own rather than in the parent it is
    /// given (an LV2 UI of that kind): the parent then stays empty.
    pub fn editor_has_own_window(&self) -> bool {
        match &self.instance {
            FormatInstance::Lv2(plugin) => plugin.editor_has_own_window(),
            _ => false,
        }
    }

    /// Embeds the editor in `parent` and shows it; returns its size. An editor already
    /// open is closed first.
    ///
    /// # Errors
    ///
    /// The format's refusal to create, parent or size the editor:
    /// [`HostError::Unsupported`] without one, [`HostError::Refused`] or
    /// [`HostError::Status`] when a call fails, [`HostError::InvalidArgument`] for a
    /// window of a kind the editor can't be embedded in.
    pub fn open_editor(&mut self, parent: RawWindowHandle) -> Result<(u32, u32), HostError> {
        self.close_editor();
        match &mut self.instance {
            FormatInstance::Clap(plugin) => {
                plugin.create_gui(GuiApi::native(), false)?;
                plugin.set_gui_parent(parent)?;
                // Many editors refuse show/hide (they show once parented); not an error.
                let _ = plugin.show_gui();
                plugin.gui_size().ok_or(HostError::Refused("gui.get_size"))
            }
            #[cfg(feature = "vst3")]
            FormatInstance::Vst3(plugin) => plugin.create_gui(parent),
            #[cfg(target_os = "macos")]
            FormatInstance::Au(plugin) => {
                let editor = plugin.create_gui(parent)?;
                let size = whole(editor.size());
                self.au_editor = Some(editor);
                Ok(size)
            }
            FormatInstance::Lv2(plugin) => plugin.open_editor(parent),
        }
    }

    /// The open editor's size (pixels: physical on Windows and X11, logical on macOS).
    pub fn editor_size(&self) -> Option<(u32, u32)> {
        match &self.instance {
            FormatInstance::Clap(plugin) => plugin.gui_size(),
            #[cfg(feature = "vst3")]
            FormatInstance::Vst3(plugin) => plugin.gui_size(),
            #[cfg(target_os = "macos")]
            FormatInstance::Au(_) => self.au_editor.as_ref().map(|editor| whole(editor.size())),
            FormatInstance::Lv2(plugin) => plugin.editor_size(),
        }
    }

    /// How the open editor resizes; `None` when it has one size. A format that only says
    /// whether it resizes resizes freely.
    pub fn editor_resize_hints(&self) -> Option<GuiResizeHints> {
        let free = GuiResizeHints {
            horizontal: true,
            vertical: true,
            aspect: None,
        };
        match &self.instance {
            FormatInstance::Clap(plugin) => plugin
                .can_resize_gui()
                .then(|| plugin.gui_resize_hints().unwrap_or(free)),
            #[cfg(feature = "vst3")]
            FormatInstance::Vst3(plugin) => plugin.can_resize_gui().then_some(free),
            #[cfg(target_os = "macos")]
            FormatInstance::Au(_) => None,
            FormatInstance::Lv2(_) => None,
        }
    }

    /// The nearest size to `width` × `height` the editor accepts (CLAP `adjust_size`;
    /// the other formats are given what was asked).
    pub fn adjust_editor_size(&self, width: u32, height: u32) -> (u32, u32) {
        match &self.instance {
            FormatInstance::Clap(plugin) => plugin
                .adjust_gui_size(width, height)
                .unwrap_or((width, height)),
            _ => (width, height),
        }
    }

    /// Resizes the open editor (after the host resized its parent).
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] or [`HostError::Refused`] if the editor won't take the
    /// size; [`HostError::InvalidArgument`] if no CLAP editor is open. An Audio Unit's
    /// editor never fails.
    pub fn set_editor_size(&mut self, width: u32, height: u32) -> Result<(), HostError> {
        match &mut self.instance {
            FormatInstance::Clap(plugin) => plugin.set_gui_size(width, height),
            #[cfg(feature = "vst3")]
            FormatInstance::Vst3(plugin) => plugin.set_gui_size(width, height),
            #[cfg(target_os = "macos")]
            FormatInstance::Au(_) => {
                if let Some(editor) = &self.au_editor {
                    editor.set_size(f64::from(width), f64::from(height));
                }
                Ok(())
            }
            FormatInstance::Lv2(plugin) => plugin.set_editor_size(width, height),
        }
    }

    /// Passes the host's display scale to the editor (CLAP `set_scale`); false when the
    /// format or the editor doesn't take one.
    pub fn set_editor_scale(&mut self, scale: f64) -> bool {
        match &mut self.instance {
            FormatInstance::Clap(plugin) => plugin.set_gui_scale(scale),
            FormatInstance::Lv2(plugin) => plugin.set_editor_scale(scale),
            #[cfg(feature = "vst3")]
            FormatInstance::Vst3(_) => false,
            #[cfg(target_os = "macos")]
            FormatInstance::Au(_) => false,
        }
    }

    /// Closes the editor, if open (also done when the plugin is dropped).
    pub fn close_editor(&mut self) {
        match &mut self.instance {
            FormatInstance::Clap(plugin) => plugin.destroy_gui(),
            #[cfg(feature = "vst3")]
            FormatInstance::Vst3(plugin) => plugin.destroy_gui(),
            #[cfg(target_os = "macos")]
            FormatInstance::Au(_) => self.au_editor = None,
            FormatInstance::Lv2(plugin) => plugin.close_editor(),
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
