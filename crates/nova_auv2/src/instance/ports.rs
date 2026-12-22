//! The plugin's audio ports as the unit's elements: rescans the plugin asks for and the
//! notifications they bring.

use super::Instance;
use crate::cf::cf_string;
use crate::render::InputSource;
use crate::sys::*;

impl Instance {
    /// Reads the plugin's ports again and tells the host what changed. `notified`: the
    /// scope whose element count the caller announces itself. `[host lock, uninitialized]`
    pub(crate) fn rescan_ports(&self, notified: Option<u32>) {
        let (inputs_before, outputs_before) =
            self.with_host(|host| (host.buses.inputs.len(), host.buses.outputs.len()));
        let (inputs, outputs) = self.with_buses_out(|buses| {
            buses.scan(&self.engine.sources);
            (buses.inputs.len(), buses.outputs.len())
        });
        self.engine
            .lock_proc()
            .render
            .sources
            .resize(inputs, InputSource::None);
        if inputs != inputs_before && notified != Some(kAudioUnitScope_Input) {
            self.property_changed(kAudioUnitProperty_ElementCount, kAudioUnitScope_Input, 0);
        }
        if outputs != outputs_before && notified != Some(kAudioUnitScope_Output) {
            self.property_changed(kAudioUnitProperty_ElementCount, kAudioUnitScope_Output, 0);
        }
        for (scope, count) in [
            (kAudioUnitScope_Input, inputs),
            (kAudioUnitScope_Output, outputs),
        ] {
            for element in 0..count as u32 {
                self.property_changed(kAudioUnitProperty_StreamFormat, scope, element);
                self.property_changed(kAudioUnitProperty_AudioChannelLayout, scope, element);
            }
        }
        self.property_changed(
            kAudioUnitProperty_SupportedNumChannels,
            kAudioUnitScope_Global,
            0,
        );
    }

    /// The plugin's port rescan (its `HostAudioPorts::rescan`): names at any time, the rest
    /// only while uninitialized, or after `Uninitialize`'s deactivation.
    pub(crate) fn plugin_rescanned_ports(&self, flags: nova_plugin_api::AudioPortsRescanFlags) {
        use nova_plugin_api::AudioPortsRescanFlags as Flags;
        let Some(ports) = self.engine.caps.audio_ports.clone() else {
            return;
        };
        if flags.is_empty() {
            return;
        }
        let _host = self.enter();
        if flags != Flags::NAMES {
            let (scanning, cleaning_up, begun) = self.with_host(|host| {
                (
                    host.scanning_ports,
                    host.cleaning_up,
                    host.begun_initializing,
                )
            });
            if scanning {
                return;
            }
            if cleaning_up {
                self.with_host(|host| host.pending_port_rescan = true);
                return;
            }
            if !begun {
                self.rescan_ports(None);
                return;
            }
            log::info!("au: audio_ports.rescan ignored while initialized, apart from names");
            if !flags.contains(Flags::NAMES) {
                return;
            }
        }
        let renamed = self.with_host(|host| {
            let mut renamed = Vec::new();
            for is_input in [true, false] {
                for (index, element) in host.buses.list_mut(is_input).iter_mut().enumerate() {
                    if let Some(info) = ports.audio_port_info(index as u32, is_input) {
                        element.name = Some(cf_string(&info.name));
                        renamed.push((
                            if is_input {
                                kAudioUnitScope_Input
                            } else {
                                kAudioUnitScope_Output
                            },
                            index as u32,
                        ));
                    }
                }
            }
            renamed
        });
        for (scope, element) in renamed {
            self.property_changed(kAudioUnitProperty_ElementName, scope, element);
        }
    }

    /// Whether the plugin may rescan ports with `flag` now.
    pub(crate) fn port_rescan_supported(
        &self,
        flag: nova_plugin_api::AudioPortsRescanFlags,
    ) -> bool {
        use nova_plugin_api::AudioPortsRescanFlags as Flags;
        if flag.is_empty() {
            return false;
        }
        flag == Flags::NAMES || self.with_host(|host| !host.begun_initializing || host.cleaning_up)
    }
}
