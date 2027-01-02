use std::ffi::c_char;

/// What a plugin is, for a host's scanner: read before any instance exists. Strings a
/// plugin doesn't set are empty.
#[derive(Debug, Clone, Copy)]
pub struct PluginDescriptor {
    /// The reverse-domain ID (`com.vendor.plugin`): CLAP's plugin ID, and what saved
    /// state is tagged with. Never change it after release.
    pub id: &'static str,
    /// The name hosts list the plugin under.
    pub name: &'static str,
    /// Who makes it, as hosts show it and group plugins by.
    pub vendor: &'static str,
    /// The vendor's or product's web page (CLAP `url`, the VST3 factory's URL).
    pub url: &'static str,
    /// Where the manual is (CLAP `manual_url`).
    pub manual_url: &'static str,
    /// Where users get support. A `mailto:` URL also gives the contact address CLAP and
    /// VST3 ask for.
    pub support_url: &'static str,
    /// The version as text (`1.2.3`), shown by hosts and passed to each format as it is.
    pub version: &'static str,
    /// A sentence on what the plugin does (CLAP `description`).
    pub description: &'static str,
    /// What the plugin does, for hosts that sort plugins into categories.
    pub features: &'static [PluginFeature],
    /// The AU v2 identity; `None` when the plugin isn't built as one.
    pub auv2: Option<Auv2Descriptor>,
    /// The VST3 identity; `None` when the plugin isn't built as one.
    pub vst3: Option<Vst3Descriptor>,
    /// The LV2 identity; `None` when the plugin isn't built as one.
    pub lv2: Option<Lv2Descriptor>,
    /// The AAX identity; `None` when the plugin isn't built as one.
    pub aax: Option<AaxDescriptor>,
}

/// A category a host may file the plugin under. The names are CLAP's plugin features;
/// each backend maps them to its format's categories.
#[derive(Debug, Clone, Copy)]
pub enum PluginFeature {
    /// CLAP `audio-effect`, a main type: audio in, audio out.
    AudioEffect,
    /// CLAP `analyzer`, a main type: measures or displays the signal without changing it.
    Analyzer,
    /// CLAP `ambisonic`: the ports carry ambisonic components.
    Ambisonic,
    /// CLAP `chorus`.
    Chorus,
    /// CLAP `compressor`.
    Compressor,
    /// CLAP `de-esser`.
    DeEsser,
    /// CLAP `delay`.
    Delay,
    /// CLAP `instrument`, a main type: notes in, audio out.
    Instrument,
    /// CLAP `note-effect`, a main type: notes in, notes out (an arpeggiator).
    NoteEffect,
    /// CLAP `note-detector`, a main type: audio in, notes out (a pitch tracker).
    NoteDetector,
    /// CLAP `drum`: a single drum sound.
    Drum,
    /// CLAP `drum-machine`: a kit of drum sounds.
    DrumMachine,
    /// CLAP `equalizer`.
    Equalizer,
    /// CLAP `expander`.
    Expander,
    /// CLAP `filter`.
    Filter,
    /// CLAP `flanger`.
    Flanger,
    /// CLAP `frequency-shifter`: shifts every frequency by the same number of Hz.
    FrequencyShifter,
    /// CLAP `gate`.
    Gate,
    /// CLAP `glitch`.
    Glitch,
    /// CLAP `granular`.
    Granular,
    /// CLAP `distortion`.
    Distortion,
    /// CLAP `limiter`.
    Limiter,
    /// CLAP `mastering`: meant for the master bus.
    Mastering,
    /// CLAP `mixing`: meant for tracks and buses in a mix.
    Mixing,
    /// CLAP `mono`: the plugin runs on mono ports.
    Mono,
    /// CLAP `multi-effects`: several effects in one plugin.
    MultiEffects,
    /// CLAP `phaser`.
    Phaser,
    /// CLAP `phase-vocoder`.
    PhaseVocoder,
    /// CLAP `pitch-correction`: tunes a performance to pitch.
    PitchCorrection,
    /// CLAP `pitch-shifter`: shifts by a musical interval.
    PitchShifter,
    /// CLAP `restoration`: noise, click or hum removal.
    Restoration,
    /// CLAP `reverb`.
    Reverb,
    /// CLAP `sampler`.
    Sampler,
    /// CLAP `stereo`: the plugin runs on stereo ports.
    Stereo,
    /// CLAP `surround`: the plugin runs on surround ports.
    Surround,
    /// CLAP `synthesizer`.
    Synthesizer,
    /// CLAP `transient-shaper`.
    TransientShaper,
    /// CLAP `tremolo`.
    Tremolo,
    /// CLAP `utility`: gain, routing, test tones and the like.
    Utility,
}

