//! LV2 plugins found in bundles: each bundle's `manifest.ttl` names its plugins and the
//! files that describe them, which are read only for the plugins the host looks at.

use std::path::{Component, Path, PathBuf};

use super::store::{Node, Store, file_uri_to_path};
use super::uris::{atom, doap, foaf, lv2, midi, patch, pg, props, rdf, rdfs, rdfs_label, ui};
use crate::extensions::{PortLayout, PortShape};

/// Which way a port goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    Input,
    Output,
}

/// What a port carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PortKind {
    Audio,
    Control,
    /// Atom sequences; `midi` when they carry MIDI events, `position` when they take the
    /// host's transport (`time:Position`).
    Atom {
        midi: bool,
        position: bool,
    },
    Cv,
    /// A port type this host doesn't know: a plugin that needs it isn't loaded.
    Unknown,
}

/// One port, as the plugin describes it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Port {
    pub(crate) index: u32,
    pub(crate) symbol: String,
    pub(crate) name: String,
    pub(crate) direction: Direction,
    pub(crate) kind: PortKind,
    pub(crate) default: Option<f32>,
    pub(crate) minimum: Option<f32>,
    pub(crate) maximum: Option<f32>,
    pub(crate) toggled: bool,
    pub(crate) integer: bool,
    pub(crate) enumeration: bool,
    pub(crate) logarithmic: bool,
    pub(crate) hidden: bool,
    /// Not meant to be automated (`pprops:notAutomatic`).
    pub(crate) not_automatic: bool,
    /// It may be left unconnected.
    pub(crate) optional: bool,
    /// Its minimum, maximum and default are fractions of the sample rate
    /// (`lv2:sampleRate`).
    pub(crate) rate_relative: bool,
    pub(crate) sidechain: bool,
    /// What it stands for (`lv2:latency`, `lv2:enabled`, ...), as a URI.
    pub(crate) designation: Option<String>,
    /// The smallest buffer an atom port needs (`resize-port:minimumSize`), in bytes.
    pub(crate) minimum_size: Option<u32>,
    /// Values it names (`lv2:scalePoint`): the value and its label.
    pub(crate) scale_points: Vec<(f32, String)>,
    /// Its unit's symbol (`units:unit`), such as `dB`.
    pub(crate) unit: Option<String>,
    /// The name of the group it is in (`pg:group`).
    pub(crate) group: Option<String>,
}

/// Audio or CV ports the host takes as one bus, a channel each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Bus {
    /// Port indices, in channel order.
    pub(crate) ports: Vec<u32>,
    /// Its ports carry control voltage (`lv2:CVPort`), not sound.
    pub(crate) cv: bool,
}

impl Bus {
    /// Its shape: CV channels are a bare count, since they stand for no speakers.
    pub(crate) fn shape(&self) -> PortShape {
        let channels = self.ports.len() as u32;
        if self.cv {
            PortShape {
                channels,
                layout: PortLayout::Channels,
            }
        } else {
            PortShape::of_channels(channels)
        }
    }
}

/// A user interface a plugin offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ui {
    pub(crate) uri: String,
    /// Its type (`ui:X11UI`, `ui:CocoaUI`, `ui:WindowsUI`, a toolkit's), as a URI.
    pub(crate) kind: String,
    pub(crate) binary: PathBuf,
    /// The features it can't work without.
    pub(crate) required_features: Vec<String>,
    /// It says it has one size (`ui:noUserResize` or `ui:fixedSize`, as a required or an
    /// optional feature).
    pub(crate) fixed_size: bool,
}

/// A parameter a plugin takes and reports as patch messages on its atom ports
/// (`patch:writable`, `patch:readable`), not as a port.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Parameter {
    pub(crate) uri: String,
    pub(crate) name: String,
    /// Its value's atom type (`rdfs:range`), as a URI.
    pub(crate) range: String,
    pub(crate) default: Option<f64>,
    pub(crate) minimum: Option<f64>,
    pub(crate) maximum: Option<f64>,
    /// The host may set it (else it only reads it).
    pub(crate) writable: bool,
    /// Values it names, its unit and its group, as a port's.
    pub(crate) scale_points: Vec<(f32, String)>,
    pub(crate) unit: Option<String>,
    pub(crate) group: Option<String>,
}

