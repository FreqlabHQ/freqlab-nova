//! Audio ports: channel counts, flags, names, activation and configuration requests
//! (CLAP audio-ports, audio-ports-activation and configurable-audio-ports).

use super::*;

impl ClapTestHost {
    /// Switches audio port `index` (input or output) on or off through CLAP
    /// audio-ports-activation, as a host does for an unused sidechain. Returns false when
    /// the plugin doesn't offer the extension or refuses.
    pub fn set_port_active(&mut self, is_input: bool, index: u32, active: bool) -> bool {
        use clap_sys::ext::audio_ports_activation::{
            CLAP_EXT_AUDIO_PORTS_ACTIVATION, clap_plugin_audio_ports_activation,
        };
        let Some(extension) =
            self.extension::<clap_plugin_audio_ports_activation>(CLAP_EXT_AUDIO_PORTS_ACTIVATION)
        else {
            return false;
        };
        let Some(set_active) = extension.set_active else {
            return false;
        };
        // SAFETY: the plugin is alive; 32-bit samples.
        unsafe { set_active(self.plugin, is_input, index, active, 32) }
    }

    /// Channel count of each audio port in one direction.
    pub(super) fn port_channels(&self, input: bool) -> Vec<u32> {
        let Some(ports) = self.extension::<clap_plugin_audio_ports>(CLAP_EXT_AUDIO_PORTS) else {
            return Vec::new();
        };
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        let count = unsafe { (ports.count.unwrap())(self.plugin, input) };
        (0..count)
            .map(|index| {
                // SAFETY: plain C data, for which all zeros is a value.
                let mut info: clap_audio_port_info = unsafe { std::mem::zeroed() };
                // SAFETY: main thread, plugin valid until `drop`; the pointers passed
                // outlive the call.
                assert!(unsafe { (ports.get.unwrap())(self.plugin, index, input, &mut info) });
                info.channel_count
            })
            .collect()
    }

    /// Channels of the first input port (0 without one).
    pub fn input_channels(&self) -> u32 {
        self.inputs.first().copied().unwrap_or(0)
    }

    /// Channel counts of every input port, main first.
    pub fn input_ports(&self) -> &[u32] {
        &self.inputs
    }

    /// Channel counts of every output port, main first.
    pub fn output_ports(&self) -> &[u32] {
        &self.outputs
    }

    /// Asks the plugin (inactive) to use `channels` on its main ports through CLAP
    /// configurable-audio-ports, as hosts do for surround. `channel_map` makes it a
    /// surround request. Refreshes the cached port counts and returns whether it was
    /// accepted.
    pub fn configure_main_ports(&mut self, channels: u32, channel_map: Option<&[u8]>) -> bool {
        self.configure_ports(channels, channels, channel_map)
    }

    /// As [`ClapTestHost::configure_main_ports`] with different input and output channel
    /// counts (a mono track feeding a stereo plugin output), no channel maps.
    pub fn configure_main_ports_split(&mut self, input: u32, output: u32) -> bool {
        self.configure_ports(input, output, None)
    }

    /// CLAP audio port flags (`CLAP_AUDIO_PORT_*`) of port `index`; 0 without the
    /// audio-ports extension or such a port.
    ///
    /// # Panics
    ///
    /// When the audio-ports extension lacks `get`.
    pub fn port_flags(&self, input: bool, index: u32) -> u32 {
        let Some(ports) = self.extension::<clap_plugin_audio_ports>(CLAP_EXT_AUDIO_PORTS) else {
            return 0;
        };
        // SAFETY: plain C data, for which all zeros is a value.
        let mut info: clap_audio_port_info = unsafe { std::mem::zeroed() };
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        if unsafe { (ports.get.unwrap())(self.plugin, index, input, &mut info) } {
            info.flags
        } else {
            0
        }
    }