/// An Audio Unit's component identity. The three four-character codes together are what
/// hosts save in sessions: never change them after release.
#[derive(Debug, Clone, Copy)]
pub struct Auv2Descriptor {
    /// The vendor's registered four-character code.
    pub manufacturer_code: [u8; 4],
    /// The vendor's name as hosts show it.
    pub manufacturer_name: &'static str,
    /// The component type: `aufx`, `aumu`, `aumf` or `aumi`.
    pub plugin_type: [u8; 4],
    /// The plugin's own four-character code, unique within the manufacturer.
    pub plugin_subtype: [u8; 4],
}

/// An LV2 plugin's identity.
#[derive(Debug, Clone, Copy)]
pub struct Lv2Descriptor {
    /// The plugin's URI (plugin.toml `[ids] lv2_uri`, or the one derived from its ID), which
    /// hosts save sessions and presets under: never change it after release.
    pub uri: &'static str,
    /// The main-bus configurations made LV2 plugins of their own, the main one (the plain
    /// URI) first. LV2 ports are fixed, so each layout is a plugin. Empty: the main one.
    pub variants: &'static [Lv2Variant],
    /// The plugin names keys (plugin.toml `[[note_name]]`, `[[keyswitch]]`): it offers
    /// the MIDNAM interface hosts read key names through.
    pub midnam: bool,
    /// Each parameter's control input: the parameter's ID and the port's symbol, which
    /// presets name ports by.
    pub ports: &'static [(u32, &'static str)],
}

/// A main-bus configuration made an LV2 plugin of its own.
#[derive(Debug, Clone, Copy)]
pub struct Lv2Variant {
    /// The fragment its URI adds (`mono` for `…#mono`); empty for the plain URI.
    pub suffix: &'static str,
    /// What hosts show after the plugin's name (`Mono`); empty for the plain URI.
    pub label: &'static str,
    /// The configuration its instances are made with; `None` without audio (a note
    /// effect).
    pub config: Option<crate::layout::IoConfig>,
}

/// A VST3 plugin's classes.
#[derive(Debug, Clone, Copy)]
pub struct Vst3Descriptor {
    /// VST3 PClassInfo2 subCategories string, such as `Fx|Tools`.
    pub subcategories: &'static str,
    /// Stable VST3 class ID. Changing this after release breaks host project recall.
    /// The UUID with its first three fields byte-swapped (the order clap-wrapper hands the
    /// SDK on Windows), as are the other class IDs here.
    pub component_id: [u8; 16],
    /// The native VST3 build's controller class (`nova_manifest::vst3::CONTROLLER_SUFFIX`).
    pub controller_id: [u8; 16],
    /// The bundle's `IPluginCompatibility` class when this is its first plugin, named as
    /// clap-wrapper names it (`nova_manifest::vst3::COMPATIBILITY_SUFFIX`).
    pub compatibility_id: [u8; 16],
    /// Class IDs of plugins this one replaces, 32 uppercase hex digits
    /// each (as the VST3 validator prints them): hosts load this plugin in their place.
    pub replaces: &'static [&'static str],
}

