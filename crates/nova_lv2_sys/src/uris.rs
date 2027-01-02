//! The URIs of the LV2 vocabulary, and the RDF terms it builds on, that Nova reads or
//! writes.

/// RDF.
pub mod rdf {
    /// `rdf:type`.
    pub const TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
    /// `rdf:value`.
    pub const VALUE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#value";
}

/// RDF Schema.
pub mod rdfs {
    /// `rdfs:seeAlso`.
    pub const SEE_ALSO: &str = "http://www.w3.org/2000/01/rdf-schema#seeAlso";
    /// `rdfs:label`.
    pub const LABEL: &str = "http://www.w3.org/2000/01/rdf-schema#label";
    /// `rdfs:comment`.
    pub const COMMENT: &str = "http://www.w3.org/2000/01/rdf-schema#comment";
    /// `rdfs:range`.
    pub const RANGE: &str = "http://www.w3.org/2000/01/rdf-schema#range";
}

/// DOAP (the project's description).
pub mod doap {
    /// `doap:name`.
    pub const NAME: &str = "http://usefulinc.com/ns/doap#name";
    /// `doap:maintainer`.
    pub const MAINTAINER: &str = "http://usefulinc.com/ns/doap#maintainer";
    /// `doap:developer`.
    pub const DEVELOPER: &str = "http://usefulinc.com/ns/doap#developer";
    /// `doap:license`.
    pub const LICENSE: &str = "http://usefulinc.com/ns/doap#license";
}

/// FOAF (people and organisations).
pub mod foaf {
    /// `foaf:name`.
    pub const NAME: &str = "http://xmlns.com/foaf/0.1/name";
    /// `foaf:homepage`.
    pub const HOMEPAGE: &str = "http://xmlns.com/foaf/0.1/homepage";
}

