//! Patch parameters: parameters a plugin takes and reports as messages on its control
//! atom ports (`patch:Set`, `patch:Put`, `patch:Get`) rather than as control ports.
//!
//! The numeric ones (`atom:Float`, `Double`, `Int`, `Long`, `Bool`) are parameters to the
//! host, with IDs from [`FIRST_ID`] (port indexes, the other parameters' IDs, stay far
//! below). The host sends a `patch:Set` for a change and a `patch:Get` to hear them all,
//! and keeps the values the plugin reports.

use super::features::map;
use super::units::{self, Values};
use super::world::{Direction, Plugin, PortKind};
use crate::params::ParamInfo;

/// The first patch parameter's ID.
pub(crate) const FIRST_ID: u32 = 0x4000_0000;
/// `CLAP_PARAM_IS_STEPPED`, `CLAP_PARAM_IS_READONLY`, `CLAP_PARAM_IS_AUTOMATABLE`.
const STEPPED: u32 = 1 << 0;
const READONLY: u32 = 1 << 3;
const AUTOMATABLE: u32 = 1 << 5;

const ATOM: &str = "http://lv2plug.in/ns/ext/atom#";
const PATCH: &str = "http://lv2plug.in/ns/ext/patch#";
/// The port a plugin takes its messages on.
const CONTROL: &str = "http://lv2plug.in/ns/lv2core#control";

/// A value's atom type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Float,
    Double,
    Int,
    Long,
    Bool,
}

impl Kind {
    fn of(range: &str) -> Option<Self> {
        Some(match range.strip_prefix(ATOM)? {
            "Float" => Self::Float,
            "Double" => Self::Double,
            "Int" => Self::Int,
            "Long" => Self::Long,
            "Bool" => Self::Bool,
            _ => return None,
        })
    }

    fn stepped(self) -> bool {
        matches!(self, Self::Int | Self::Long | Self::Bool)
    }
}

/// The URIDs a patch message is made of.
#[derive(Debug, Clone, Copy)]
struct Urids {
    object: u32,
    set: u32,
    get: u32,
    put: u32,
    property: u32,
    value: u32,
    body: u32,
    urid: u32,
    float: u32,
    double: u32,
    int: u32,
    long: u32,
    bool: u32,
}

impl Urids {
    fn new() -> Self {
        let atom = |name: &str| map(&format!("{ATOM}{name}"));
        let patch = |name: &str| map(&format!("{PATCH}{name}"));
        Self {
            object: atom("Object"),
            set: patch("Set"),
            get: patch("Get"),
            put: patch("Put"),
            property: patch("property"),
            value: patch("value"),
            body: patch("body"),
            urid: atom("URID"),
            float: atom("Float"),
            double: atom("Double"),
            int: atom("Int"),
            long: atom("Long"),
            bool: atom("Bool"),
        }
    }

    fn type_of(&self, kind: Kind) -> u32 {
        match kind {
            Kind::Float => self.float,
            Kind::Double => self.double,
            Kind::Int => self.int,
            Kind::Long => self.long,
            Kind::Bool => self.bool,
        }
    }

    /// A value of atom type `kind`, as a number.
    fn read(&self, kind: u32, bytes: &[u8]) -> Option<f64> {
        let four = || bytes.get(..4)?.try_into().ok();
        let eight = || bytes.get(..8)?.try_into().ok();
        let value = if kind == self.float {
            f64::from(f32::from_ne_bytes(four()?))
        } else if kind == self.double {
            f64::from_ne_bytes(eight()?)
        } else if kind == self.int || kind == self.bool {
            f64::from(i32::from_ne_bytes(four()?))
        } else if kind == self.long {
            i64::from_ne_bytes(eight()?) as f64
        } else {
            return None;
        };
        value.is_finite().then_some(value)
    }
}

/// One numeric patch parameter.
#[derive(Debug, Clone)]
struct Param {
    urid: u32,
    name: String,
    kind: Kind,
    min: f64,
    max: f64,
    default: f64,
    writable: bool,
    /// Values it names, its unit, and its group's name (empty for none).
    points: Vec<(f32, String)>,
    unit: Option<String>,
    group: String,
}