/// A plugin as its bundle describes it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Plugin {
    pub(crate) uri: String,
    pub(crate) bundle: PathBuf,
    pub(crate) binary: PathBuf,
    pub(crate) name: String,
    pub(crate) vendor: String,
    /// Its classes (`lv2:ReverbPlugin`, ...), as URIs.
    pub(crate) classes: Vec<String>,
    pub(crate) ports: Vec<Port>,
    /// How many ports the description lists, the ones it describes too poorly to use
    /// (no direction, symbol or index) included.
    pub(crate) ports_listed: usize,
    pub(crate) required_features: Vec<String>,
    pub(crate) uis: Vec<Ui>,
    /// Parameters it takes and reports as patch messages rather than ports.
    pub(crate) parameters: Vec<Parameter>,
    /// `lv2:minorVersion` and `lv2:microVersion` (0 when absent).
    pub(crate) version: (u32, u32),
}

impl Plugin {
    /// `minor.micro`, as LV2 versions are written.
    pub(crate) fn version_text(&self) -> String {
        format!("{}.{}", self.version.0, self.version.1)
    }

    /// The bytes of each atom port's buffer: the host's size, or more when a port asks for
    /// more (`resize-port:minimumSize`), up to a limit.
    pub(crate) fn sequence_bytes(&self) -> usize {
        self.ports
            .iter()
            .filter(|port| matches!(port.kind, PortKind::Atom { .. }))
            .filter_map(|port| port.minimum_size)
            .map(|size| size as usize)
            .fold(super::features::SEQUENCE_BYTES, usize::max)
            .min(MOST_SEQUENCE_BYTES)
    }

    /// The signal ports going `direction` as buses, each with its ports in index order:
    /// the main audio ports (every one not marked a sidechain), the sidechains, then the
    /// CV ports. Empty buses are left out.
    pub(crate) fn buses(&self, direction: Direction) -> Vec<Bus> {
        let ports = |wanted: fn(&Port) -> bool| -> Vec<u32> {
            self.ports
                .iter()
                .filter(|port| port.direction == direction && wanted(port))
                .map(|port| port.index)
                .collect()
        };
        [
            Bus {
                ports: ports(|port| port.kind == PortKind::Audio && !port.sidechain),
                cv: false,
            },
            Bus {
                ports: ports(|port| port.kind == PortKind::Audio && port.sidechain),
                cv: false,
            },
            Bus {
                ports: ports(|port| port.kind == PortKind::Cv),
                cv: true,
            },
        ]
        .into_iter()
        .filter(|bus| !bus.ports.is_empty())
        .collect()
    }

    /// The first port designated `designation` going `direction`.
    pub(crate) fn designated(&self, designation: &str, direction: Direction) -> Option<&Port> {
        self.ports.iter().find(|port| {
            port.direction == direction && port.designation.as_deref() == Some(designation)
        })
    }
}

/// The plugins one bundle describes, each read from its manifest and the files it names.
pub(crate) fn bundle_plugins(bundle: &Path) -> Vec<Plugin> {
    let mut store = Store::default();
    store.read(&bundle.join("manifest.ttl"));
    let plugin_type = Node::Uri(lv2::PLUGIN.into());
    let uris: Vec<Node> = store.subjects(rdf::TYPE, &plugin_type).cloned().collect();
    uris.iter()
        .filter_map(|subject| {
            read_descriptions(&mut store, subject, bundle);
            describe(&store, subject, bundle)
        })
        .collect()
}