/// LV2 core.
pub mod lv2 {
    /// The namespace, for classes named after it (`lv2:DelayPlugin`).
    pub const NS: &str = "http://lv2plug.in/ns/lv2core#";
    /// `lv2:Plugin`.
    pub const PLUGIN: &str = "http://lv2plug.in/ns/lv2core#Plugin";
    /// `lv2:binary`.
    pub const BINARY: &str = "http://lv2plug.in/ns/lv2core#binary";
    /// `lv2:port`.
    pub const PORT: &str = "http://lv2plug.in/ns/lv2core#port";
    /// `lv2:index`.
    pub const INDEX: &str = "http://lv2plug.in/ns/lv2core#index";
    /// `lv2:symbol`.
    pub const SYMBOL: &str = "http://lv2plug.in/ns/lv2core#symbol";
    /// `lv2:name`.
    pub const NAME: &str = "http://lv2plug.in/ns/lv2core#name";
    /// `lv2:default`.
    pub const DEFAULT: &str = "http://lv2plug.in/ns/lv2core#default";
    /// `lv2:minimum`.
    pub const MINIMUM: &str = "http://lv2plug.in/ns/lv2core#minimum";
    /// `lv2:maximum`.
    pub const MAXIMUM: &str = "http://lv2plug.in/ns/lv2core#maximum";
    /// `lv2:portProperty`.
    pub const PORT_PROPERTY: &str = "http://lv2plug.in/ns/lv2core#portProperty";
    /// `lv2:toggled`.
    pub const TOGGLED: &str = "http://lv2plug.in/ns/lv2core#toggled";
    /// `lv2:integer`.
    pub const INTEGER: &str = "http://lv2plug.in/ns/lv2core#integer";
    /// `lv2:enumeration`.
    pub const ENUMERATION: &str = "http://lv2plug.in/ns/lv2core#enumeration";
    /// `lv2:connectionOptional`.
    pub const CONNECTION_OPTIONAL: &str = "http://lv2plug.in/ns/lv2core#connectionOptional";
    /// `lv2:isSideChain`.
    pub const IS_SIDE_CHAIN: &str = "http://lv2plug.in/ns/lv2core#isSideChain";
    /// `lv2:designation`.
    pub const DESIGNATION: &str = "http://lv2plug.in/ns/lv2core#designation";
    /// `lv2:InputPort`.
    pub const INPUT_PORT: &str = "http://lv2plug.in/ns/lv2core#InputPort";
    /// `lv2:OutputPort`.
    pub const OUTPUT_PORT: &str = "http://lv2plug.in/ns/lv2core#OutputPort";
    /// `lv2:AudioPort`.
    pub const AUDIO_PORT: &str = "http://lv2plug.in/ns/lv2core#AudioPort";
    /// `lv2:ControlPort`.
    pub const CONTROL_PORT: &str = "http://lv2plug.in/ns/lv2core#ControlPort";
    /// `lv2:CVPort`.
    pub const CV_PORT: &str = "http://lv2plug.in/ns/lv2core#CVPort";
    /// `lv2:requiredFeature`.
    pub const REQUIRED_FEATURE: &str = "http://lv2plug.in/ns/lv2core#requiredFeature";
    /// `lv2:optionalFeature`.
    pub const OPTIONAL_FEATURE: &str = "http://lv2plug.in/ns/lv2core#optionalFeature";
    /// `lv2:extensionData`.
    pub const EXTENSION_DATA: &str = "http://lv2plug.in/ns/lv2core#extensionData";
    /// `lv2:minorVersion`.
    pub const MINOR_VERSION: &str = "http://lv2plug.in/ns/lv2core#minorVersion";
    /// `lv2:microVersion`.
    pub const MICRO_VERSION: &str = "http://lv2plug.in/ns/lv2core#microVersion";
    /// `lv2:latency`, the designation of the port a plugin reports its latency on.
    pub const LATENCY: &str = "http://lv2plug.in/ns/lv2core#latency";
    /// `lv2:reportsLatency`, the older way to mark that port.
    pub const REPORTS_LATENCY: &str = "http://lv2plug.in/ns/lv2core#reportsLatency";
    /// `lv2:enabled`, the designation of the port that switches processing on (1) or off.
    pub const ENABLED: &str = "http://lv2plug.in/ns/lv2core#enabled";
    /// `lv2:freeWheeling`, the designation of the port set to 1 while the host renders
    /// faster than real time.
    pub const FREE_WHEELING: &str = "http://lv2plug.in/ns/lv2core#freeWheeling";
    /// `lv2:control`, the designation of a plugin's main event ports.
    pub const CONTROL: &str = "http://lv2plug.in/ns/lv2core#control";
    /// `lv2:sampleRate`.
    pub const SAMPLE_RATE: &str = "http://lv2plug.in/ns/lv2core#sampleRate";
    /// `lv2:scalePoint`.
    pub const SCALE_POINT: &str = "http://lv2plug.in/ns/lv2core#scalePoint";
    /// `lv2:appliesTo`.
    pub const APPLIES_TO: &str = "http://lv2plug.in/ns/lv2core#appliesTo";
    /// `lv2:project`.
    pub const PROJECT: &str = "http://lv2plug.in/ns/lv2core#project";
    /// `lv2:isLive`: the host runs plugins in time with audio hardware.
    pub const IS_LIVE: &str = "http://lv2plug.in/ns/lv2core#isLive";
    /// `lv2:inPlaceBroken`: a plugin that can't take one buffer in and out.
    pub const IN_PLACE_BROKEN: &str = "http://lv2plug.in/ns/lv2core#inPlaceBroken";
    /// `lv2:hardRTCapable`.
    pub const HARD_RT_CAPABLE: &str = "http://lv2plug.in/ns/lv2core#hardRTCapable";
}

/// Port properties.
pub mod props {
    /// `pprops:logarithmic`.
    pub const LOGARITHMIC: &str = "http://lv2plug.in/ns/ext/port-props#logarithmic";
    /// `pprops:notOnGUI`.
    pub const NOT_ON_GUI: &str = "http://lv2plug.in/ns/ext/port-props#notOnGUI";
    /// `pprops:notAutomatic`.
    pub const NOT_AUTOMATIC: &str = "http://lv2plug.in/ns/ext/port-props#notAutomatic";
    /// `pprops:rangeSteps`.
    pub const RANGE_STEPS: &str = "http://lv2plug.in/ns/ext/port-props#rangeSteps";
}

/// Port groups.
pub mod pg {
    /// The group a port (or a parameter) belongs to.
    pub const GROUP: &str = "http://lv2plug.in/ns/ext/port-groups#group";
}