impl Param {
    fn values(&self) -> Values<'_> {
        Values {
            points: &self.points,
            unit: self.unit.as_deref(),
            stepped: self.kind.stepped(),
        }
    }

    /// `value` in range, whole for a stepped one.
    fn fit(&self, value: f64) -> f64 {
        let value = value.clamp(self.min, self.max);
        if self.kind.stepped() {
            value.round()
        } else {
            value
        }
    }
}

/// The most bytes a `patch:Set` body takes.
const SET_BYTES: usize = 64;

/// Appends a `patch:Set` body giving parameter `param` `value` (already fitted) to `body`.
fn write_set(urids: &Urids, param: &Param, value: f64, body: &mut Vec<u8>) {
    start_object(body, urids.set);
    property(body, urids.property, urids.urid, &param.urid.to_ne_bytes());
    let (four, eight);
    let bytes: &[u8] = match param.kind {
        Kind::Float => {
            four = (value as f32).to_ne_bytes();
            &four
        }
        Kind::Int | Kind::Bool => {
            four = (value as i32).to_ne_bytes();
            &four
        }
        Kind::Double => {
            eight = value.to_ne_bytes();
            &eight
        }
        Kind::Long => {
            eight = (value as i64).to_ne_bytes();
            &eight
        }
    };
    property(body, urids.value, urids.type_of(param.kind), bytes);
}

/// What the audio thread needs to set patch parameters from automation: a copy of the
/// parameters, made on the main thread.
#[derive(Debug, Clone)]
pub(crate) struct Automation {
    params: Vec<Param>,
    urids: Urids,
    input: u32,
}

impl Automation {
    /// Appends a `patch:Set` for parameter `id` to `body`, without growing it: the
    /// message's place in `body` and the value set, or `None` for a parameter the host
    /// can't set or no room.
    pub(crate) fn write(&self, id: u32, value: f64, body: &mut Vec<u8>) -> Option<(Placed, f64)> {
        let param = self.params.get(id.checked_sub(FIRST_ID)? as usize)?;
        if !param.writable || !value.is_finite() || body.capacity() - body.len() < SET_BYTES {
            return None;
        }
        let value = param.fit(value);
        let start = body.len();
        write_set(&self.urids, param, value, body);
        Some((
            Placed {
                port: self.input,
                kind: self.urids.object,
                start,
                len: body.len() - start,
            },
            value,
        ))
    }
}

/// A message written among others: the port it goes to, its atom type, and where its body
/// is.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Placed {
    pub(crate) port: u32,
    pub(crate) kind: u32,
    pub(crate) start: usize,
    pub(crate) len: usize,
}

/// A message for the plugin: the port it goes to, its atom type, its body.
pub(crate) type Message = (u32, u32, Vec<u8>);

/// A plugin's patch parameters and their values as last set or reported.
#[derive(Debug)]
pub(crate) struct Patch {
    params: Vec<Param>,
    values: Vec<f64>,
    urids: Urids,
    /// The atom ports the messages go in and come out of.
    input: Option<u32>,
    output: Option<u32>,
}

impl Patch {
    pub(crate) fn new(plugin: &Plugin) -> Self {
        let params: Vec<Param> = plugin
            .parameters
            .iter()
            .filter_map(|parameter| {
                let kind = Kind::of(&parameter.range)?;
                let (low, high) = match kind {
                    Kind::Bool => (0.0, 1.0),
                    _ => (
                        parameter.minimum.unwrap_or(0.0),
                        parameter.maximum.unwrap_or(1.0),
                    ),
                };
                let (min, max) = (low.min(high), high.max(low));
                Some(Param {
                    urid: map(&parameter.uri),
                    name: parameter.name.clone(),
                    kind,
                    min,
                    max,
                    default: parameter.default.unwrap_or(min).clamp(min, max),
                    writable: parameter.writable,
                    points: parameter.scale_points.clone(),
                    unit: parameter.unit.clone(),
                    group: parameter.group.clone().unwrap_or_default(),
                })
            })
            .collect();
        let port = |direction| {
            let atoms = || {
                plugin.ports.iter().filter(move |port| {
                    port.direction == direction && matches!(port.kind, PortKind::Atom { .. })
                })
            };
            atoms()
                .find(|port| port.designation.as_deref() == Some(CONTROL))
                .or_else(|| atoms().next())
                .map(|port| port.index)
        };
        Self {
            values: params.iter().map(|param| param.default).collect(),
            params,
            urids: Urids::new(),
            input: port(Direction::Input),
            output: port(Direction::Output),
        }
    }