/// The plugin `uri` as `bundle` describes it, reading only its own files (a bundle may
/// describe hundreds of plugins).
pub(crate) fn bundle_plugin(bundle: &Path, uri: &str) -> Option<Plugin> {
    let mut store = Store::default();
    store.read(&bundle.join("manifest.ttl"));
    let subject = Node::Uri(uri.into());
    if !store.says(&subject, rdf::TYPE, &Node::Uri(lv2::PLUGIN.into())) {
        return None;
    }
    read_descriptions(&mut store, &subject, bundle);
    describe(&store, &subject, bundle)
}

/// Reads the files the manifest names for `subject` and for its user interfaces: in the
/// bundle only, as a file outside it isn't this bundle's to name.
fn read_descriptions(store: &mut Store, subject: &Node, bundle: &Path) {
    let files = |store: &Store, node: &Node| -> Vec<PathBuf> {
        store
            .objects(node, rdfs::SEE_ALSO)
            .filter_map(Node::uri)
            .filter_map(|uri| inside(bundle, uri))
            .collect()
    };
    for file in files(store, subject) {
        store.read(&file);
    }
    let uis: Vec<Node> = store.objects(subject, ui::UI).cloned().collect();
    for node in uis {
        for file in files(store, &node) {
            store.read(&file);
        }
    }
}

/// The file `uri` names, if it is in `bundle`: under the bundle's path with no `..` or `.`
/// once decoded (checked before the file system is touched, so a name can't make the host
/// reach anywhere else), and the file it really is (links followed) inside the folder the
/// bundle really is. A bundle's descriptions are what the host reads.
pub(crate) fn inside(bundle: &Path, uri: &str) -> Option<PathBuf> {
    let path = named_inside(bundle, uri)?;
    let real = path.canonicalize().ok()?;
    let root = bundle.canonicalize().ok()?;
    real.starts_with(&root).then_some(path)
}

/// The binary `uri` names, if its name is in `bundle` (as [`inside`]) and it is a file.
/// Unlike a description it may be a link to a library elsewhere, as system packages
/// install them: the code a bundle names is the bundle's choice either way, and a bundle
/// could as well hold a copy.
fn binary_inside(bundle: &Path, uri: &str) -> Option<PathBuf> {
    let path = named_inside(bundle, uri)?;
    path.is_file().then_some(path)
}

/// `uri`'s path, if it is under the bundle's with no `..` or `.` once decoded.
fn named_inside(bundle: &Path, uri: &str) -> Option<PathBuf> {
    let path = file_uri_to_path(uri)?;
    let leaves = path
        .components()
        .any(|part| matches!(part, Component::ParentDir | Component::CurDir));
    (!leaves && path.starts_with(bundle)).then_some(path)
}