/// Atoms.
pub mod atom {
    /// `atom:AtomPort`.
    pub const ATOM_PORT: &str = "http://lv2plug.in/ns/ext/atom#AtomPort";
    /// `atom:supports`.
    pub const SUPPORTS: &str = "http://lv2plug.in/ns/ext/atom#supports";
    /// `atom:bufferType`.
    pub const BUFFER_TYPE: &str = "http://lv2plug.in/ns/ext/atom#bufferType";
    /// `atom:Sequence`.
    pub const SEQUENCE: &str = "http://lv2plug.in/ns/ext/atom#Sequence";
    /// `atom:Chunk`.
    pub const CHUNK: &str = "http://lv2plug.in/ns/ext/atom#Chunk";
    /// `atom:Object`.
    pub const OBJECT: &str = "http://lv2plug.in/ns/ext/atom#Object";
    /// `atom:Blank`, the deprecated name of an object some hosts still send.
    pub const BLANK: &str = "http://lv2plug.in/ns/ext/atom#Blank";
    /// `atom:Int`.
    pub const INT: &str = "http://lv2plug.in/ns/ext/atom#Int";
    /// `atom:Long`.
    pub const LONG: &str = "http://lv2plug.in/ns/ext/atom#Long";
    /// `atom:Float`.
    pub const FLOAT: &str = "http://lv2plug.in/ns/ext/atom#Float";
    /// `atom:Double`.
    pub const DOUBLE: &str = "http://lv2plug.in/ns/ext/atom#Double";
    /// `atom:Bool`.
    pub const BOOL: &str = "http://lv2plug.in/ns/ext/atom#Bool";
    /// `atom:URID`.
    pub const URID: &str = "http://lv2plug.in/ns/ext/atom#URID";
    /// `atom:Path`.
    pub const PATH: &str = "http://lv2plug.in/ns/ext/atom#Path";
    /// `atom:String`: UTF-8 text, NUL-terminated.
    pub const STRING: &str = "http://lv2plug.in/ns/ext/atom#String";
    /// `atom:eventTransfer`, the UI protocol that carries atoms.
    pub const EVENT_TRANSFER: &str = "http://lv2plug.in/ns/ext/atom#eventTransfer";
}

/// MIDI.
pub mod midi {
    /// `midi:MidiEvent`: one MIDI message, SysEx included.
    pub const MIDI_EVENT: &str = "http://lv2plug.in/ns/ext/midi#MidiEvent";
}

/// Time.
pub mod time {
    /// `time:Position`, the class an atom port supports to be sent positions.
    pub const POSITION: &str = "http://lv2plug.in/ns/ext/time#Position";
    /// `time:frame`.
    pub const FRAME: &str = "http://lv2plug.in/ns/ext/time#frame";
    /// `time:speed`.
    pub const SPEED: &str = "http://lv2plug.in/ns/ext/time#speed";
    /// `time:bar`.
    pub const BAR: &str = "http://lv2plug.in/ns/ext/time#bar";
    /// `time:barBeat`.
    pub const BAR_BEAT: &str = "http://lv2plug.in/ns/ext/time#barBeat";
    /// `time:beat`.
    pub const BEAT: &str = "http://lv2plug.in/ns/ext/time#beat";
    /// `time:beatUnit`.
    pub const BEAT_UNIT: &str = "http://lv2plug.in/ns/ext/time#beatUnit";
    /// `time:beatsPerBar`.
    pub const BEATS_PER_BAR: &str = "http://lv2plug.in/ns/ext/time#beatsPerBar";
    /// `time:beatsPerMinute`.
    pub const BEATS_PER_MINUTE: &str = "http://lv2plug.in/ns/ext/time#beatsPerMinute";
}

/// URIDs.
pub mod urid {
    /// `urid:map`.
    pub const MAP: &str = "http://lv2plug.in/ns/ext/urid#map";
    /// `urid:unmap`.
    pub const UNMAP: &str = "http://lv2plug.in/ns/ext/urid#unmap";
}