    /// Whether the plugin has patch parameters the host can reach.
    pub(crate) fn is_empty(&self) -> bool {
        self.params.is_empty() || self.input.is_none()
    }

    pub(crate) fn infos(&self) -> Vec<ParamInfo> {
        if self.is_empty() {
            return Vec::new();
        }
        self.params
            .iter()
            .enumerate()
            .map(|(index, param)| {
                let mut flags = 0;
                if param.kind.stepped() {
                    flags |= STEPPED;
                }
                if param.writable {
                    flags |= AUTOMATABLE;
                } else {
                    flags |= READONLY;
                }
                ParamInfo {
                    id: FIRST_ID + index as u32,
                    name: param.name.clone(),
                    module: param.group.clone(),
                    min: param.min,
                    max: param.max,
                    default: param.default,
                    flags,
                }
            })
            .collect()
    }

    fn index(&self, id: u32) -> Option<usize> {
        let index = id.checked_sub(FIRST_ID)? as usize;
        (!self.is_empty() && index < self.params.len()).then_some(index)
    }

    /// Whether `id` is one of these parameters'.
    pub(crate) fn has(&self, id: u32) -> bool {
        self.index(id).is_some()
    }

    /// The parameters for a node, when there are any the host can reach.
    pub(crate) fn automation(&self) -> Option<Automation> {
        if self.params.is_empty() {
            return None;
        }
        Some(Automation {
            params: self.params.clone(),
            urids: self.urids,
            input: self.input?,
        })
    }

    /// Keeps the value automation gave parameter `id`.
    pub(crate) fn automated(&mut self, id: u32, value: f64) {
        if let Some(slot) = self.index(id).and_then(|index| self.values.get_mut(index)) {
            *slot = value;
        }
    }

    pub(crate) fn value(&self, id: u32) -> Option<f64> {
        self.values.get(self.index(id)?).copied()
    }

    /// Parameter `id`'s `value` as text, as a port's ([`units::text`]).
    pub(crate) fn text(&self, id: u32, value: f64) -> Option<String> {
        units::text(self.params.get(self.index(id)?)?.values(), value as f32)
    }

    /// The value `text` names for parameter `id`, as a port's ([`units::value`]).
    pub(crate) fn value_of_text(&self, id: u32, text: &str) -> Option<f64> {
        units::value(self.params.get(self.index(id)?)?.values(), text).map(f64::from)
    }

    /// Takes `value` (clamped, rounded for a stepped one) for parameter `id`; returns
    /// the `patch:Set` that tells the plugin, or `None` for one it doesn't let the host set.
    pub(crate) fn set(&mut self, id: u32, value: f64) -> Option<Message> {
        let index = self.index(id)?;
        let param = self.params.get(index)?;
        if !param.writable || !value.is_finite() {
            return None;
        }
        let value = param.fit(value);
        let mut body = Vec::with_capacity(SET_BYTES);
        write_set(&self.urids, param, value, &mut body);
        if let Some(slot) = self.values.get_mut(index) {
            *slot = value;
        }
        Some((self.input?, self.urids.object, body))
    }

    /// A `patch:Get` asking the plugin for every parameter's value.
    pub(crate) fn get_all(&self) -> Option<Message> {
        if self.is_empty() {
            return None;
        }
        Some((self.input?, self.urids.object, header(self.urids.get)))
    }