/// An AAX plugin's identity and the metadata Pro Tools reads before creating an instance.
#[derive(Debug, Clone, Copy)]
pub struct AaxDescriptor {
    /// The package (bundle) name Pro Tools shows.
    pub package_name: &'static str,
    /// AAX package version encoded as 0xMMmmppbb.
    pub package_version: u32,
    /// `AAX_ePlugInCategory` bits.
    pub categories: u32,
    /// Avid-facing FourCC identity. Changing these IDs after release breaks recall.
    pub manufacturer_id: u32,
    /// The product's FourCC; see `manufacturer_id`.
    pub product_id: u32,
    /// How many stem configs (effect types) the plugin has. The AAX backends (Nova's own
    /// and clap-wrapper's) ask for stem metadata before creating any instance, so these
    /// callbacks must not depend on an instance's state.
    pub get_num_stem_configs: unsafe extern "C" fn() -> u32,
    /// Stem config `index`, or null past the end.
    pub get_stem_config: unsafe extern "C" fn(index: u32) -> *const AaxStemConfig,
    /// For stem config `stem_index`, the AAX channel each CLAP channel of the main input
    /// (`is_input`) or output port reads or writes, one byte per channel; null when the
    /// orders agree (clap-wrapper's `clap.plugin-aax-stem-channel-maps/1`).
    pub get_stem_channel_map: unsafe extern "C" fn(stem_index: u32, is_input: bool) -> *const u8,
    /// The CLAP input port an AAX side-chain input feeds, or `None` for no side-chain.
    pub sidechain_port: Option<u32>,
    /// Read-only parameters Pro Tools draws as meters.
    pub meters: &'static [AaxMeterConfig],
    /// AAX aux output stems (mono or stereo), fed by the non-main output ports in order.
    pub aux_outputs: &'static [AaxAuxOutput],
    /// Register for AudioSuite too.
    pub audiosuite: bool,
    /// A page table file (NUL-terminated) in the bundle's Resources folder.
    pub page_table_file: Option<&'static std::ffi::CStr>,
    /// The plugin takes or sends MIDI: the wrapper describes AAX MIDI nodes only for what
    /// the factory extension names (it never probes the plugin).
    pub midi_input: bool,
    /// See `midi_input`.
    pub midi_output: bool,
    /// Pro Tools keeps processing the plugin while its input is silent (AAX
    /// `Constraint_AlwaysProcess`), for a tail dynamic processing would cut off.
    pub always_process: bool,
    /// The latency, in samples, hosts are told of when they scan the plugin
    /// (`LatencyContribution`); the plugin's own reports still apply.
    pub latency: u32,
}

/// Mirrors `clap_plugin_aax_stem_config_t` (clapwrapper/aax.h).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct AaxStemConfig {
    /// The config's name, NUL-terminated.
    pub name: *const c_char,
    /// An `AAX_eStemFormat_*` value (`nova_manifest::aax`), `AAX_eStemFormat_None` for an
    /// instrument's input.
    pub format_in: u32,
    /// As `format_in`, for the output.
    pub format_out: u32,
    /// The AAX plugin ID (FourCC) of this stem config's effect type.
    pub plugin_id: u32,
}

// SAFETY: generated stem configs point at immutable, NUL-terminated static strings.
// clap-wrapper reads them during factory-time metadata collection and plugin
// initialisation only.
unsafe impl Sync for AaxStemConfig {}
// SAFETY: as for `Sync`: only pointers to immutable statics.
unsafe impl Send for AaxStemConfig {}

/// One stem config's channel maps (input, output) for
/// [`AaxDescriptor::get_stem_channel_map`]: static byte arrays, or null where the orders
/// agree.
#[derive(Debug, Clone, Copy)]
pub struct AaxChannelMaps(pub *const u8, pub *const u8);

// SAFETY: generated channel maps point at immutable static arrays.
unsafe impl Sync for AaxChannelMaps {}
// SAFETY: as for `Sync`: only pointers to immutable statics.
unsafe impl Send for AaxChannelMaps {}

/// Mirrors `clap_plugin_aax_meter_t` (clapwrapper/aax.h): one AAX meter.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct AaxMeterConfig {
    /// The read-only parameter's CLAP ID.
    pub param_id: u32,
    /// A `clap_plugin_aax_meter_type` (`nova_manifest::aax::METER_KINDS`).
    pub meter_type: u32,
    /// The meter's name, NUL-terminated.
    pub name: *const c_char,
}

// SAFETY: generated meter configs point at immutable, NUL-terminated static strings.
unsafe impl Sync for AaxMeterConfig {}
// SAFETY: as for `Sync`: only pointers to immutable statics.
unsafe impl Send for AaxMeterConfig {}

/// Mirrors `clap_plugin_aax_aux_output_t` (clapwrapper/aax.h): an AAX aux
/// output stem for one of the plugin's extra output buses.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct AaxAuxOutput {
    /// The stem's name, NUL-terminated.
    pub name: *const c_char,
    /// `AAX_eStemFormat_Mono` or `AAX_eStemFormat_Stereo`: Pro Tools has no wider aux outputs.
    pub format: u32,
}

// SAFETY: generated aux outputs point at immutable static strings.
unsafe impl Sync for AaxAuxOutput {}
// SAFETY: as for `Sync`: only pointers to immutable statics.
unsafe impl Send for AaxAuxOutput {}
