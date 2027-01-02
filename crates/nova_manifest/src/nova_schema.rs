//! `plugin.toml`: the single manifest for a Nova plugin.
//!
//! It carries identity (vendor, bundle IDs, AU codes, VST3 and AAX IDs), parameters,
//! signals, groups, state version and UI options.
//! [`NovaManifest::to_plugin_manifest`] converts it to [`PluginManifest`] for descriptor
//! generation and wrapper builds.
//!
//! ```toml
//! schema = 1
//!
//! [plugin]
//! id = "com.you.delay"
//! name = "Space Delay"
//! vendor = "You"
//! kind = "effect"            # "instrument" or "note-effect" (MIDI effect)
//! formats = ["clap", "vst3", "au", "aax"]
//!
//! [ids]
//! au_manufacturer = "YouC"
//! au_subtype = "SpDl"
//! vst3_component = "1f6c4e1e-0000-4000-8000-000000000001"
//!
//! [[param]]
//! key = "cutoff"
//! range = [20.0, 20000.0]
//! unit = "Hz"
//! default = 2000.0
//!
//! [[signal]]
//! key = "output.spectrum"
//! kind = "fft"
//! bins = 512
//!
//! [[bus]]                    # extra audio buses after the main one
//! key = "sidechain"
//! name = "Sidechain"
//! direction = "input"        # or "output" (multi-out instruments)
//! channels = 2               # 1 to 64 (above 2: discrete channels), or instead:
//! layout = "5.1"             # any layout from [audio] layouts below
//! default_active = false     # VST3 shows the bus switched off until the user enables it
//!
//! [audio]                    # main bus layouts the host may pick; the first is the default
//! layouts = ["stereo", "mono"]   # also lcr, lcrs, quad, 5.0, 5.1, 6.0, 6.1, 7.0, 7.1,
//!                                # 5.1.2, 7.0.2, 7.1.2, 5.1.4, 7.0.4, 7.1.4, 7.1.6,
//!                                # ambisonic-1 .. ambisonic-7, discrete-1 .. discrete-64
//! bus_configs = [                # optional: extra-bus sets a CLAP host may pick from
//!   { name = "Main + Dry", outputs = 1 },   # first is the default; omitted = every bus
//!   { name = "Main only", outputs = 0 },
//! ]
//!
//! [midi]                     # defaults: instruments and note effects take notes in;
//! input = true               # note effects also send notes out
//! output = false
//! channels = 16              # MIDI channels whose CCs VST3 hosts may map (default 1)
//! learn = true               # users may teach controllers to parameters (default false)
//!
//! [[keyswitch]]              # an articulation a key selects (VST3 expression maps)
//! name = "Staccato"
//! key = 24                   # key_max = 26 for a range of keys
//!
//! [[midi_map]]               # a controller that moves a parameter
//! param = "cutoff"
//! controller = "cc74"        # or "pitch-bend", "channel-pressure"
//! channel = 0                # every channel when absent
//! ```

use std::collections::HashSet;
use std::path::Path;

use serde::Deserialize;

pub use audio::{AudioSection, BusConfigDecl, BusDecl, BusDirection, IoConfigDecl, IoConfigSpec};
pub use remote_pages::{
    PAGE_SIZE, PresetsSection, RemoteControlDecl, RemoteControlTable, RemotePageDecl,
    ResolvedControl, ResolvedPage,
};
pub use ui::{DEFAULT_UI_MAX_SIZE, UiKeyboard, UiLayout, UiOption, UiSection};

use crate::{
    AaxStemConfig, FormatDistribution, ManifestPackageInfo, PluginFormat, PluginFormatDefinition,
    PluginManifest, PluginProduct, Result, invalid,
};

/// The manifest's file name, looked for next to the plugin crate's `Cargo.toml`.
pub const NOVA_MANIFEST_FILE: &str = "plugin.toml";
/// The only top-level `schema` value accepted; a file with any other fails to parse.
pub const NOVA_SCHEMA_VERSION: u32 = 1;
/// Key of the bypass parameter every plugin gets automatically, after the declared ones. A
/// `[[param]]` using it is an error.
pub const BYPASS_KEY: &str = "bypass";

/// plugin.toml `[plugin] kind`. It decides the AU type, the implied CLAP features, the default
/// VST3 subcategories and AAX category, and which main audio and note ports exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PluginKind {
    /// `"effect"`: audio in, audio out. No note ports unless `[midi]` turns them on; AU `aufx`,
    /// or `aumf` with a note input.
    Effect,
    /// `"instrument"`: notes in, audio out, no main audio input. The note input can't be turned
    /// off. AU `aumu`.
    Instrument,
    /// A MIDI effect: notes in, notes out, no audio (arpeggiators, chord generators).
    /// AU `aumi`; VST3 and CLAP list it as an effect with a note port.
    NoteEffect,
}

impl PluginKind {
    /// The plugin.toml spelling: `"effect"`, `"instrument"` or `"note-effect"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Effect => "effect",
            Self::Instrument => "instrument",
            Self::NoteEffect => "note-effect",
        }
    }
}