fn describe(store: &Store, subject: &Node, bundle: &Path) -> Option<Plugin> {
    let uri = subject.uri()?.to_owned();
    let binary = store
        .object(subject, lv2::BINARY)
        .and_then(Node::uri)
        .and_then(|uri| binary_inside(bundle, uri))?;
    let text = |node: &Node, predicate: &str| {
        store
            .object(node, predicate)
            .and_then(Node::literal)
            .map(str::to_owned)
    };
    let name = text(subject, doap::NAME)?;
    let vendor = store
        .object(subject, doap::MAINTAINER)
        .or_else(|| store.object(subject, doap::DEVELOPER))
        .and_then(|person| text(person, foaf::NAME))
        .unwrap_or_default();
    let version = |predicate| {
        store
            .object(subject, predicate)
            .and_then(Node::number)
            .map_or(0, |number| number.max(0.0) as u32)
    };
    let uris = |predicate| -> Vec<String> {
        store
            .objects(subject, predicate)
            .filter_map(Node::uri)
            .map(str::to_owned)
            .collect()
    };
    let ports_listed = store.objects(subject, lv2::PORT).count();
    let mut ports: Vec<Port> = store
        .objects(subject, lv2::PORT)
        .filter_map(|port| describe_port(store, port))
        .collect();
    ports.sort_by_key(|port| port.index);
    let uis = store
        .objects(subject, ui::UI)
        .filter_map(|node| {
            let kind = store
                .objects(node, rdf::TYPE)
                .filter_map(Node::uri)
                .find(|kind| kind.starts_with(ui::NS) || *kind == ui::EXTERNAL_WIDGET)?
                .to_owned();
            let binary = store
                .object(node, ui::BINARY)
                .or_else(|| store.object(node, lv2::BINARY))
                .and_then(Node::uri)
                .and_then(|uri| binary_inside(bundle, uri))?;
            let required_features: Vec<String> = store
                .objects(node, lv2::REQUIRED_FEATURE)
                .filter_map(Node::uri)
                .map(str::to_owned)
                .collect();
            let fixed_size = required_features
                .iter()
                .map(String::as_str)
                .chain(
                    store
                        .objects(node, lv2::OPTIONAL_FEATURE)
                        .filter_map(Node::uri),
                )
                .any(|feature| feature == ui::NO_USER_RESIZE || feature == ui::FIXED_SIZE);
            Some(Ui {
                uri: node.uri()?.to_owned(),
                kind,
                binary,
                required_features,
                fixed_size,
            })
        })
        .collect();
    Some(Plugin {
        uri,
        bundle: bundle.to_path_buf(),
        binary,
        name,
        vendor,
        classes: uris(rdf::TYPE)
            .into_iter()
            .filter(|class| class != lv2::PLUGIN)
            .collect(),
        ports,
        ports_listed,
        required_features: uris(lv2::REQUIRED_FEATURE),
        uis,
        parameters: parameters(store, subject),
        version: (version(lv2::MINOR_VERSION), version(lv2::MICRO_VERSION)),
    })
}

/// The plugin's patch parameters: the ones it lets the host set, then the ones it only
/// reports.
fn parameters(store: &Store, plugin: &Node) -> Vec<Parameter> {
    let mut found: Vec<Parameter> = Vec::new();
    for (predicate, writable) in [(patch::WRITABLE, true), (patch::READABLE, false)] {
        for node in store.objects(plugin, predicate) {
            let Some(uri) = node.uri() else {
                continue;
            };
            if found.iter().any(|known| known.uri == uri) {
                continue;
            }
            let number = |predicate| store.object(node, predicate).and_then(Node::number);
            let name = store
                .object(node, rdfs_label::LABEL)
                .or_else(|| store.object(node, lv2::NAME))
                .and_then(Node::literal)
                .map_or_else(
                    || uri.rsplit(['#', '/']).next().unwrap_or(uri).to_owned(),
                    str::to_owned,
                );
            found.push(Parameter {
                uri: uri.to_owned(),
                name,
                range: store
                    .object(node, patch::RANGE)
                    .and_then(Node::uri)
                    .unwrap_or_default()
                    .to_owned(),
                default: number(lv2::DEFAULT),
                minimum: number(lv2::MINIMUM),
                maximum: number(lv2::MAXIMUM),
                writable,
                scale_points: scale_points(store, node),
                unit: unit(store, node),
                group: group(store, node),
            });
        }
    }
    found
}

