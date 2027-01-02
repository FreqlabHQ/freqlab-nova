//! Which device channels each of the plugin's audio ports plays from and to: after the
//! ports before it (the default), from a channel the user picked, or not at all. A
//! side-chain can so take an interface's inputs 3–4, and a second output bus its outputs
//! 5–6. The Audio menu's Input and Output Routing set it; it is saved with the settings.

use serde::{Deserialize, Serialize};

use crate::app::App;
use crate::menu::{MenuAction, MenuEntry};

/// Where one port's channels go.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PortRoute {
    /// The device channels after the port before it's (the first ones for the first port).
    #[default]
    Auto,
    /// No device channels: an input hears silence, an output isn't heard, and the plugin
    /// is told the port is off.
    Off,
    /// The port's first channel is this device channel (0-based), the rest follow.
    From(u32),
}

/// The routes of the plugin's ports, by port index; a port past the end is
/// [`PortRoute::Auto`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Routing {
    /// The input ports'.
    pub inputs: Vec<PortRoute>,
    /// The output ports'.
    pub outputs: Vec<PortRoute>,
}

impl Routing {
    /// Port `port`'s route.
    pub fn route(&self, is_input: bool, port: usize) -> PortRoute {
        self.side(is_input).get(port).copied().unwrap_or_default()
    }

    /// Sets port `port`'s route.
    pub fn set(&mut self, is_input: bool, port: usize, route: PortRoute) {
        let routes = if is_input {
            &mut self.inputs
        } else {
            &mut self.outputs
        };
        if routes.len() <= port {
            routes.resize(port + 1, PortRoute::Auto);
        }
        routes[port] = route;
        while routes.last() == Some(&PortRoute::Auto) {
            routes.pop();
        }
    }

    fn side(&self, is_input: bool) -> &[PortRoute] {
        if is_input {
            &self.inputs
        } else {
            &self.outputs
        }
    }

    /// The first device channel of each of the ports with `channels`; `None` for a port
    /// that is off.
    pub fn resolve(&self, is_input: bool, channels: &[u32]) -> Vec<Option<u32>> {
        let mut next = 0u32;
        channels
            .iter()
            .enumerate()
            .map(|(port, &count)| {
                let first = match self.route(is_input, port) {
                    PortRoute::Off => return None,
                    PortRoute::Auto => next,
                    PortRoute::From(first) => first,
                };
                next = first.saturating_add(count);
                Some(first)
            })
            .collect()
    }
}

/// Device channels a side's ports reach: one past the highest.
pub fn channels_reached(firsts: &[Option<u32>], channels: &[u32]) -> u32 {
    firsts
        .iter()
        .zip(channels)
        .filter_map(|(first, &count)| first.map(|first| first.saturating_add(count)))
        .max()
        .unwrap_or(0)
}

#[cfg_attr(
    target_os = "linux",
    allow(dead_code, reason = "Linux runs without a window, so without menus")
)]
/// "3–4", or "3" for one channel, 1-based, with the device's names for them when it has
/// them.
fn channel_span(first: u32, count: u32, names: &[String]) -> String {
    let last = first + count.max(1) - 1;
    let numbers = if count <= 1 {
        format!("{}", first + 1)
    } else {
        format!("{}–{}", first + 1, last + 1)
    };
    let named: Vec<&str> = (first..=last)
        .filter_map(|channel| names.get(channel as usize))
        .map(String::as_str)
        .filter(|name| !name.is_empty())
        .collect();
    if named.is_empty() {
        numbers
    } else {
        format!("{numbers} ({})", named.join(", "))
    }
}

#[cfg_attr(
    target_os = "linux",
    allow(dead_code, reason = "Linux runs without a window, so without menus")
)]
/// One port's routing submenu: automatic (saying where that is now), off, then each place
/// the port fits on a device of `device_channels`, a port's width apart.
pub(crate) fn port_entries(
    is_input: bool,
    port: usize,
    channels: u32,
    route: PortRoute,
    resolved: Option<u32>,
    device_channels: u32,
    names: &[String],
) -> Vec<MenuEntry> {
    let action = |route| MenuAction::Route {
        is_input,
        port,
        route,
    };
    let auto = match (route, resolved) {
        (PortRoute::Auto, Some(first)) => {
            format!("Automatic ({})", channel_span(first, channels, names))
        }
        _ => "Automatic".to_string(),
    };
    let mut entries = vec![
        MenuEntry::item(auto, route == PortRoute::Auto, action(PortRoute::Auto)),
        MenuEntry::item("Off", route == PortRoute::Off, action(PortRoute::Off)),
        MenuEntry::Separator,
    ];
    let step = channels.max(1);
    let mut first = 0;
    while first + step <= device_channels {
        entries.push(MenuEntry::item(
            channel_span(first, channels, names),
            route == PortRoute::From(first),
            action(PortRoute::From(first)),
        ));
        first += step;
    }
    // A chosen place this device doesn't offer (set for another device) stays listed.
    if let PortRoute::From(chosen) = route
        && (chosen % step != 0 || chosen + step > device_channels)
    {
        entries.push(MenuEntry::item(
            channel_span(chosen, channels, names),
            true,
            action(route),
        ));
    }
    if entries.len() == 3 {
        entries.pop();
    }
    entries
}