/// Note and MIDI ports. Unset fields default from the plugin kind.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MidiSection {
    /// `input`: whether the plugin has a note input. `None`: on for instruments and note
    /// effects, off for effects. Instruments and note effects can't turn it off.
    pub input: Option<bool>,
    /// `output`: whether the plugin has a note output (`Block::send_note`). `None`: on for note
    /// effects only, which can't turn it off.
    pub output: Option<bool>,
    /// Most voices the instrument can play: reported through CLAP voice-info, which hosts
    /// use for per-voice (polyphonic) modulation. 0 or unset: not reported.
    #[serde(default)]
    pub voices: u32,
    /// The plugin plays MPE: per-note pitch bend, pressure and CC 74 on member channels.
    /// Tells hosts (Logic's AU `SupportsMPE`, CLAP's MIDI-MPE dialect) to send it.
    #[serde(default)]
    pub mpe: bool,
    /// The MIDI channels (1 to 16) whose controllers a VST3 host may map to parameters
    /// (`IMidiMapping` proxies, one set per channel). Default 1; 16 suits multitimbral
    /// instruments and channel-routing MIDI tools.
    /// Channel 1's proxy IDs don't move when more channels are added.
    pub channels: Option<u8>,
    /// Users may teach the plugin which MIDI controller moves a parameter: the host's
    /// learn (VST3 `IMidiLearn`), an editor's (`client.midiLearn`) or a context-menu item
    /// for each parameter. Learned controllers are saved with the session.
    #[serde(default)]
    pub learn: bool,
}

/// The most characters a `[[param]] short_name` may have.
pub const PARAM_SHORT_NAME_MAX: usize = 31;

/// The most characters a `[[keyswitch]] short_name` may have.
pub const KEYSWITCH_SHORT_NAME_MAX: usize = 8;

/// An articulation the instrument switches to when a key (or a key in a range) is played,
/// for hosts' expression maps (`[[keyswitch]]`, VST3 `IKeyswitchController`) and, as
/// note names, CLAP hosts' piano rolls.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyswitchDecl {
    /// `name`: the articulation's name in the host's expression map (`"Staccato"`). Not empty.
    pub name: String,
    /// 1 to [`KEYSWITCH_SHORT_NAME_MAX`] characters for narrow displays; the name's start
    /// when absent.
    #[serde(default)]
    pub short_name: Option<String>,
    /// The key, 0..=127.
    pub key: u8,
    /// The range's last key when a range of keys selects it (a key-range switch).
    #[serde(default)]
    pub key_max: Option<u8>,
}

/// A MIDI controller that moves a parameter (`[[midi_map]]`). Inside the plugin for CLAP
/// and AU hosts' MIDI; VST3 hosts are told the mapping (`IMidiMapping`) and send the
/// parameter instead.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MidiMapDecl {
    /// The parameter's key.
    pub param: String,
    /// `"cc0"` .. `"cc127"`, `"pitch-bend"` or `"channel-pressure"`.
    pub controller: String,
    /// 0..=15; every channel when absent.
    #[serde(default)]
    pub channel: Option<u8>,
}

/// A controller a `[[midi_map]]` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MidiControllerDecl {
    /// `"cc0"` .. `"cc127"`: a control change, by controller number (0..=127).
    Cc(u8),
    /// `"pitch-bend"`: the channel's pitch wheel.
    PitchBend,
    /// `"channel-pressure"`: channel (mono) aftertouch.
    ChannelPressure,
}

impl MidiControllerDecl {
    /// Reads a `[[midi_map]] controller` value. `None` for anything but `cc0` .. `cc127`,
    /// `pitch-bend` or `channel-pressure`.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "pitch-bend" => Some(Self::PitchBend),
            "channel-pressure" => Some(Self::ChannelPressure),
            cc => cc
                .strip_prefix("cc")
                .and_then(|number| number.parse::<u8>().ok())
                .filter(|number| *number < 128)
                .map(Self::Cc),
        }
    }
}

/// A name the host shows for one key, e.g. a drum map entry (CLAP note-name).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoteNameDecl {
    /// MIDI key, 0..=127.
    pub key: u8,
    /// `name`: what hosts show for the key (`"Kick"`). Not empty.
    pub name: String,
    /// MIDI channel 0..=15; every channel when absent.
    #[serde(default)]
    pub channel: Option<u8>,
}

/// Most extra buses of each direction a plugin may declare: CLAP audio-ports-activation
/// state is a 64-bit mask per direction that includes the main port.
pub const MAX_AUX_BUSES: usize = 63;