/// Options.
pub mod options {
    /// `opts:options`, the feature.
    pub const OPTIONS: &str = "http://lv2plug.in/ns/ext/options#options";
    /// `opts:interface`, the extension data.
    pub const INTERFACE: &str = "http://lv2plug.in/ns/ext/options#interface";
    /// `opts:supportedOption`.
    pub const SUPPORTED_OPTION: &str = "http://lv2plug.in/ns/ext/options#supportedOption";
}

/// Buffer sizes.
pub mod buf_size {
    /// `bufsz:boundedBlockLength`.
    pub const BOUNDED_BLOCK_LENGTH: &str = "http://lv2plug.in/ns/ext/buf-size#boundedBlockLength";
    /// `bufsz:minBlockLength`.
    pub const MIN_BLOCK_LENGTH: &str = "http://lv2plug.in/ns/ext/buf-size#minBlockLength";
    /// `bufsz:maxBlockLength`.
    pub const MAX_BLOCK_LENGTH: &str = "http://lv2plug.in/ns/ext/buf-size#maxBlockLength";
    /// `bufsz:nominalBlockLength`.
    pub const NOMINAL_BLOCK_LENGTH: &str = "http://lv2plug.in/ns/ext/buf-size#nominalBlockLength";
    /// `bufsz:sequenceSize`.
    pub const SEQUENCE_SIZE: &str = "http://lv2plug.in/ns/ext/buf-size#sequenceSize";
}

/// Parameters.
pub mod param {
    /// `param:sampleRate`.
    pub const SAMPLE_RATE: &str = "http://lv2plug.in/ns/ext/parameters#sampleRate";
}

/// Resize-port.
pub mod resize_port {
    /// `rsz:minimumSize`: the smallest buffer a port needs, in bytes.
    pub const MINIMUM_SIZE: &str = "http://lv2plug.in/ns/ext/resize-port#minimumSize";
}

/// State.
pub mod state {
    /// `state:interface`.
    pub const INTERFACE: &str = "http://lv2plug.in/ns/ext/state#interface";
    /// `state:state`: a plugin's own state in a preset or description, as properties.
    pub const STATE: &str = "http://lv2plug.in/ns/ext/state#state";
    /// `state:StateChanged`: the object a plugin sends when its state changed in a way the
    /// host can't know.
    pub const STATE_CHANGED: &str = "http://lv2plug.in/ns/ext/state#StateChanged";
    /// `state:threadSafeRestore`.
    pub const THREAD_SAFE_RESTORE: &str = "http://lv2plug.in/ns/ext/state#threadSafeRestore";
    /// `state:loadDefaultState`.
    pub const LOAD_DEFAULT_STATE: &str = "http://lv2plug.in/ns/ext/state#loadDefaultState";
}

/// Ardour's MIDNAM extension: the names of a plugin's keys, as a MIDNAM document.
pub mod midnam {
    /// The interface in `extension_data`.
    pub const INTERFACE: &str = "http://ardour.org/lv2/midnam#interface";
    /// The feature a plugin tells the host through that its document changed.
    pub const UPDATE: &str = "http://ardour.org/lv2/midnam#update";
}

/// Presets.
pub mod pset {
    /// `pset:Preset`.
    pub const PRESET: &str = "http://lv2plug.in/ns/ext/presets#Preset";
    /// `pset:value`.
    pub const VALUE: &str = "http://lv2plug.in/ns/ext/presets#value";
    /// The plugin's own state in a preset, as properties.
    pub const STATE: &str = super::state::STATE;
    /// `pset:bank`: the bank a preset is filed under.
    pub const BANK: &str = "http://lv2plug.in/ns/ext/presets#bank";
}

/// Patch messages.
pub mod patch {
    /// `patch:writable`.
    pub const WRITABLE: &str = "http://lv2plug.in/ns/ext/patch#writable";
    /// `patch:readable`.
    pub const READABLE: &str = "http://lv2plug.in/ns/ext/patch#readable";
    /// `patch:Message`.
    pub const MESSAGE: &str = "http://lv2plug.in/ns/ext/patch#Message";
    /// `rdfs:range`, as patch parameters use it.
    pub const RANGE: &str = super::rdfs::RANGE;
}

/// Units.
pub mod units {
    /// `units:unit`.
    pub const UNIT: &str = "http://lv2plug.in/ns/extensions/units#unit";
}