#[cfg_attr(
    target_os = "linux",
    allow(dead_code, reason = "Linux runs without a window, so without menus")
)]
impl App {
    /// The Input or Output Routing menu: a submenu for each port, by its name.
    pub(crate) fn routing_entries(&mut self, is_input: bool) -> Vec<MenuEntry> {
        let (names, device_channels) = self.routing_device(is_input);
        let ports = self.port_names(is_input);
        let layout = self.layout().clone();
        let (counts, resolved) = if is_input {
            (&layout.inputs, &layout.input_routes)
        } else {
            (&layout.outputs, &layout.output_routes)
        };
        counts
            .iter()
            .enumerate()
            .map(|(port, &count)| MenuEntry::Submenu {
                title: ports
                    .get(port)
                    .cloned()
                    .unwrap_or_else(|| format!("Port {}", port + 1)),
                entries: port_entries(
                    is_input,
                    port,
                    count,
                    self.settings.routing.route(is_input, port),
                    resolved.get(port).copied().flatten(),
                    device_channels,
                    &names,
                ),
            })
            .collect()
    }

    /// The device a side's routing is for, as its channel names and count: the running
    /// stream's device (or, where it isn't listed, the stream's channels), else none.
    fn routing_device(&mut self, is_input: bool) -> (Vec<String>, u32) {
        let Some(info) = self.stream_info().cloned() else {
            return (Vec::new(), 0);
        };
        let id = if is_input {
            info.input_device
        } else {
            info.output_device
        };
        let device = id.and_then(|id| {
            self.devices()
                .iter()
                .find(|device| device.id == id)
                .cloned()
        });
        match device {
            Some(device) if is_input => (device.input_channel_names, device.input_channels),
            Some(device) => (device.output_channel_names, device.output_channels),
            None if is_input => (Vec::new(), info.input_channels),
            None => (Vec::new(), info.output_channels),
        }
    }

    /// The names of the plugin's input or output ports, in order.
    fn port_names(&self, is_input: bool) -> Vec<String> {
        let Some(ports) = self.instance().and_then(|instance| instance.audio_ports()) else {
            return Vec::new();
        };
        (0..ports.audio_port_count(is_input))
            .map(|index| {
                ports
                    .audio_port_info(index, is_input)
                    .map_or_else(|| format!("Port {}", index + 1), |info| info.name)
            })
            .collect()
    }

    /// Sets a port's route, saves it and reopens the stream with it.
    pub(crate) fn set_route(&mut self, is_input: bool, port: usize, route: PortRoute) {
        self.settings.routing.set(is_input, port, route);
        self.save_settings();
        self.reconfigure_ports();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_ports_follow_the_port_before_and_chosen_ones_start_where_chosen() {
        let mut routing = Routing::default();
        // Main stereo, a stereo side-chain, a mono aux.
        let ports = [2, 2, 1];
        assert_eq!(
            routing.resolve(true, &ports),
            vec![Some(0), Some(2), Some(4)]
        );
        routing.set(true, 1, PortRoute::From(6));
        assert_eq!(
            routing.resolve(true, &ports),
            vec![Some(0), Some(6), Some(8)]
        );
        routing.set(true, 0, PortRoute::Off);
        assert_eq!(routing.resolve(true, &ports), vec![None, Some(6), Some(8)]);
        assert_eq!(channels_reached(&routing.resolve(true, &ports), &ports), 9);
        // Outputs are apart.
        assert_eq!(
            routing.resolve(false, &ports),
            vec![Some(0), Some(2), Some(4)]
        );
    }

    #[test]
    fn setting_a_port_back_to_automatic_forgets_it() {
        let mut routing = Routing::default();
        routing.set(false, 2, PortRoute::Off);
        assert_eq!(
            routing.outputs,
            vec![PortRoute::Auto, PortRoute::Auto, PortRoute::Off]
        );
        routing.set(false, 2, PortRoute::Auto);
        assert_eq!(routing, Routing::default());
    }

    #[test]
    fn routes_are_saved_by_name() {
        let routing = Routing {
            inputs: vec![PortRoute::Auto, PortRoute::From(2)],
            outputs: vec![PortRoute::Off],
        };
        let json = serde_json::to_value(&routing).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "inputs": ["auto", { "from": 2 }], "outputs": ["off"] })
        );
        assert_eq!(serde_json::from_value::<Routing>(json).unwrap(), routing);
    }

    #[test]
    fn a_port_is_offered_each_place_it_fits_a_port_width_apart() {
        let names = vec![
            "In 1".to_string(),
            "In 2".to_string(),
            String::new(),
            String::new(),
        ];
        let entries = port_entries(true, 1, 2, PortRoute::Auto, Some(2), 4, &names);
        let action = |route| MenuAction::Route {
            is_input: true,
            port: 1,
            route,
        };
        assert_eq!(
            entries,
            vec![
                MenuEntry::item("Automatic (3–4)", true, action(PortRoute::Auto)),
                MenuEntry::item("Off", false, action(PortRoute::Off)),
                MenuEntry::Separator,
                MenuEntry::item("1–2 (In 1, In 2)", false, action(PortRoute::From(0))),
                MenuEntry::item("3–4", false, action(PortRoute::From(2))),
            ]
        );
    }

    #[test]
    fn a_chosen_place_the_device_lacks_stays_listed_and_ticked() {
        let entries = port_entries(false, 0, 1, PortRoute::From(5), Some(5), 2, &[]);
        let action = |route| MenuAction::Route {
            is_input: false,
            port: 0,
            route,
        };
        assert_eq!(
            entries,
            vec![
                MenuEntry::item("Automatic", false, action(PortRoute::Auto)),
                MenuEntry::item("Off", false, action(PortRoute::Off)),
                MenuEntry::Separator,
                MenuEntry::item("1", false, action(PortRoute::From(0))),
                MenuEntry::item("2", false, action(PortRoute::From(1))),
                MenuEntry::item("6", true, action(PortRoute::From(5))),
            ]
        );
    }
}
