//! Devices as clients with physical or terminal ports, the default one, the ports a stream
//! connects to, and the watch that tells when they change.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::client::{Client, Notifications, client_of};
use super::ffi::*;
use crate::{AudioApi, AudioError, AudioResult, DeviceInfo};

/// Devices: clients with physical or terminal audio ports, in the order the server lists
/// them, without our own.
pub(super) fn list_devices(client: &Client) -> Vec<DeviceInfo> {
    let own = client.own_name();
    let mut names: Vec<String> = Vec::new();
    for flags in [PORT_IS_PHYSICAL, PORT_IS_TERMINAL] {
        for port in client.ports(None, flags) {
            let name = client_of(&port);
            if name != own && !names.iter().any(|n| n == name) {
                names.push(name.to_owned());
            }
        }
    }
    let rate = client.sample_rate();
    let buffer = client.buffer_size();
    let mut devices: Vec<DeviceInfo> = names
        .into_iter()
        .filter_map(|name| {
            let channel_names = |input| -> Vec<String> {
                client
                    .device_ports(&name, input)
                    .iter()
                    .map(|port| match client.port(port) {
                        Some(handle) => client.port_short_name(handle),
                        None => port
                            .split_once(':')
                            .map_or(port.as_str(), |(_, p)| p)
                            .to_owned(),
                    })
                    .collect()
            };
            let input_channel_names = channel_names(true);
            let output_channel_names = channel_names(false);
            if input_channel_names.is_empty() && output_channel_names.is_empty() {
                return None;
            }
            Some(DeviceInfo {
                api: AudioApi::Jack,
                id: name.clone(),
                name,
                input_channels: input_channel_names.len() as u32,
                output_channels: output_channel_names.len() as u32,
                input_channel_names,
                output_channel_names,
                sample_rates: vec![rate],
                current_sample_rate: rate,
                min_period: buffer,
                max_period: buffer,
                is_default_input: false,
                is_default_output: false,
            })
        })
        .collect();
    let default_input = default_device(&devices, true);
    let default_output = default_device(&devices, false);
    for device in &mut devices {
        device.is_default_input = default_input.as_deref() == Some(device.id.as_str());
        device.is_default_output = default_output.as_deref() == Some(device.id.as_str());
    }
    devices
}

/// JACK has no default device: `system` where it has channels that way, else the first
/// device that has.
fn default_device(devices: &[DeviceInfo], input: bool) -> Option<String> {
    let has = |device: &&DeviceInfo| {
        if input {
            device.input_channels > 0
        } else {
            device.output_channels > 0
        }
    };
    devices
        .iter()
        .filter(has)
        .find(|device| device.id == "system")
        .or_else(|| devices.iter().find(has))
        .map(|device| device.id.clone())
}

/// The device ports one side of a stream connects to: `wanted` channels of the device
/// `config_device` names (the default when `None`) from its first port.
pub(super) fn resolve(
    client: &Client,
    devices: &[DeviceInfo],
    config_device: &Option<String>,
    wanted: u32,
    input: bool,
) -> AudioResult<(Option<String>, Vec<String>)> {
    if wanted == 0 {
        return Ok((None, Vec::new()));
    }
    let device = match config_device {
        Some(id) => id.clone(),
        None => match default_device(devices, input) {
            Some(id) => id,
            None => return Ok((None, Vec::new())),
        },
    };
    let mut ports = client.device_ports(&device, input);
    if ports.is_empty() {
        return Err(AudioError::NoSuchDevice(device));
    }
    ports.truncate(wanted as usize);
    Ok((Some(device), ports))
}

/// Watches the server's devices for [`JackBackend::watch`](super::JackBackend) with a
/// client of its own, and looks for a server every two seconds while there is none.
pub(super) struct GraphWatch {
    jack: &'static Jack,
    client: Option<Client>,
    /// The devices and their ports, compared to tell a real change: our own clients' ports
    /// come and go too, and aren't devices.
    signature: String,
    next_probe: Instant,
}

impl GraphWatch {
    /// A watch, connected to the server if one is running.
    pub(super) fn new(jack: &'static Jack) -> Self {
        let mut watch = GraphWatch {
            jack,
            client: None,
            signature: String::new(),
            next_probe: Instant::now(),
        };
        watch.connect();
        watch
    }

    fn connect(&mut self) -> bool {
        let Ok(mut client) = Client::open(self.jack) else {
            return false;
        };
        client.notify(Arc::new(Notifications::default()));
        if client.activate().is_err() {
            return false;
        }
        self.signature = signature(&list_devices(&client));
        self.client = Some(client);
        true
    }

    /// True when the devices changed.
    pub(super) fn check(&mut self) -> bool {
        let Some(client) = &self.client else {
            if Instant::now() < self.next_probe {
                return false;
            }
            self.next_probe = Instant::now() + Duration::from_secs(2);
            return self.connect();
        };
        if client.server_gone() {
            self.client = None;
            self.next_probe = Instant::now() + Duration::from_secs(2);
            return true;
        }
        // `connect` registers the notifications with every client it keeps.
        let Some(notifications) = client.notifications.as_ref() else {
            return false;
        };
        if !notifications.graph_changed.swap(false, Ordering::AcqRel) {
            return false;
        }
        let now = signature(&list_devices(client));
        if now == self.signature {
            return false;
        }
        self.signature = now;
        true
    }
}

fn signature(devices: &[DeviceInfo]) -> String {
    devices
        .iter()
        .map(|d| {
            format!(
                "{}\u{1f}{}\u{1f}{}\u{1e}",
                d.id,
                d.input_channel_names.join("\u{1d}"),
                d.output_channel_names.join("\u{1d}")
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, inputs: u32, outputs: u32) -> DeviceInfo {
        DeviceInfo {
            api: AudioApi::Jack,
            id: id.into(),
            name: id.into(),
            input_channels: inputs,
            output_channels: outputs,
            input_channel_names: Vec::new(),
            output_channel_names: Vec::new(),
            sample_rates: vec![48_000],
            current_sample_rate: 48_000,
            min_period: 256,
            max_period: 256,
            is_default_input: false,
            is_default_output: false,
        }
    }

    #[test]
    fn the_default_device_is_system_else_the_first_with_channels() {
        let devices = [
            device("firewire_pcm", 0, 8),
            device("system", 2, 2),
            device("usb", 4, 0),
        ];
        assert_eq!(default_device(&devices, true).as_deref(), Some("system"));
        assert_eq!(default_device(&devices, false).as_deref(), Some("system"));
        let devices = [device("firewire_pcm", 0, 8), device("usb", 4, 0)];
        assert_eq!(default_device(&devices, true).as_deref(), Some("usb"));
        assert_eq!(
            default_device(&devices, false).as_deref(),
            Some("firewire_pcm")
        );
        assert_eq!(default_device(&[], true), None);
    }

    #[test]
    fn signatures_change_with_ports_not_order_of_calls() {
        let mut a = device("system", 2, 2);
        a.input_channel_names = vec!["capture_1".into(), "capture_2".into()];
        let before = signature(&[a.clone()]);
        assert_eq!(before, signature(&[a.clone()]));
        a.input_channel_names.pop();
        assert_ne!(before, signature(&[a]));
    }
}