/// A single plugin's `plugin.toml`, parsed and validated ([`NovaManifest::parse`]). Its fields
/// are the file's sections as written: defaults that depend on other fields are applied by the
/// accessors and by [`NovaManifest::resolved_params`], not stored.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NovaManifest {
    /// `schema`: always [`NOVA_SCHEMA_VERSION`].
    pub schema: u32,
    /// `[plugin]`: identity, kind and formats. The one required section.
    pub plugin: PluginSection,
    /// `[ids]`: the IDs each format registers the plugin under.
    #[serde(default)]
    pub ids: IdsSection,
    /// `[state]`: the saved-state version (1 when the section is absent).
    #[serde(default)]
    pub state: StateSection,
    /// `[ui]`: the editor's stack, window size and network access.
    #[serde(default)]
    pub ui: UiSection,
    /// `[[group]]`: the parameter groups hosts show as folders.
    #[serde(default, rename = "group")]
    pub groups: Vec<GroupDecl>,
    /// `[[param]]`, in the order hosts list them, with `count` arrays already expanded. The
    /// automatic bypass isn't among them; [`NovaManifest::resolved_params`] adds it.
    #[serde(default, rename = "param")]
    pub params: Vec<ParamDecl>,
    /// `[[signal]]`: data the audio thread computes for the editor (meters, scopes, spectra).
    #[serde(default, rename = "signal")]
    pub signals: Vec<SignalDecl>,
    /// `[[bus]]`: audio buses besides the main input and output, in declaration order. Empty
    /// for note effects.
    #[serde(default, rename = "bus")]
    pub buses: Vec<BusDecl>,
    /// `[midi]`: note ports, MPE, MIDI learn and the channels VST3 hosts may map.
    #[serde(default)]
    pub midi: MidiSection,
    /// `[audio]`: the main-bus layouts the host may pick, `["stereo", "mono"]` when absent.
    #[serde(default)]
    pub audio: AudioSection,
    /// How `nova build` makes each format.
    #[serde(default)]
    pub build: BuildSection,
    /// Pages of eight controls for hardware controllers, macros and NKS.
    #[serde(default, rename = "remote_page")]
    pub remote_pages: Vec<RemotePageDecl>,
    /// Factory preset defaults and tag vocabulary.
    #[serde(default)]
    pub presets: PresetsSection,
    /// Key names (CLAP note-name), e.g. a drum map.
    #[serde(default, rename = "note_name")]
    pub note_names: Vec<NoteNameDecl>,
    /// MIDI controllers mapped to parameters.
    #[serde(default, rename = "midi_map")]
    pub midi_maps: Vec<MidiMapDecl>,
    /// Articulation key switches.
    #[serde(default, rename = "keyswitch")]
    pub keyswitches: Vec<KeyswitchDecl>,
    /// `[resources]`: the folders of files the plugin ships besides its code.
    #[serde(default)]
    pub resources: crate::ResourcesSection,
    /// `count` declarations, filled when the params are expanded.
    #[serde(skip)]
    pub param_arrays: Vec<ParamArray>,
    /// Filled from Cargo.toml, not plugin.toml.
    #[serde(skip)]
    pub package: ManifestPackageInfo,
}

/// `[build]`: how `nova build` makes each format.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildSection {
    /// The backend of each format: `backends = { vst3 = "wrapper", au = "wrapper",
    /// standalone = "wrapper", aax = "native" }`. VST3, AU and standalone default to
    /// `"native"`, AAX to `"wrapper"`; `auv3` is always `"native"`.
    #[serde(default)]
    pub backends: crate::Backends,
    /// The C runtime Windows builds link: `"static"` (the default) or `"dll"`.
    #[serde(default)]
    pub windows_runtime: crate::WindowsRuntime,
    /// The oldest macOS the plugin runs on (`"12.0"`), 11 or later.
    #[serde(default)]
    pub macos_minimum: Option<String>,
    /// A plist next to plugin.toml whose keys go into every macOS bundle's `Info.plist`.
    #[serde(default)]
    pub macos_info_plist: Option<String>,
    /// Entitlements added to the standalone app's signature on macOS.
    #[serde(default)]
    pub macos_entitlements: Vec<String>,
    /// The LV2 bundle's and binary's file name without extension. Absent: the plugin's
    /// name as a slug (`Nova Gain` → `nova-gain`).
    #[serde(default)]
    pub lv2_bundle: Option<String>,
}

