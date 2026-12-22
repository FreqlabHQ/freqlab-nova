//! CLAP audio-ports-config(-info) and Nova's per-port default-active extension.

use super::*;

/// One CLAP audio-ports-config entry (see [`ClapTestHost::audio_ports_configs`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortsConfig {
    /// The configuration's ID, for [`ClapTestHost::select_audio_ports_config`].
    pub id: u32,
    /// Its display name.
    pub name: String,
    /// Input ports it has.
    pub input_ports: u32,
    /// Output ports it has.
    pub output_ports: u32,
    /// Main input channel count, if there is a main input.
    pub main_input_channels: Option<u32>,
    /// Main output channel count, if there is a main output.
    pub main_output_channels: Option<u32>,
}

impl ClapTestHost {
    /// The plugin's port configurations (empty without CLAP audio-ports-config).
    ///
    /// # Panics
    ///
    /// When the extension lacks `count` or `get`, or `get` refuses an index below the
    /// count.
    pub fn audio_ports_configs(&self) -> Vec<PortsConfig> {
        use clap_sys::ext::audio_ports_config::{
            CLAP_EXT_AUDIO_PORTS_CONFIG, clap_audio_ports_config, clap_plugin_audio_ports_config,
        };
        let Some(ext) =
            self.extension::<clap_plugin_audio_ports_config>(CLAP_EXT_AUDIO_PORTS_CONFIG)
        else {
            return Vec::new();
        };
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        let count = unsafe { (ext.count.unwrap())(self.plugin) };
        (0..count)
            .map(|index| {
                // SAFETY: plain C data, for which all zeros is a value.
                let mut config: clap_audio_ports_config = unsafe { std::mem::zeroed() };
                // SAFETY: main thread, plugin valid until `drop`; the pointers passed
                // outlive the call.
                assert!(unsafe { (ext.get.unwrap())(self.plugin, index, &mut config) });
                // SAFETY: the array was zeroed, and CLAP requires the plugin to NUL-terminate
                // what it writes into it.
                let name = unsafe { CStr::from_ptr(config.name.as_ptr()) };
                PortsConfig {
                    id: config.id,
                    name: name.to_string_lossy().into_owned(),
                    input_ports: config.input_port_count,
                    output_ports: config.output_port_count,
                    main_input_channels: config
                        .has_main_input
                        .then_some(config.main_input_channel_count),
                    main_output_channels: config
                        .has_main_output
                        .then_some(config.main_output_channel_count),
                }
            })
            .collect()
    }

    /// Selects port configuration `id` as a host does: deactivates if active, selects,
    /// rescans the ports and reactivates. Returns whether the plugin accepted it; false
    /// without the extension.
    ///
    /// # Panics
    ///
    /// When the extension lacks `select` or is gone once the plugin is deactivated, or as
    /// [`deactivate`](Self::deactivate) and [`activate`](Self::activate) do (reactivation
    /// refused among them), or when re-reading the ports fails (the audio-ports extension
    /// lacks `count` or `get`, or refuses `get` for one of its ports).
    pub fn select_audio_ports_config(&mut self, id: u32) -> bool {
        use clap_sys::ext::audio_ports_config::{
            CLAP_EXT_AUDIO_PORTS_CONFIG, clap_plugin_audio_ports_config,
        };
        if self
            .extension::<clap_plugin_audio_ports_config>(CLAP_EXT_AUDIO_PORTS_CONFIG)
            .is_none()
        {
            return false;
        }
        let was_active = self.active;
        self.deactivate();
        let ext = self
            .extension::<clap_plugin_audio_ports_config>(CLAP_EXT_AUDIO_PORTS_CONFIG)
            .expect("audio ports config");
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        let accepted = unsafe { (ext.select.unwrap())(self.plugin, id) };
        self.inputs = self.port_channels(true);
        self.outputs = self.port_channels(false);
        if was_active {
            let (sample_rate, min_block, max_block) = self.activation;
            self.activate(sample_rate, min_block, max_block);
        }
        accepted
    }

    /// Calls audio-ports-config `select` without deactivating first (to check that an
    /// active plugin refuses). False without the extension.
    ///
    /// # Panics
    ///
    /// When the extension lacks `select`.
    pub fn select_audio_ports_config_in_place(&mut self, id: u32) -> bool {
        use clap_sys::ext::audio_ports_config::{
            CLAP_EXT_AUDIO_PORTS_CONFIG, clap_plugin_audio_ports_config,
        };
        let Some(ext) =
            self.extension::<clap_plugin_audio_ports_config>(CLAP_EXT_AUDIO_PORTS_CONFIG)
        else {
            return false;
        };
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        unsafe { (ext.select.unwrap())(self.plugin, id) }
    }

