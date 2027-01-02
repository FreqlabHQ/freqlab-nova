//! The URIs of the LV2 vocabulary (and the RDF ones it builds on) this host reads.

pub(crate) mod rdf {
    pub(crate) const TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
    pub(crate) const VALUE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#value";
}

pub(crate) mod rdfs {
    pub(crate) const SEE_ALSO: &str = "http://www.w3.org/2000/01/rdf-schema#seeAlso";
}

pub(crate) mod doap {
    pub(crate) const NAME: &str = "http://usefulinc.com/ns/doap#name";
    pub(crate) const MAINTAINER: &str = "http://usefulinc.com/ns/doap#maintainer";
    pub(crate) const DEVELOPER: &str = "http://usefulinc.com/ns/doap#developer";
}

pub(crate) mod foaf {
    pub(crate) const NAME: &str = "http://xmlns.com/foaf/0.1/name";
}

pub(crate) mod lv2 {
    pub(crate) const NS: &str = "http://lv2plug.in/ns/lv2core#";
    pub(crate) const PLUGIN: &str = "http://lv2plug.in/ns/lv2core#Plugin";
    pub(crate) const BINARY: &str = "http://lv2plug.in/ns/lv2core#binary";
    pub(crate) const PORT: &str = "http://lv2plug.in/ns/lv2core#port";
    pub(crate) const INDEX: &str = "http://lv2plug.in/ns/lv2core#index";
    pub(crate) const SYMBOL: &str = "http://lv2plug.in/ns/lv2core#symbol";
    pub(crate) const NAME: &str = "http://lv2plug.in/ns/lv2core#name";
    pub(crate) const DEFAULT: &str = "http://lv2plug.in/ns/lv2core#default";
    pub(crate) const MINIMUM: &str = "http://lv2plug.in/ns/lv2core#minimum";
    pub(crate) const MAXIMUM: &str = "http://lv2plug.in/ns/lv2core#maximum";
    pub(crate) const PORT_PROPERTY: &str = "http://lv2plug.in/ns/lv2core#portProperty";
    pub(crate) const TOGGLED: &str = "http://lv2plug.in/ns/lv2core#toggled";
    pub(crate) const INTEGER: &str = "http://lv2plug.in/ns/lv2core#integer";
    pub(crate) const ENUMERATION: &str = "http://lv2plug.in/ns/lv2core#enumeration";
    pub(crate) const CONNECTION_OPTIONAL: &str = "http://lv2plug.in/ns/lv2core#connectionOptional";
    pub(crate) const IS_SIDE_CHAIN: &str = "http://lv2plug.in/ns/lv2core#isSideChain";
    pub(crate) const DESIGNATION: &str = "http://lv2plug.in/ns/lv2core#designation";
    pub(crate) const INPUT_PORT: &str = "http://lv2plug.in/ns/lv2core#InputPort";
    pub(crate) const OUTPUT_PORT: &str = "http://lv2plug.in/ns/lv2core#OutputPort";
    pub(crate) const AUDIO_PORT: &str = "http://lv2plug.in/ns/lv2core#AudioPort";
    pub(crate) const CONTROL_PORT: &str = "http://lv2plug.in/ns/lv2core#ControlPort";
    pub(crate) const CV_PORT: &str = "http://lv2plug.in/ns/lv2core#CVPort";
    pub(crate) const REQUIRED_FEATURE: &str = "http://lv2plug.in/ns/lv2core#requiredFeature";
    pub(crate) const OPTIONAL_FEATURE: &str = "http://lv2plug.in/ns/lv2core#optionalFeature";
    pub(crate) const MINOR_VERSION: &str = "http://lv2plug.in/ns/lv2core#minorVersion";
    pub(crate) const MICRO_VERSION: &str = "http://lv2plug.in/ns/lv2core#microVersion";
    pub(crate) const LATENCY: &str = "http://lv2plug.in/ns/lv2core#latency";
    pub(crate) const REPORTS_LATENCY: &str = "http://lv2plug.in/ns/lv2core#reportsLatency";
    pub(crate) const SAMPLE_RATE: &str = "http://lv2plug.in/ns/lv2core#sampleRate";
    pub(crate) const SCALE_POINT: &str = "http://lv2plug.in/ns/lv2core#scalePoint";
}

pub(crate) mod props {
    pub(crate) const LOGARITHMIC: &str = "http://lv2plug.in/ns/ext/port-props#logarithmic";
    pub(crate) const NOT_ON_GUI: &str = "http://lv2plug.in/ns/ext/port-props#notOnGUI";
    pub(crate) const NOT_AUTOMATIC: &str = "http://lv2plug.in/ns/ext/port-props#notAutomatic";
}

pub(crate) mod pg {
    /// The group a port (or a parameter) belongs to.
    pub(crate) const GROUP: &str = "http://lv2plug.in/ns/ext/port-groups#group";
}

pub(crate) mod atom {
    pub(crate) const ATOM_PORT: &str = "http://lv2plug.in/ns/ext/atom#AtomPort";
    pub(crate) const SUPPORTS: &str = "http://lv2plug.in/ns/ext/atom#supports";
}

pub(crate) mod midi {
    pub(crate) const MIDI_EVENT: &str = "http://lv2plug.in/ns/ext/midi#MidiEvent";
}

pub(crate) mod ui {
    pub(crate) const NS: &str = "http://lv2plug.in/ns/extensions/ui#";
    pub(crate) const UI: &str = "http://lv2plug.in/ns/extensions/ui#ui";
    pub(crate) const BINARY: &str = "http://lv2plug.in/ns/extensions/ui#binary";
    /// A UI that opens a window of its own, as a widget the host runs, shows and hides.
    pub(crate) const EXTERNAL_WIDGET: &str = "http://kxstudio.sf.net/ns/lv2ext/external-ui#Widget";
    /// The same, under the URI it was first given.
    pub(crate) const EXTERNAL: &str = "http://lv2plug.in/ns/extensions/ui#external";
    /// A UI the user isn't to resize; one that never resizes itself either.
    pub(crate) const NO_USER_RESIZE: &str = "http://lv2plug.in/ns/extensions/ui#noUserResize";
    pub(crate) const FIXED_SIZE: &str = "http://lv2plug.in/ns/extensions/ui#fixedSize";
    #[cfg(target_os = "linux")]
    pub(crate) const GTK: &str = "http://lv2plug.in/ns/extensions/ui#GtkUI";
    #[cfg(target_os = "linux")]
    pub(crate) const GTK3: &str = "http://lv2plug.in/ns/extensions/ui#Gtk3UI";
}

pub(crate) mod pset {
    pub(crate) const PRESET: &str = "http://lv2plug.in/ns/ext/presets#Preset";
    pub(crate) const VALUE: &str = "http://lv2plug.in/ns/ext/presets#value";
    /// The plugin's own state in a preset, as properties.
    pub(crate) const STATE: &str = "http://lv2plug.in/ns/ext/state#state";
}

pub(crate) mod patch {
    pub(crate) const WRITABLE: &str = "http://lv2plug.in/ns/ext/patch#writable";
    pub(crate) const READABLE: &str = "http://lv2plug.in/ns/ext/patch#readable";
    pub(crate) const RANGE: &str = "http://www.w3.org/2000/01/rdf-schema#range";
}

pub(crate) mod rdfs_label {
    pub(crate) const LABEL: &str = "http://www.w3.org/2000/01/rdf-schema#label";
}

pub(crate) mod applies {
    pub(crate) const APPLIES_TO: &str = "http://lv2plug.in/ns/lv2core#appliesTo";
}