/// plugin.toml `[plugin]`: what the plugin is and how hosts list it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginSection {
    /// `id`: reverse-DNS (`com.you.delay`), ASCII letters, digits and `-` in dot-separated
    /// parts. It is the CLAP ID and the macOS bundle identifier, so it never changes after
    /// release.
    pub id: String,
    /// `name`: shown in hosts, and the file name of the built bundles (`<name>.clap`), so it
    /// must be a file name on every platform ([`crate::file_name::check_file_name`]).
    pub name: String,
    /// `vendor`: shown in hosts, and the name of the user preset folder. Non-empty, no control
    /// characters.
    pub vendor: String,
    /// `kind`: `"effect"`, `"instrument"` or `"note-effect"`.
    pub kind: PluginKind,
    /// `formats`: the formats `nova build` makes. Default `["clap", "vst3", "au", "lv2"]`;
    /// `"aax"` also needs the AAX `[ids]`.
    #[serde(default = "default_formats")]
    pub formats: Vec<PluginFormat>,
    /// `description`: one line for host descriptors and bundle metadata. Empty: the name is
    /// used.
    #[serde(default)]
    pub description: String,
    /// `url`: the vendor's homepage. Empty: descriptors carry no URL.
    #[serde(default)]
    pub url: String,
    /// `manual_url`: where the manual is. `None`: `url`.
    #[serde(default)]
    pub manual_url: Option<String>,
    /// `support_url`: where users get help. `None`: `url`.
    #[serde(default)]
    pub support_url: Option<String>,
    /// `copyright`: the bundles' copyright line. `None`: `"Copyright <vendor>"`.
    #[serde(default)]
    pub copyright: Option<String>,
    /// Extra CLAP features beyond the ones implied by `kind`.
    #[serde(default)]
    pub clap_features: Vec<String>,
    /// VST3 subcategories; defaults from `kind`.
    #[serde(default)]
    pub vst3_subcategories: Option<String>,
    /// `aax_categories`: Pro Tools' plugin categories (`eq`, `dynamics`, `reverb`, ...;
    /// [`crate::aax_category_bits`]). `None`: `["software-generator"]` for instruments, else
    /// `["effect"]`.
    #[serde(default)]
    pub aax_categories: Option<Vec<String>>,
    /// Register the AAX plugin for AudioSuite (offline rendering in Pro Tools) as well.
    /// Default true.
    #[serde(default)]
    pub aax_audiosuite: Option<bool>,
    /// An AAX page table (control-surface layout): an XML file next to plugin.toml,
    /// copied into the AAX bundle's Resources folder.
    #[serde(default)]
    pub aax_page_table: Option<String>,
    /// Keep Pro Tools processing the plugin's track while its input is silent (AAX
    /// `Constraint_AlwaysProcess`), so a reverb or delay tail isn't cut off. Costs CPU for
    /// the whole chain. Default: on for effects in the `reverb` or `delay` category or with
    /// that CLAP feature, off otherwise.
    #[serde(default)]
    pub aax_always_process: Option<bool>,
    /// The latency, in samples, the plugin reports when created, which AAX hosts are told
    /// when they scan it (`LatencyContribution`). The plugin's own reports still apply.
    #[serde(default)]
    pub aax_latency: Option<u32>,
    /// A picture of the editor for hosts' plugin browsers (Cubase and Nuendo's plug-in
    /// manager): a PNG next to plugin.toml, at the editor's size. A file of the same name
    /// with `@2x` before `.png`, at twice the size, is used for Retina screens when present.
    #[serde(default)]
    pub vst3_snapshot: Option<String>,
    /// `icon`: the standalone app's icon, a square PNG next to plugin.toml (256 px or more).
    #[serde(default)]
    pub icon: Option<String>,
    /// Formats built for development only (not installed by release bundles).
    #[serde(default)]
    pub development_only: Vec<PluginFormat>,
    /// Whether the development standalone app opens the audio input. Defaults to true for
    /// effects; set false so smoke tests never trigger a microphone permission prompt.
    #[serde(default)]
    pub standalone_audio_input: Option<bool>,
    /// `ship_standalone`: `nova bundle` ships each plugin's standalone app with the plugins,
    /// signed and in the installer. Default false.
    #[serde(default)]
    pub ship_standalone: bool,
}

fn default_formats() -> Vec<PluginFormat> {
    vec![
        PluginFormat::Clap,
        PluginFormat::Vst3,
        PluginFormat::Au,
        PluginFormat::Lv2,
    ]
}

/// plugin.toml `[ids]`: format-specific IDs. Changing any of them after release makes hosts
/// treat the plugin as a different one and breaks saved sessions.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdsSection {
    /// `au_manufacturer`: exactly 4 printable ASCII characters without `/`. Always required;
    /// the `Option` lets validation name the missing key.
    pub au_manufacturer: Option<String>,
    /// `au_subtype`: exactly 4 printable ASCII characters without `/`, unique among the
    /// vendor's plugins. Always required.
    pub au_subtype: Option<String>,
    /// `vst3_component`: a UUID, the VST3 class ID of the plugin (`nova new` generates one).
    /// Always required.
    pub vst3_component: Option<String>,
    /// VST3 class IDs of plugins this one replaces (a shipped plugin ported to Nova):
    /// hosts load this one in their place. The IDs as the VST3 validator prints them
    /// (32 hex digits; dashes allowed).
    #[serde(default)]
    pub vst3_replaces: Vec<String>,
    /// `aax_manufacturer`: 4 printable ASCII characters without `/`. Required when `formats`
    /// lists `aax`.
    pub aax_manufacturer: Option<String>,
    /// `aax_product`: 4 printable ASCII characters without `/`. Required when `formats` lists
    /// `aax`.
    pub aax_product: Option<String>,
    /// AAX plugin IDs per stem layout: `{ mono = "SpDM", stereo = "SpDS" }`.
    #[serde(default)]
    pub aax_plugin_ids: std::collections::BTreeMap<String, String>,
    /// `lv2_uri`: the LV2 plugin URI, an absolute URI without a fragment. Absent: derived
    /// from `[plugin] id` (`crate::lv2::derived_uri`), which builds warn about.
    pub lv2_uri: Option<String>,
}

/// plugin.toml `[state]`: versioning of what hosts save.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateSection {
    /// Bump when saved state changes meaning; add a migration from the previous version.
    #[serde(default = "one")]
    pub version: u32,
}

impl Default for StateSection {
    fn default() -> Self {
        Self { version: 1 }
    }
}

fn default_true() -> bool {
    true
}

fn one() -> u32 {
    1
}

/// One `[[group]]`: a folder hosts sort parameters into.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupDecl {
    /// `key`: what `[[param]] group` and another group's `parent` refer to. Unique among the
    /// groups.
    pub key: String,
    /// `name`: shown in hosts. A nested group's path joins the names with `/`, so a name
    /// holds none itself.
    pub name: String,
    /// The group this one sits in (nested groups: "Oscillator/Filter" in hosts).
    #[serde(default)]
    pub parent: Option<String>,
}