fn describe_port(store: &Store, port: &Node) -> Option<Port> {
    let is = |class: &str| store.says(port, rdf::TYPE, &Node::Uri(class.into()));
    let has = |property: &str| store.says(port, lv2::PORT_PROPERTY, &Node::Uri(property.into()));
    let direction = if is(lv2::INPUT_PORT) {
        Direction::Input
    } else if is(lv2::OUTPUT_PORT) {
        Direction::Output
    } else {
        return None;
    };
    let kind = if is(lv2::AUDIO_PORT) {
        PortKind::Audio
    } else if is(lv2::CONTROL_PORT) {
        PortKind::Control
    } else if is(atom::ATOM_PORT) {
        PortKind::Atom {
            midi: store.says(port, atom::SUPPORTS, &Node::Uri(midi::MIDI_EVENT.into())),
            position: store.says(
                port,
                atom::SUPPORTS,
                &Node::Uri(super::time::POSITION.into()),
            ),
        }
    } else if is(lv2::CV_PORT) {
        PortKind::Cv
    } else {
        PortKind::Unknown
    };
    let number = |predicate| {
        store
            .object(port, predicate)
            .and_then(Node::number)
            .map(|value| value as f32)
    };
    let symbol = store.object(port, lv2::SYMBOL)?.literal()?.to_owned();
    Some(Port {
        index: store
            .object(port, lv2::INDEX)
            .and_then(Node::number)
            .filter(|index| *index >= 0.0 && index.fract() == 0.0)? as u32,
        name: store
            .object(port, lv2::NAME)
            .and_then(Node::literal)
            .map_or_else(|| symbol.clone(), str::to_owned),
        symbol,
        direction,
        kind,
        default: number(lv2::DEFAULT),
        minimum: number(lv2::MINIMUM),
        maximum: number(lv2::MAXIMUM),
        toggled: has(lv2::TOGGLED),
        integer: has(lv2::INTEGER),
        enumeration: has(lv2::ENUMERATION),
        logarithmic: has(props::LOGARITHMIC),
        hidden: has(props::NOT_ON_GUI),
        not_automatic: has(props::NOT_AUTOMATIC),
        optional: has(lv2::CONNECTION_OPTIONAL),
        rate_relative: has(lv2::SAMPLE_RATE),
        sidechain: has(lv2::IS_SIDE_CHAIN),
        // A latency port marked the older way (`lv2:reportsLatency`) stands for latency too.
        designation: store
            .object(port, lv2::DESIGNATION)
            .and_then(Node::uri)
            .map(str::to_owned)
            .or_else(|| has(lv2::REPORTS_LATENCY).then(|| lv2::LATENCY.to_owned())),
        minimum_size: store
            .object(port, MINIMUM_SIZE)
            .and_then(Node::number)
            .filter(|size| *size > 0.0)
            .map(|size| size.min(f64::from(u32::MAX)) as u32),
        scale_points: scale_points(store, port),
        unit: unit(store, port),
        group: group(store, port),
    })
}

/// The values a port or parameter names (`lv2:scalePoint`): each value and its label.
fn scale_points(store: &Store, node: &Node) -> Vec<(f32, String)> {
    store
        .objects(node, lv2::SCALE_POINT)
        .filter_map(|point| {
            let value = store.object(point, rdf::VALUE)?.number()?;
            let label = store.object(point, rdfs_label::LABEL)?.literal()?;
            Some((value as f32, label.to_owned()))
        })
        .collect()
}

/// A port's or parameter's unit symbol (`units:unit`).
fn unit(store: &Store, node: &Node) -> Option<String> {
    store
        .object(node, super::units::UNIT)
        .and_then(|unit| super::units::symbol(store, unit))
}

/// The name of the group a port or parameter is in (`pg:group`): the group's `lv2:name`,
/// else its label, else its symbol (which every group has).
fn group(store: &Store, node: &Node) -> Option<String> {
    let group = store.object(node, pg::GROUP)?;
    [lv2::NAME, rdfs_label::LABEL, lv2::SYMBOL]
        .into_iter()
        .find_map(|predicate| store.object(group, predicate).and_then(Node::literal))
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

/// `resize-port:minimumSize`.
const MINIMUM_SIZE: &str = "http://lv2plug.in/ns/ext/resize-port#minimumSize";
/// The most a plugin gets for an atom port's buffer, whatever it asks for.
const MOST_SEQUENCE_BYTES: usize = 16 * 1024 * 1024;

/// `path` as LV2 gives a bundle to its plugins: text ending in a path separator.
pub(crate) fn bundle_path(path: &Path) -> Option<String> {
    let mut text = path.to_str()?.to_owned();
    if !text.ends_with(std::path::MAIN_SEPARATOR) {
        text.push(std::path::MAIN_SEPARATOR);
    }
    Some(text)
}

#[cfg(test)]
#[path = "world_tests.rs"]
mod tests;