    /// The name of audio port `index` (CLAP audio-ports); empty when there is none.
    ///
    /// # Panics
    ///
    /// When the audio-ports extension lacks `get`.
    pub fn port_name(&self, input: bool, index: u32) -> String {
        let Some(ports) = self.extension::<clap_plugin_audio_ports>(CLAP_EXT_AUDIO_PORTS) else {
            return String::new();
        };
        // SAFETY: plain C data, for which all zeros is a value.
        let mut info: clap_audio_port_info = unsafe { std::mem::zeroed() };
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        if !unsafe { (ports.get.unwrap())(self.plugin, index, input, &mut info) } {
            return String::new();
        }
        // SAFETY: CLAP names are NUL-terminated within the array.
        unsafe { std::ffi::CStr::from_ptr(info.name.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    }

    /// Asks for an ambisonic main bus of `order` (ACN ordering, SN3D normalization, the
    /// AmbiX convention): `(order + 1)²` channels.
    pub fn configure_main_ambisonic(&mut self, order: u32) -> bool {
        use clap_sys::ext::ambisonic::{
            CLAP_AMBISONIC_NORMALIZATION_SN3D, CLAP_AMBISONIC_ORDERING_ACN, CLAP_PORT_AMBISONIC,
            clap_ambisonic_config,
        };
        let config = clap_ambisonic_config {
            ordering: CLAP_AMBISONIC_ORDERING_ACN,
            normalization: CLAP_AMBISONIC_NORMALIZATION_SN3D,
        };
        let channels = (order + 1) * (order + 1);
        self.configure_typed(
            channels,
            CLAP_PORT_AMBISONIC.as_ptr(),
            &config as *const clap_ambisonic_config as *const c_void,
        )
    }

    /// The main output's ambisonic `(ordering, normalization)`, if it's ambisonic.
    pub fn main_output_ambisonic(&self) -> Option<(u32, u32)> {
        use clap_sys::ext::ambisonic::{
            CLAP_EXT_AMBISONIC, clap_ambisonic_config, clap_plugin_ambisonic,
        };
        let ext = self.extension::<clap_plugin_ambisonic>(CLAP_EXT_AMBISONIC)?;
        let mut config = clap_ambisonic_config {
            ordering: u32::MAX,
            normalization: u32::MAX,
        };
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        let ok = unsafe { (ext.get_config?)(self.plugin, false, 0, &mut config) };
        ok.then_some((config.ordering, config.normalization))
    }

    /// One configuration request per direction with an explicit port type and details.
    pub(super) fn configure_typed(
        &mut self,
        channels: u32,
        port_type: *const c_char,
        details: *const c_void,
    ) -> bool {
        self.apply_port_configuration(|_| (channels, port_type, details))
    }

    fn configure_ports(&mut self, input: u32, output: u32, channel_map: Option<&[u8]>) -> bool {
        let details = channel_map.map_or(ptr::null(), |map| map.as_ptr() as *const c_void);
        self.apply_port_configuration(|is_input| {
            let channels = if is_input { input } else { output };
            let port_type = match (channels, channel_map) {
                (_, Some(_)) => clap_sys::ext::surround::CLAP_PORT_SURROUND.as_ptr(),
                (1, None) => clap_sys::ext::audio_ports::CLAP_PORT_MONO.as_ptr(),
                (2, None) => clap_sys::ext::audio_ports::CLAP_PORT_STEREO.as_ptr(),
                _ => ptr::null(),
            };
            (channels, port_type, details)
        })
    }

    /// Asks the plugin for the main port configuration `request` gives each direction it
    /// has ports in (`true`: input): channels, port type and port details. The plugin is
    /// deactivated for the call, as CLAP requires, and reactivated afterwards if it was
    /// active, whatever it answered; the cached port counts are read again. False, with
    /// nothing touched, for a plugin without configurable-audio-ports.
    fn apply_port_configuration(
        &mut self,
        request: impl Fn(bool) -> (u32, *const c_char, *const c_void),
    ) -> bool {
        use clap_sys::ext::configurable_audio_ports::{
            CLAP_EXT_CONFIGURABLE_AUDIO_PORTS, clap_audio_port_configuration_request,
            clap_plugin_configurable_audio_ports,
        };
        let Some(apply) = self
            .extension::<clap_plugin_configurable_audio_ports>(CLAP_EXT_CONFIGURABLE_AUDIO_PORTS)
            .map(|extension| extension.apply_configuration.unwrap())
        else {
            return false;
        };
        let was_active = self.active;
        self.deactivate();
        let requests: Vec<clap_audio_port_configuration_request> = [true, false]
            .into_iter()
            .filter(|&is_input| !self.port_channels(is_input).is_empty())
            .map(|is_input| {
                let (channel_count, port_type, port_details) = request(is_input);
                clap_audio_port_configuration_request {
                    is_input,
                    port_index: 0,
                    channel_count,
                    port_type,
                    port_details,
                }
            })
            .collect();
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        let accepted = unsafe { apply(self.plugin, requests.as_ptr(), requests.len() as u32) };
        self.inputs = self.port_channels(true);
        self.outputs = self.port_channels(false);
        if was_active {
            let (sample_rate, min_block, max_block) = self.activation;
            self.activate(sample_rate, min_block, max_block);
        }
        accepted
    }

    /// The main output port's CLAP port type and surround channel map
    /// ([`port_layout`](Self::port_layout) of output 0).
    pub fn main_output_layout(&self) -> (String, Vec<u8>) {
        self.port_layout(false, 0)
    }
}