/// plugin.toml `[[param]] kind`: the parameter's value type. Default `"float"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ParamKindDecl {
    /// `"float"`: continuous over `range`; the only kind that takes a taper, `step`, `snap` or
    /// `curve`.
    #[default]
    Float,
    /// `"int"`: whole numbers over a whole-number `range`, in steps of 1.
    Int,
    /// `"bool"`: 0 (off) or 1 (on); takes no `range`.
    Bool,
    /// `"choice"`: an index into `choices`, 0 to one less than their number; takes no `range`.
    /// Codegen makes an enum of the choices.
    Choice,
}

impl ParamKindDecl {
    /// The plugin.toml spelling: `"float"`, `"int"`, `"bool"` or `"choice"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Float => "float",
            Self::Int => "int",
            Self::Bool => "bool",
            Self::Choice => "choice",
        }
    }
}

/// plugin.toml `[[param]] taper`: how a float parameter's travel maps onto its range. Other
/// kinds are always linear.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum TaperDecl {
    /// `"linear"`, the default: equal travel for equal differences.
    #[default]
    Linear,
    /// `"log"`: equal travel for equal ratios (frequencies, times). Needs `min > 0`.
    Log,
    /// `"power"`: shaped by `skew`, above 1 giving more resolution at the low end. Also what
    /// `center` resolves to.
    Power,
    /// Bipolar: `skew` applied outward from the centre of the range, the same both ways
    /// (pan, detune, ± gain).
    Symmetric,
    /// Piecewise linear through the param's `curve` points (set by `curve`, not usually
    /// written out).
    Curve,
}

/// One `[[param]]` table as written. [`ResolvedParam`] is the same parameter with defaults
/// applied and its numbers checked.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParamDecl {
    /// Permanent string key. Never rename after release; the registry enforces it.
    pub key: String,
    /// `name`: shown in hosts. `None`: the key in title case (`cutoff_hz` becomes `Cutoff Hz`).
    /// In a `count` array `{n}` stands for the index.
    #[serde(default)]
    pub name: Option<String>,
    /// `kind`: `"float"` (the default), `"int"`, `"bool"` or `"choice"`.
    #[serde(default)]
    pub kind: ParamKindDecl,
    /// `range = [min, max]`: finite, `min < max`, whole numbers for int. Required for float and
    /// int unless `curve` gives the ends; unused for bool (0..1) and choice (the indices).
    #[serde(default)]
    pub range: Option<[f64; 2]>,
    /// `default`: a plain value inside the range, whole for int, bool and choice (the index).
    /// `None`: the minimum, or the first `snap` value.
    #[serde(default)]
    pub default: Option<f64>,
    /// `unit`: shown after the value (`"Hz"`, `"dB"`, `"ms"`, `"%"`). Empty: none.
    #[serde(default)]
    pub unit: String,
    /// `taper`: float only. Default `"linear"`; left out when `center` or `curve` sets it.
    #[serde(default)]
    pub taper: TaperDecl,
    /// `skew`: for `power` and `symmetric` tapers, finite and above 0. Above 1 gives more
    /// resolution at the low end (or near the centre). `None`: 1.0.
    #[serde(default)]
    pub skew: Option<f64>,
    /// The value at the middle of the control's travel: a power taper with the skew that
    /// puts it there. Instead of `taper` and `skew`.
    #[serde(default)]
    pub center: Option<f64>,
    /// Snap float values to multiples of this from the minimum: 0.5 dB steps, whole
    /// percent.
    #[serde(default)]
    pub step: Option<f64>,
    /// Snap float values to the nearest of these legal values: note divisions, standard
    /// ratios. Ascending, inside the range, with the default among them.
    #[serde(default)]
    pub snap: Vec<f64>,
    /// `[position, value]` points the control's travel maps through, piecewise linear:
    /// from `[0, min]` to `[1, max]`, both ascending. Instead of `taper`, `skew` and
    /// `center`; `range` may be left out.
    #[serde(default)]
    pub curve: Option<Vec<[f64; 2]>>,
    /// The plugin formats and parses this parameter's text itself (`Dsp::format_param`
    /// and `Dsp::parse_param`), for hosts and the editor.
    #[serde(default)]
    pub custom_text: bool,
    /// The host-facing parameter ID, instead of the hash of `key`: for a plugin ported to
    /// Nova whose sessions already hold automation for its old IDs (VST3, AU and CLAP
    /// all use it). At most 0x7fffffff (VST3 hides higher IDs).
    #[serde(default)]
    pub host_id: Option<u32>,
    /// `precision`: decimal places in the value's text. `None`: 2.
    #[serde(default)]
    pub precision: Option<u8>,
    /// `choices`: the choice names in index order. At least two for `kind = "choice"`; an error
    /// on any other kind.
    #[serde(default)]
    pub choices: Vec<String>,
    /// `group`: the key of the `[[group]]` the parameter sits in. Empty: none.
    #[serde(default)]
    pub group: String,
    /// `automatable`: default true. `false` keeps it out of host automation and off remote
    /// pages; it is still saved.
    #[serde(default = "default_true")]
    pub automatable: bool,
    /// `hidden`: left out of host parameter lists and off remote pages; still saved and
    /// settable from the editor. Default false.
    #[serde(default)]
    pub hidden: bool,
    /// Per-note (polyphonic) modulation: the host can modulate it per voice, delivered as
    /// `EventKind::ParamMod`. CLAP only, so it's marked non-portable.
    #[serde(default)]
    pub polyphonic: bool,
    /// `smoothing_ms`: ramp time in milliseconds for `Block::smoothed`, finite and at least 0
    /// (0 turns smoothing off). `None`: 10 for float, 0 for the other kinds.
    #[serde(default)]
    pub smoothing_ms: Option<f32>,
    /// How `Block::smoothed` moves over `smoothing_ms`: `exponential` (one-pole, the
    /// default), `linear` or `multiplicative` (fixed-length ramps).
    #[serde(default)]
    pub smoothing: Smoothing,
    /// Controls show the range reversed, maximum at the left or bottom. Nova's editor
    /// controls follow it; of the formats only AAX is told.
    #[serde(default)]
    pub inverted: bool,
    /// An output the DSP writes (`Block::set_output`), e.g. gain reduction for host meters.
    /// Hosts can't set or automate it.
    #[serde(default)]
    pub readonly: bool,
    /// The host's value runs the other way: its normalised 0 is `max`. Unlike `inverted`,
    /// automation and generic host sliders see it reversed too.
    #[serde(default)]
    pub reversed: bool,
    /// Changing it changes other parameters (a preset selector, a macro: AU
    /// `IsGlobalMeta`), so hosts don't record those as separate edits.
    #[serde(default)]
    pub meta: bool,
    /// Left out of generic editors (Nova's `ParamPanel`, hosts that read Nova's
    /// parameter-info extension), still automatable.
    #[serde(default)]
    pub hide_in_generic_ui: bool,
    /// Stable keys for `choices`, one per choice: saved with the state, so choices can be
    /// reordered or inserted later and old sessions still load the same choice.
    #[serde(default)]
    pub choice_keys: Vec<String>,
    /// What a host meter shows for this read-only output: `input`, `output`,
    /// `gain-reduction` and the others in [`nova_params::MeterKind`]. Pro Tools draws it on
    /// the plugin's track meters; CLAP hosts show a gain-reduction meter in dB as the
    /// plugin's gain adjustment.
    #[serde(default)]
    pub meter: Option<String>,
    /// Text for exact values, e.g. `labels = { "-60" = "-inf" }`.
    #[serde(default)]
    pub labels: std::collections::BTreeMap<String, String>,
    /// A shorter name for hosts with little room, 1 to [`PARAM_SHORT_NAME_MAX`] characters:
    /// VST3's short title (8 characters or fewer reach it) and AAX's short names.
    #[serde(default)]
    pub short_name: Option<String>,
    /// What the parameter is to a host that can act on it: `dry-wet`, `gain-reduction`,
    /// `low-latency` or `randomize` (VST3 `IParameterFunctionName`). One parameter each.
    #[serde(default)]
    pub role: Option<String>,
    /// The VST3 parameter IDs this parameter had in the plugins `[ids] vst3_replaces` lists
    /// (VST3 `IRemapParamID`): a host loading a session of the old plugin moves their
    /// automation here. Prefer `host_id`, which keeps the ID.
    #[serde(default)]
    pub vst3_old_ids: Vec<u32>,
    /// An array of `count` parameters from this one declaration: keys `{key}_1` ..
    /// `{key}_{count}`, names with `{n}` replaced (or ` {n}` appended). Generated code adds
    /// `param::{KEY}` and `param_index::{KEY}` arrays. Expanded when plugin.toml is read.
    #[serde(default)]
    pub count: Option<u32>,
}