/// Logging.
pub mod log {
    /// `log:log`.
    pub const LOG: &str = "http://lv2plug.in/ns/ext/log#log";
}

/// User interfaces.
pub mod ui {
    /// The namespace.
    pub const NS: &str = "http://lv2plug.in/ns/extensions/ui#";
    /// `ui:ui`.
    pub const UI: &str = "http://lv2plug.in/ns/extensions/ui#ui";
    /// `ui:binary`.
    pub const BINARY: &str = "http://lv2plug.in/ns/extensions/ui#binary";
    /// A UI that opens a window of its own, as a widget the host runs, shows and hides.
    pub const EXTERNAL_WIDGET: &str = "http://kxstudio.sf.net/ns/lv2ext/external-ui#Widget";
    /// The same, under the URI it was first given.
    pub const EXTERNAL: &str = "http://lv2plug.in/ns/extensions/ui#external";
    /// A UI the user isn't to resize.
    pub const NO_USER_RESIZE: &str = "http://lv2plug.in/ns/extensions/ui#noUserResize";
    /// A UI that never resizes itself either.
    pub const FIXED_SIZE: &str = "http://lv2plug.in/ns/extensions/ui#fixedSize";
    /// A GTK 2 UI.
    pub const GTK: &str = "http://lv2plug.in/ns/extensions/ui#GtkUI";
    /// A GTK 3 UI.
    pub const GTK3: &str = "http://lv2plug.in/ns/extensions/ui#Gtk3UI";
    /// A UI embedded in an X11 window.
    pub const X11: &str = "http://lv2plug.in/ns/extensions/ui#X11UI";
    /// A UI embedded in an `NSView`.
    pub const COCOA: &str = "http://lv2plug.in/ns/extensions/ui#CocoaUI";
    /// A UI embedded in an `HWND`.
    pub const WINDOWS: &str = "http://lv2plug.in/ns/extensions/ui#WindowsUI";
    /// `ui:parent`: the window an embedded UI goes in.
    pub const PARENT: &str = "http://lv2plug.in/ns/extensions/ui#parent";
    /// `ui:resize`: the host's feature, and the UI's extension data.
    pub const RESIZE: &str = "http://lv2plug.in/ns/extensions/ui#resize";
    /// `ui:idleInterface`.
    pub const IDLE_INTERFACE: &str = "http://lv2plug.in/ns/extensions/ui#idleInterface";
    /// `ui:touch`: the host hears a control being dragged.
    pub const TOUCH: &str = "http://lv2plug.in/ns/extensions/ui#touch";
    /// `ui:portMap`.
    pub const PORT_MAP: &str = "http://lv2plug.in/ns/extensions/ui#portMap";
    /// `ui:portNotification`: which output port a UI is sent, and how.
    pub const PORT_NOTIFICATION: &str = "http://lv2plug.in/ns/extensions/ui#portNotification";
    /// `ui:plugin`, in a port notification.
    pub const PLUGIN: &str = "http://lv2plug.in/ns/extensions/ui#plugin";
    /// `ui:protocol`, in a port notification.
    pub const PROTOCOL: &str = "http://lv2plug.in/ns/extensions/ui#protocol";
    /// `ui:scaleFactor`: the display's pixels per logical point.
    pub const SCALE_FACTOR: &str = "http://lv2plug.in/ns/extensions/ui#scaleFactor";
    /// `ui:updateRate`: how often the host calls the UI, per second.
    pub const UPDATE_RATE: &str = "http://lv2plug.in/ns/extensions/ui#updateRate";
    /// `ui:windowTitle`.
    pub const WINDOW_TITLE: &str = "http://lv2plug.in/ns/extensions/ui#windowTitle";
    /// `ui:transientWindowId`: the window a UI's own window stays above.
    pub const TRANSIENT_WINDOW_ID: &str = "http://lv2plug.in/ns/extensions/ui#transientWindowId";
}

/// Instance access: a UI is given its plugin instance.
pub mod instance_access {
    /// The feature; its data is the instance's `LV2_Handle`.
    pub const INSTANCE_ACCESS: &str = "http://lv2plug.in/ns/ext/instance-access";
}