    /// The values a message from the plugin's `port` reports (`patch:Set`, `patch:Put`):
    /// the parameters' IDs and values, which are kept.
    pub(crate) fn heard(&mut self, port: u32, kind: u32, body: &[u8]) -> Vec<(u32, f64)> {
        let mut heard = Vec::new();
        if self.is_empty() || Some(port) != self.output || kind != self.urids.object {
            return heard;
        }
        let Some(otype) = word(body, 4) else {
            return heard;
        };
        if otype == self.urids.set {
            let (mut key, mut value) = (None, None);
            for (name, kind, bytes) in properties(body) {
                if name == self.urids.property && kind == self.urids.urid {
                    key = word(bytes, 0);
                } else if name == self.urids.value {
                    value = Some((kind, bytes));
                }
            }
            if let (Some(key), Some((kind, bytes))) = (key, value) {
                self.take(key, kind, bytes, &mut heard);
            }
        } else if otype == self.urids.put {
            for (name, kind, bytes) in properties(body) {
                if name == self.urids.body && kind == self.urids.object {
                    for (key, kind, value) in properties(bytes) {
                        self.take(key, kind, value, &mut heard);
                    }
                }
            }
        }
        heard
    }

    fn take(&mut self, key: u32, kind: u32, bytes: &[u8], heard: &mut Vec<(u32, f64)>) {
        let Some(index) = self.params.iter().position(|param| param.urid == key) else {
            return;
        };
        let Some(value) = self.urids.read(kind, bytes) else {
            return;
        };
        if let Some(slot) = self.values.get_mut(index) {
            *slot = value;
            heard.push((FIRST_ID + index as u32, value));
        }
    }
}

/// An object body's start: no subject, the object's type.
fn header(otype: u32) -> Vec<u8> {
    let mut body = Vec::with_capacity(SET_BYTES);
    start_object(&mut body, otype);
    body
}

/// Appends an object body's start (no subject, the object's type) to `body`.
fn start_object(body: &mut Vec<u8>, otype: u32) {
    body.extend_from_slice(&0_u32.to_ne_bytes());
    body.extend_from_slice(&otype.to_ne_bytes());
}