/// Most parameters one `count` declaration may expand to.
pub const MAX_PARAM_COUNT: u32 = 128;

/// One `count` declaration after expansion: its base key and the keys it became.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamArray {
    /// The declaration's own key (`"gain"`), which names the generated `param::GAIN` and
    /// `param_index::GAIN` arrays.
    pub key: String,
    /// The expanded parameters' keys in index order: `gain_1` .. `gain_{count}`.
    pub keys: Vec<String>,
}

/// plugin.toml `[[signal]] kind`: what the audio thread computes from the tapped audio for the
/// editor to draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SignalKindDecl {
    /// `"peak"`: the peak level, one value per frame (a meter).
    Peak,
    /// `"rms"`: the RMS level, one value per frame (a meter).
    Rms,
    /// `"waveform"`: a scope trace of `points` points (default 256, 1..=4096).
    Waveform,
    /// `"fft"`: a spectrum of `bins` bins (default 512, 8..=4096).
    Fft,
    /// `"notes"`: the notes the plugin receives rather than audio, so it needs a note input and
    /// ignores `source`.
    Notes,
}

impl SignalKindDecl {
    /// The plugin.toml spelling: `"peak"`, `"rms"`, `"waveform"`, `"fft"` or `"notes"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Peak => "peak",
            Self::Rms => "rms",
            Self::Waveform => "waveform",
            Self::Fft => "fft",
            Self::Notes => "notes",
        }
    }
}