    /// audio-ports-config-info: the selected configuration's id (`None` for
    /// `CLAP_INVALID_ID` or without the extension).
    pub fn current_audio_ports_config(&self) -> Option<u32> {
        use clap_sys::ext::audio_ports_config::{
            CLAP_EXT_AUDIO_PORTS_CONFIG_INFO, clap_plugin_audio_ports_config_info,
        };
        let ext = self
            .extension::<clap_plugin_audio_ports_config_info>(CLAP_EXT_AUDIO_PORTS_CONFIG_INFO)?;
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        let id = unsafe { (ext.current_config?)(self.plugin) };
        (id != clap_sys::id::CLAP_INVALID_ID).then_some(id)
    }

    /// audio-ports-config-info: channel counts of every port of configuration `id` in one
    /// direction, without selecting it (empty without the extension).
    ///
    /// # Panics
    ///
    /// When the extension lacks `get`.
    pub fn audio_ports_config_channels(&self, id: u32, is_input: bool) -> Vec<u32> {
        use clap_sys::ext::audio_ports_config::{
            CLAP_EXT_AUDIO_PORTS_CONFIG_INFO, clap_plugin_audio_ports_config_info,
        };
        let Some(ext) =
            self.extension::<clap_plugin_audio_ports_config_info>(CLAP_EXT_AUDIO_PORTS_CONFIG_INFO)
        else {
            return Vec::new();
        };
        let mut channels = Vec::new();
        loop {
            // SAFETY: plain C data, for which all zeros is a value.
            let mut info: clap_audio_port_info = unsafe { std::mem::zeroed() };
            let index = channels.len() as u32;
            // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
            if !unsafe { (ext.get.unwrap())(self.plugin, id, index, is_input, &mut info) } {
                return channels;
            }
            channels.push(info.channel_count);
        }
    }

    /// Nova's `com.freqlab.nova.audio-ports-default-active/1`: whether a VST3-style host
    /// should start port `index` switched on (`None` without the extension).
    pub fn port_default_active(&self, is_input: bool, index: u32) -> Option<bool> {
        #[repr(C)]
        struct DefaultActive {
            is_default_active: Option<unsafe extern "C" fn(*const clap_plugin, bool, u32) -> bool>,
        }
        let ext =
            self.extension::<DefaultActive>(c"com.freqlab.nova.audio-ports-default-active/1")?;
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        Some(unsafe { (ext.is_default_active?)(self.plugin, is_input, index) })
    }

    /// Asks for an ambisonic main bus of `order` with an explicit ordering and
    /// normalization (`CLAP_AMBISONIC_*`), to check what the plugin refuses.
    pub fn configure_main_ambisonic_as(
        &mut self,
        order: u32,
        ordering: u32,
        normalization: u32,
    ) -> bool {
        use clap_sys::ext::ambisonic::{CLAP_PORT_AMBISONIC, clap_ambisonic_config};
        let config = clap_ambisonic_config {
            ordering,
            normalization,
        };
        self.configure_typed(
            (order + 1) * (order + 1),
            CLAP_PORT_AMBISONIC.as_ptr(),
            &config as *const clap_ambisonic_config as *const c_void,
        )
    }

    /// CLAP port type (empty for none) and surround channel map of port `index` (empty
    /// without the surround extension).
    ///
    /// # Panics
    ///
    /// When the audio-ports extension lacks `get`, or the plugin has the surround extension
    /// without `get_channel_map`.
    pub fn port_layout(&self, is_input: bool, index: u32) -> (String, Vec<u8>) {
        use clap_sys::ext::surround::{CLAP_EXT_SURROUND, clap_plugin_surround};
        let Some(ports) = self.extension::<clap_plugin_audio_ports>(CLAP_EXT_AUDIO_PORTS) else {
            return (String::new(), Vec::new());
        };
        // SAFETY: plain C data, for which all zeros is a value.
        let mut info: clap_audio_port_info = unsafe { std::mem::zeroed() };
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        if !unsafe { (ports.get.unwrap())(self.plugin, index, is_input, &mut info) } {
            return (String::new(), Vec::new());
        }
        let port_type = if info.port_type.is_null() {
            String::new()
        } else {
            // SAFETY: not null (checked above); the plugin gives a NUL-terminated string.
            unsafe { CStr::from_ptr(info.port_type) }
                .to_string_lossy()
                .into_owned()
        };
        let map = self
            .extension::<clap_plugin_surround>(CLAP_EXT_SURROUND)
            .map(|surround| {
                let mut map = vec![0_u8; info.channel_count as usize];
                // SAFETY: main thread, plugin valid until `drop`; the pointers passed
                // outlive the call.
                let count = unsafe {
                    (surround.get_channel_map.unwrap())(
                        self.plugin,
                        is_input,
                        index,
                        map.as_mut_ptr(),
                        map.len() as u32,
                    )
                };
                map.truncate(count as usize);
                map
            })
            .unwrap_or_default();
        (port_type, map)
    }
}