/// Adds a property (its key, no context, an atom of type `kind`) to an object body.
fn property(body: &mut Vec<u8>, key: u32, kind: u32, value: &[u8]) {
    body.extend_from_slice(&key.to_ne_bytes());
    body.extend_from_slice(&0_u32.to_ne_bytes());
    body.extend_from_slice(&(value.len() as u32).to_ne_bytes());
    body.extend_from_slice(&kind.to_ne_bytes());
    body.extend_from_slice(value);
    body.resize(body.len().next_multiple_of(8), 0);
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// An object body's properties: key, value type, value bytes.
fn properties(body: &[u8]) -> impl Iterator<Item = (u32, u32, &[u8])> {
    let mut at = 8;
    std::iter::from_fn(move || {
        let key = word(body, at)?;
        let size = word(body, at + 8)? as usize;
        let kind = word(body, at + 12)?;
        let value = body.get(at + 16..at + 16 + size)?;
        at = (at + 16 + size).next_multiple_of(8);
        Some((key, kind, value))
    })
}

#[cfg(test)]
mod tests {
    use super::super::world::{Parameter, Port};
    use super::*;

    fn atom_port(index: u32, direction: Direction) -> Port {
        Port {
            index,
            symbol: format!("p{index}"),
            name: String::new(),
            direction,
            kind: PortKind::Atom {
                midi: false,
                position: false,
            },
            default: None,
            minimum: None,
            maximum: None,
            toggled: false,
            integer: false,
            enumeration: false,
            logarithmic: false,
            hidden: false,
            optional: false,
            rate_relative: false,
            sidechain: false,
            designation: None,
            minimum_size: None,
            scale_points: Vec::new(),
            unit: None,
            not_automatic: false,
            group: None,
        }
    }

    fn plugin() -> Plugin {
        let parameter = |uri: &str, range: &str, writable| Parameter {
            uri: uri.into(),
            name: uri.rsplit(':').next().unwrap_or(uri).into(),
            range: format!("{ATOM}{range}"),
            default: Some(0.5),
            minimum: Some(0.0),
            maximum: Some(10.0),
            writable,
            scale_points: Vec::new(),
            unit: Some("dB".into()),
            group: Some("Output".into()),
        };
        Plugin {
            uri: "urn:nova:test:patch".into(),
            bundle: Default::default(),
            binary: Default::default(),
            name: "Patch".into(),
            vendor: String::new(),
            classes: Vec::new(),
            ports: vec![
                atom_port(0, Direction::Input),
                atom_port(1, Direction::Output),
            ],
            ports_listed: 2,
            required_features: Vec::new(),
            uis: Vec::new(),
            parameters: vec![
                parameter("urn:nova:test:patch:gain", "Float", true),
                parameter("urn:nova:test:patch:sample", "Path", true),
                parameter("urn:nova:test:patch:voices", "Int", true),
                parameter("urn:nova:test:patch:level", "Double", false),
            ],
            version: (0, 0),
        }
    }

    #[test]
    fn numeric_parameters_become_the_hosts_with_ids_past_the_ports() {
        let patch = Patch::new(&plugin());
        let infos = patch.infos();
        let names: Vec<_> = infos
            .iter()
            .map(|info| (info.id, info.name.as_str()))
            .collect();
        assert_eq!(
            names,
            [
                (FIRST_ID, "gain"),
                (FIRST_ID + 1, "voices"),
                (FIRST_ID + 2, "level")
            ],
            "a path isn't a number"
        );
        assert_eq!(infos[1].flags, STEPPED | AUTOMATABLE);
        assert_eq!(infos[2].flags, READONLY, "reported, not automated");
        assert_eq!(infos[0].module, "Output", "its group");
        assert_eq!(patch.value(FIRST_ID), Some(0.5));
        assert_eq!(patch.value(3), None);
        // Its value as text with its unit, and back.
        assert_eq!(patch.text(FIRST_ID, 0.5).as_deref(), Some("0.500 dB"));
        assert_eq!(patch.value_of_text(FIRST_ID, "-3 dB"), Some(-3.0));
        assert_eq!(patch.text(3, 0.5), None);
    }

    #[test]
    fn a_set_goes_to_the_control_port_and_reads_back_as_one() {
        let mut patch = Patch::new(&plugin());
        assert!(patch.set(FIRST_ID + 2, 1.0).is_none(), "read-only");
        let (port, kind, body) = patch.set(FIRST_ID + 1, 3.7).unwrap();
        assert_eq!((port, kind), (0, patch.urids.object));
        assert_eq!(patch.value(FIRST_ID + 1), Some(4.0), "rounded");
        // The same message from the plugin's output reports the value.
        patch.values[1] = 0.0;
        assert!(
            patch.heard(0, kind, &body).is_empty(),
            "not the output port"
        );
        assert_eq!(patch.heard(1, kind, &body), [(FIRST_ID + 1, 4.0)]);
        assert_eq!(patch.value(FIRST_ID + 1), Some(4.0));
        let (port, _, get) = patch.get_all().unwrap();
        assert_eq!((port, word(&get, 4)), (0, Some(patch.urids.get)));
    }

    #[test]
    fn a_put_reports_every_value_in_its_body() {
        let mut patch = Patch::new(&plugin());
        let urids = patch.urids;
        let mut inner = header(0);
        property(
            &mut inner,
            map("urn:nova:test:patch:gain"),
            urids.float,
            &2.5_f32.to_ne_bytes(),
        );
        property(
            &mut inner,
            map("urn:nova:test:patch:level"),
            urids.double,
            &7.0_f64.to_ne_bytes(),
        );
        property(
            &mut inner,
            map("urn:nova:test:unknown"),
            urids.float,
            &1.0_f32.to_ne_bytes(),
        );
        let mut put = header(urids.put);
        property(&mut put, urids.body, urids.object, &inner);
        assert_eq!(
            patch.heard(1, urids.object, &put),
            [(FIRST_ID, 2.5), (FIRST_ID + 2, 7.0)]
        );
        // Cut short, it reads as far as it goes.
        assert!(patch.heard(1, urids.object, &put[..12]).is_empty());
    }
}