/// One `[[signal]]`: data the editor draws, computed on the audio thread and sent only while
/// the editor is subscribed.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignalDecl {
    /// `key`: what the editor subscribes by (`useSignal`). Unique, written like a parameter
    /// key; one starting `input.` taps the input by default.
    pub key: String,
    /// `kind`: `"peak"`, `"rms"`, `"waveform"`, `"fft"` or `"notes"`. Required.
    pub kind: SignalKindDecl,
    /// Tap name: `input` (before the DSP) or `output` (after it). Defaults from the key
    /// prefix (`input.` or `output.`), else `output`.
    #[serde(default)]
    pub source: Option<String>,
    /// FFT bins.
    #[serde(default)]
    pub bins: Option<usize>,
    /// Waveform points.
    #[serde(default)]
    pub points: Option<usize>,
}

/// Fewest bins an FFT signal may have.
pub const MIN_FFT_BINS: usize = 8;

/// Most FFT bins or waveform points one signal may have: each is a buffer the plugin
/// allocates and a frame it sends to the editor.
pub const MAX_SIGNAL_SIZE: usize = 4096;

impl SignalDecl {
    /// Where the signal taps the audio: `source` when set, else `"input"` for a key starting
    /// `input.`, else `"output"`.
    pub fn source(&self) -> &str {
        if let Some(source) = &self.source {
            return source;
        }
        if self.key.starts_with("input.") {
            "input"
        } else {
            "output"
        }
    }

    /// Values per frame: `bins` for an FFT (512 when unset), `points` for a waveform (256 when
    /// unset), 1 for the other kinds.
    pub fn size(&self) -> usize {
        match self.kind {
            SignalKindDecl::Fft => self.bins.unwrap_or(512),
            SignalKindDecl::Waveform => self.points.unwrap_or(256),
            _ => 1,
        }
    }
}

/// A parameter after defaults are applied. This is what code generation sees.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedParam {
    /// The `[[param]] key`, or `"bypass"` for the automatic bypass.
    pub key: String,
    /// The host ID: `host_id` when set, else the FNV-1a hash of `key` masked to 31 bits
    /// ([`param_id`]). Unique within the plugin.
    pub id: u32,
    /// The name hosts show: `name`, else the key in title case.
    pub name: String,
    /// The declared `kind` (`Float` when unset); `Bool` for the automatic bypass.
    pub kind: ParamKindDecl,
    /// The lowest plain value: `range`'s (or `curve`'s) first end; 0 for bool and choice.
    pub min: f64,
    /// The highest plain value: `range`'s (or `curve`'s) last end; 1 for bool, the last index
    /// for choice.
    pub max: f64,
    /// The default plain value, inside `min..=max`: `default`, else the first `snap` value,
    /// else `min`.
    pub default: f64,
    /// Shown after the value; empty for none.
    pub unit: String,
    /// The taper in effect: `Power` when `center` was set, `Curve` when `curve` was, else the
    /// declared one.
    pub taper: TaperDecl,
    /// The skew of a `Power` or `Symmetric` taper: `skew`, or the one that puts `center` at
    /// mid-travel. 1.0 when neither is set.
    pub skew: f64,
    /// Snap interval for float values; 0 is continuous.
    pub step: f64,
    /// Legal float values, ascending (empty: no snapping).
    pub snap: Vec<f64>,
    /// `(position, value)` points of a `Curve` taper.
    pub curve: Vec<(f64, f64)>,
    /// The plugin formats and parses the value text itself (`Dsp::format_param`,
    /// `Dsp::parse_param`).
    pub custom_text: bool,
    /// Decimal places in value text: `precision`, else 2 (0 for the bypass).
    pub precision: u8,
    /// The choice names in index order; empty unless `kind` is `Choice`.
    pub choices: Vec<String>,
    /// The `[[group]]` key; empty for none.
    pub group: String,
    /// Whether hosts may automate it: `automatable`, and always false for a read-only output.
    pub automatable: bool,
    /// Left out of host parameter lists; still saved.
    pub hidden: bool,
    /// True only for the automatic bypass parameter, which formats report as the plugin's
    /// bypass.
    pub bypass: bool,
    /// Hosts may modulate it per voice (CLAP only).
    pub polyphonic: bool,
    /// Ramp time in milliseconds, 0 for none: `smoothing_ms`, else 10 for float and 0 for the
    /// other kinds.
    pub smoothing_ms: f32,
    /// The ramp's shape over `smoothing_ms`; `Exponential` unless plugin.toml says otherwise.
    pub smoothing: Smoothing,
    /// Controls show the range reversed, maximum at the left or bottom. Of the formats
    /// only AAX is told.
    pub inverted: bool,
    /// An output the DSP writes; hosts can neither set nor automate it.
    pub readonly: bool,
    /// The host's normalised value runs from `max` down to `min`
    /// ([`ResolvedParam::host_normalized`]).
    pub reversed: bool,
    /// Changing it changes other parameters (AU `IsGlobalMeta`).
    pub meta: bool,
    /// Left out of generic editors, still automatable.
    pub hide_in_generic_ui: bool,
    /// One per choice when declared, else empty.
    pub choice_keys: Vec<String>,
    /// Empty for none.
    pub short_name: String,
    /// The `role` (`dry-wet`, `gain-reduction`, `low-latency`, `randomize`) VST3 hosts can find
    /// the parameter by; `None` when unset.
    pub role: Option<nova_params::ParamRole>,
    /// VST3 IDs of this parameter in the plugins this one replaces (`vst3_old_ids`).
    pub vst3_old_ids: Vec<u32>,
    /// `(plain value, text)`, sorted by value.
    pub labels: Vec<(f64, String)>,
    /// The `meter` a host draws for this read-only parameter; `None` when unset.
    pub meter: Option<nova_params::MeterKind>,
}

/// A parameter's host ID, the runtime's own (`nova_params`).
pub use nova_params::param_id;

/// FNV-1a 32-bit, the hash for signals and, masked, for parameters ([`param_id`]): the
/// runtime's own (`nova_params`), so codegen and plugins can't disagree.
pub use nova_params::fnv1a_32;

/// How a parameter is smoothed (`smoothing` in plugin.toml): the runtime's own type.
pub use nova_params::Smoothing;

/// Most points a `curve` or values a `snap` list may have.
pub const MAX_PARAM_POINTS: usize = 128;

fn title_case(key: &str) -> String {
    key.split(['_', '-', '.'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-'))
        && key.chars().next().is_some_and(|c| c.is_ascii_lowercase())
}

impl NovaManifest {
    /// Parses and checks a single plugin's `plugin.toml`.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`](crate::Error::Invalid) when the text declares a `[bundle]`, `schema`
    /// isn't [`NOVA_SCHEMA_VERSION`], a `count` isn't 1..=[`MAX_PARAM_COUNT`], or any rule of
    /// docs/plugin-toml.md is broken (the error's key names the field).
    /// [`Error::Parse`](crate::Error::Parse) when the text isn't TOML, has an unknown key, or a
    /// value of the wrong type. Neither names a file.
    pub fn parse(text: &str) -> Result<Self> {
        if crate::bundle::declares_bundle(text) {
            return Err(invalid(
                "[bundle]",
                "this file lists a bundle of several plugins; each plugin's own settings are in <name>/plugin.toml (read the crate with CrateManifest::read)",
            ));
        }
        let mut manifest: Self = toml::from_str(text).map_err(crate::Error::parse)?;
        manifest.expand_param_arrays()?;
        if manifest.schema != NOVA_SCHEMA_VERSION {
            return Err(invalid(
                "schema",
                format_args!("must be {NOVA_SCHEMA_VERSION}, got {}", manifest.schema),
            ));
        }
        manifest.validate()?;
        Ok(manifest)
    }

    /// Reads and checks the single-plugin manifest at `path`.
    ///
    /// # Errors
    ///
    /// [`Error::Read`](crate::Error::Read) when the file can't be read; otherwise what
    /// [`Self::parse`] returns, with `path` as the error's file.
    pub fn read(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).map_err(|source| crate::Error::read(path, source))?;
        Self::parse(&text).map_err(|error| error.in_file(path))
    }

    /// Replaces each `count` declaration with its expanded parameters, in place.
    fn expand_param_arrays(&mut self) -> Result<()> {
        let mut expanded = Vec::with_capacity(self.params.len());
        for decl in std::mem::take(&mut self.params) {
            let Some(count) = decl.count else {
                expanded.push(decl);
                continue;
            };
            if !(1..=MAX_PARAM_COUNT).contains(&count) {
                return Err(invalid(
                    format_args!("param {:?}", decl.key),
                    format_args!("count must be 1..={MAX_PARAM_COUNT}"),
                ));
            }
            let base_name = decl.name.clone().unwrap_or_else(|| decl.key.clone());
            let mut keys = Vec::with_capacity(count as usize);
            for n in 1..=count {
                let mut param = decl.clone();
                param.count = None;
                param.key = format!("{}_{n}", decl.key);
                param.name = Some(if base_name.contains("{n}") {
                    base_name.replace("{n}", &n.to_string())
                } else {
                    format!("{base_name} {n}")
                });
                keys.push(param.key.clone());
                expanded.push(param);
            }
            self.param_arrays.push(ParamArray {
                key: decl.key,
                keys,
            });
        }
        self.params = expanded;
        Ok(())
    }

    /// A group's host path: its name after its parents' (`"Oscillator/Filter"`).
    pub fn group_path(&self, key: &str) -> String {
        let mut names = Vec::new();
        let mut current = self.groups.iter().find(|group| group.key == key);
        while let Some(group) = current {
            names.push(group.name.as_str());
            if names.len() > self.groups.len() {
                break;
            }
            current = group
                .parent
                .as_deref()
                .and_then(|parent| self.groups.iter().find(|group| group.key == parent));
        }
        names.reverse();
        names.join("/")
    }

    /// Whether the plugin has a note input port.
    pub fn midi_input(&self) -> bool {
        self.midi
            .input
            .unwrap_or(self.plugin.kind != PluginKind::Effect)
    }

    /// Whether the plugin has a note output port.
    pub fn midi_output(&self) -> bool {
        self.midi
            .output
            .unwrap_or(self.plugin.kind == PluginKind::NoteEffect)
    }

    /// Whether any parameter is `polyphonic`, the one feature only CLAP carries.
    pub fn has_non_portable_features(&self) -> bool {
        self.params.iter().any(|param| param.polyphonic)
    }
}

mod audio;
mod plugin_manifest;
mod remote_pages;
mod resolve;
mod ui;
mod validate;

#[cfg(test)]
mod tests;
