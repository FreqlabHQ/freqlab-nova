//! Parser and validator for plugin manifests.
//!
//! `plugin.toml` ([`nova_schema`]) is a Nova plugin's single manifest. It converts to
//! [`PluginManifest`], the host-visible metadata (bundle identifiers, plugin IDs, wrapper
//! descriptors, format policies) that build scripts and the build tasks read.
//!
//! Validation cannot infer plugin behavior, global identity, or compatibility
//! with released versions. Choose CLAP features and AAX stem layouts that match
//! the plugin's actual behavior and VST3 subcategories accepted by target hosts;
//! validation only checks that the subcategories are nonempty. Use a globally
//! unique CLAP plugin ID and keep format identifiers stable after release so
//! hosts can restore saved projects.

#![cfg_attr(docsrs, feature(doc_cfg))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use serde::Deserialize;

pub mod aax;
pub mod bundle;
mod cargo;
mod error;
pub mod file_name;
pub mod layouts;
pub mod lv2;
pub mod mediabay;
pub mod nova_schema;
pub mod resources;
mod text;
pub mod ui_assets;
mod validate;
pub mod vst3;
pub use aax::{aax_category_bits, aax_stem_format_value};
pub use bundle::CrateManifest;
pub use cargo::read_cargo_package_info;
use error::invalid;
pub use error::{Error, Result};
pub use nova_schema::{NOVA_MANIFEST_FILE, NovaManifest};
pub use resources::ResourcesSection;
pub use vst3::{vst3_class_id, vst3_component_id_bytes};

/// The Cargo package a plugin is built from ([`read_cargo_package_info`]). All `None` until the
/// build attaches it: plugin.toml itself doesn't carry it.
#[derive(Debug, Clone, Default)]
pub struct ManifestPackageInfo {
    /// Cargo.toml `[package] name`.
    pub package_name: Option<String>,
    /// Cargo.toml `[package] version`, as written (`"0.1.0"`): the plugin's version.
    pub version: Option<String>,
    /// Cargo.toml `[package] repository`.
    pub repository: Option<String>,
}

/// The host-visible metadata of one built library: what its bundles carry once (vendor, bundle
/// name and identifier, formats) and every plugin they list. A single plugin has one entry in
/// `plugins`; a `[bundle]` has one per member.
#[derive(Debug, Clone)]
pub struct PluginManifest {
    /// The Cargo package the library is built from.
    pub package: ManifestPackageInfo,
    /// plugin.toml `[plugin] vendor`: the vendor shown in hosts. Never empty.
    pub company_name: String,
    /// plugin.toml `[ids] au_manufacturer`: the four-character AU manufacturer code, shared by
    /// every plugin of a bundle.
    pub auv2_manufacturer_code: String,
    /// plugin.toml `[ids] aax_manufacturer`: the four-character AAX manufacturer ID. `None`
    /// only when `formats` doesn't list AAX.
    pub aax_manufacturer_id: Option<String>,
    /// The bundles' file name without extension (`<name>.clap`, `<name>.vst3`): `[plugin]
    /// name`, or `[bundle] name` for a bundle.
    pub bundle_name: String,
    /// The LV2 bundle's and binary's file name without extension (`<name>.lv2`): `[build]
    /// lv2_bundle`, else the name as a slug ([`lv2::slug`]).
    pub lv2_bundle_name: String,
    /// The bundles' identifier (`CFBundleIdentifier`): `[plugin] id`, or `[bundle] id` for a
    /// bundle.
    pub bundle_identifier: String,
    /// plugin.toml `[plugin] url`; empty when the plugin has none.
    pub homepage_url: String,
    /// plugin.toml `[plugin] manual_url`, else `homepage_url`.
    pub manual_url: String,
    /// plugin.toml `[plugin] support_url`, else `homepage_url`.
    pub support_url: String,
    /// The bundle's description: `[plugin] description`, else the plugin's name; for a bundle
    /// `[bundle] description`, else its name.
    pub description: String,
    /// plugin.toml `[plugin] copyright`, else `"Copyright <vendor>"`; a bundle's `[bundle]
    /// copyright` replaces its first plugin's.
    pub copyright: String,
    /// plugin.toml `[plugin] formats`, each marked by whether `development_only` lists it. Not
    /// empty, no format twice.
    pub formats: Vec<PluginFormatDefinition>,
    /// plugin.toml `[build] backends`: native or wrapper per format; the plugins of a bundle
    /// agree on it.
    pub backends: Backends,
    /// plugin.toml `[build] windows_runtime`: the C runtime Windows builds link; the plugins
    /// of a bundle agree on it.
    pub windows_runtime: WindowsRuntime,
    /// plugin.toml `[build]`'s macOS settings; the plugins of a bundle agree on them.
    pub macos: MacosBuild,
    /// plugin.toml `[plugin] ship_standalone`: release bundles carry each plugin's standalone
    /// app; the plugins of a bundle agree on it.
    pub ship_standalone: bool,
    /// The plugins the library exports, in the order hosts list them. Never empty.
    pub plugins: Vec<PluginProduct>,
    /// plugin.toml `[resources]`: the folders of files the plugins ship, from the crate's own
    /// plugin.toml (a bundle's, not its members').
    pub resources: ResourcesSection,
}

/// plugin.toml `[build]`'s macOS settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MacosBuild {
    /// `macos_minimum`: the oldest macOS the bundles run on. `None`: the build's default.
    pub minimum: Option<String>,
    /// `macos_info_plist`: a plist next to plugin.toml whose top-level keys are added to
    /// every bundle's `Info.plist`, or replace the ones there.
    pub info_plist: Option<String>,
    /// `macos_entitlements`: the entitlements the standalone app's Developer ID signature
    /// adds, each `true`.
    pub entitlements: Vec<String>,
}

/// What builds a format: Nova's own Rust backend, or clap-wrapper around the CLAP build.
/// The default differs by format; see [`Backends`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Backend {
    /// `"native"`: Nova's own Rust backend for the format, with no CMake or C++ step.
    Native,
    /// `"wrapper"`: clap-wrapper around the CLAP build.
    Wrapper,
}

impl Backend {
    /// The plugin.toml spelling: `"native"` or `"wrapper"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Wrapper => "wrapper",
        }
    }
}

/// plugin.toml `[build] windows_runtime`: the C runtime a Windows build links, the same
/// for its Rust code, the C++ its build scripts compile and the clap-wrapper formats.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WindowsRuntime {
    /// `"static"`, the default: linked into the plugin, so users install nothing.
    #[default]
    Static,
    /// `"dll"`: the Visual C++ runtime DLLs, which users then need installed. For a plugin
    /// that links a prebuilt library built against them.
    Dll,
}

/// What builds the AUv3 and LV2 formats: only Nova's own backend (clap-wrapper has none).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Auv3Backend {
    /// `"native"`, the default and the only value plugin.toml accepts for `auv3` and `lv2`.
    #[default]
    Native,
}

/// plugin.toml `[build] backends`: the backend of each format that has a choice.
/// A key left out takes its value from [`Backends::default`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Backends {
    /// `vst3`: what builds the VST3 bundle. Default `"native"`.
    pub vst3: Backend,
    /// `au`: what builds the AU v2 component (macOS). Default `"native"`.
    pub au: Backend,
    /// `standalone`: what builds the standalone application. Default `"native"`.
    pub standalone: Backend,
    /// `aax`: what builds the AAX bundle. Default `"wrapper"`; `"native"` builds Nova's own
    /// AAX backend, which needs the AAX SDK at build time.
    pub aax: Backend,
    /// Accepted for symmetry with the other formats; `"native"` is the only value.
    pub auv3: Auv3Backend,
    /// Accepted for symmetry with the other formats; `"native"` is the only value.
    pub lv2: Auv3Backend,
}

impl Default for Backends {
    /// What an absent `[build] backends` means.
    fn default() -> Self {
        Self {
            vst3: Backend::Native,
            au: Backend::Native,
            standalone: Backend::Native,
            aax: Backend::Wrapper,
            auv3: Auv3Backend::Native,
            lv2: Auv3Backend::Native,
        }
    }
}

/// The Objective-C class name prefix of a bundle's AUv3 (its unit and view controller
/// classes, and the extension's principal class in `Info.plist`): one per product and
/// version, so two Nova units loaded in one process never share a class.
pub fn auv3_class_prefix(bundle_identifier: &str, version: &str) -> String {
    let sanitised: String = format!("{bundle_identifier}_{version}")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!("NovaAUv3_{sanitised}")
}

/// The exported name of a bundle's native AU factory function, which every plugin's
/// `AudioComponents` entry in `Info.plist` names: one per product, so two Nova units in one
/// process never share it.
pub fn au_factory_symbol(bundle_identifier: &str) -> String {
    let sanitised: String = bundle_identifier
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!("NovaAUFactory_{sanitised}")
}

/// A format `nova build` can produce, as plugin.toml's `formats` names it: a build
/// target, not the format a running instance was loaded as (that is
/// `nova_plugin_api::LoadedFormat`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PluginFormat {
    /// `"clap"`: the `.clap` bundle, which the wrapper backends of the other formats also load.
    Clap,
    /// `"vst3"`: the `.vst3` bundle.
    Vst3,
    /// `"au"`: the AU v2 `.component` (macOS only).
    Au,
    /// `"aax"`: the `.aaxplugin` for Pro Tools. Needs the AAX SDK and the `[ids]` AAX codes;
    /// not in the default `formats`.
    Aax,
    /// `"lv2"`: the `.lv2` bundle (a folder with the binary and its Turtle description).
    Lv2,
}

/// Whether a format ships: plugin.toml `[plugin] development_only` decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatDistribution {
    /// Listed in `development_only`: built and installed while developing, left out of release
    /// bundles.
    DevelopmentOnly,
    /// Built for development and included in release bundles.
    Public,
}

/// One entry of plugin.toml `[plugin] formats` with whether it ships.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PluginFormatDefinition {
    /// The format; `formats` may list each only once.
    pub format: PluginFormat,
    /// [`FormatDistribution::DevelopmentOnly`] when `development_only` lists the format, else
    /// [`FormatDistribution::Public`].
    pub distribution: FormatDistribution,
}

impl PluginFormat {
    /// The format's name as plugin.toml and the build's reports spell it: `"clap"`,
    /// `"vst3"`, `"au"`, `"aax"`, `"lv2"`.
    pub fn key(self) -> &'static str {
        match self {
            Self::Clap => "clap",
            Self::Vst3 => "vst3",
            Self::Au => "au",
            Self::Aax => "aax",
            Self::Lv2 => "lv2",
        }
    }

    /// The format's name as messages print it: `"CLAP"`, `"VST3"`, `"AU"`, `"AAX"`, `"LV2"`.
    pub fn display(self) -> &'static str {
        match self {
            Self::Clap => "CLAP",
            Self::Vst3 => "VST3",
            Self::Au => "AU",
            Self::Aax => "AAX",
            Self::Lv2 => "LV2",
        }
    }
}

/// One plugin of a built library as hosts see it: its IDs in every format and what its
/// descriptors say.
#[derive(Debug, Clone)]
pub struct PluginProduct {
    /// plugin.toml `[plugin] id`: the CLAP plugin ID, unique within the library.
    pub plugin_id: String,
    /// plugin.toml `[plugin] name`: the name hosts show.
    pub plugin_name: String,
    /// The CLAP features: those `kind` implies (`instrument`, `synthesizer`, `stereo`;
    /// `note-effect`; or `audio-effect`, `stereo`), then plugin.toml `clap_features`. Each must
    /// be a feature [`clap_feature_variant`] knows.
    pub clap_features: Vec<String>,
    /// The VST3 subcategory string: plugin.toml `vst3_subcategories`, else `"Instrument|Synth"`
    /// for instruments and `"Fx"` for effects and note effects.
    pub vst3_subcategories: String,
    /// plugin.toml `[ids] vst3_component`: the UUID the VST3 class ID is made from
    /// ([`vst3_component_id_bytes`]).
    pub vst3_component_id: String,
    /// VST3 class IDs this plugin replaces (32 hex digits each), for hosts' plugin
    /// compatibility lookup (VST3 IPluginCompatibility).
    pub vst3_replaces: Vec<String>,
    /// The LV2 plugin URI: plugin.toml `[ids] lv2_uri`, else derived from the ID
    /// ([`lv2::derived_uri`]).
    pub lv2_uri: String,
    /// Whether the URI is derived rather than set in plugin.toml, which a build warns about:
    /// it must never change after release.
    pub lv2_uri_derived: bool,
    /// The main-bus configurations built as LV2 plugins, the main one (the plain URI)
    /// first ([`lv2::variants`]).
    pub lv2_variants: Vec<lv2::Lv2Variant>,
    /// The standalone application's file name: `<plugin name> Standalone`.
    pub standalone_name: String,
    /// Whether the development standalone app opens the audio input; the plugin's buses, as
    /// hosts see them, don't change.
    pub standalone_audio_input: bool,
    /// The AU component type, from `kind`: `aumu` (instrument), `aumi` (note effect), `aufx`
    /// (effect) or `aumf` (an effect with a note input, since Logic only sends MIDI to `aumf`).
    pub auv2_type: String,
    /// plugin.toml `[ids] au_subtype`: the four-character AU subtype, unique per type within
    /// the library.
    pub auv2_subtype: String,
    /// plugin.toml `aax_categories` ([`aax_category_bits`] names the values); when AAX is built
    /// and none are set, `["software-generator"]` for instruments, else `["effect"]`. `None`
    /// when unset and AAX isn't built.
    pub aax_categories: Option<Vec<String>>,
    /// plugin.toml `[ids] aax_product`: the four-character AAX product ID. `None` only when AAX
    /// isn't built.
    pub aax_product_id: Option<String>,
    /// One entry per plugin.toml `[ids] aax_plugin_ids` key, in key order: the AAX stem layouts
    /// the plugin registers. Empty when AAX isn't built.
    pub aax_stem_configs: Vec<AaxStemConfig>,
    /// Whether AAX gets a side-chain input, feeding the plugin's first input `[[bus]]`.
    pub aax_sidechain: bool,
    /// AAX host meters: read-only parameters with a plugin.toml `meter`.
    pub aax_meters: Vec<AaxMeterConfig>,
    /// AAX aux output stems: the output `[[bus]]`es, in order, up to the first that is
    /// neither mono nor stereo (at most 15).
    pub aax_aux_outputs: Vec<AaxAuxOutput>,
    /// Register for AudioSuite too (plugin.toml `aax_audiosuite`, on by default).
    pub aax_audiosuite: bool,
    /// AAX page table file name (plugin.toml `aax_page_table`), copied into the
    /// bundle's Resources folder.
    pub aax_page_table: Option<String>,
    /// Pro Tools keeps processing the plugin while its input is silent (plugin.toml
    /// `aax_always_process`; on by default for reverb and delay effects).
    pub aax_always_process: bool,
    /// The latency AAX hosts are told of when they scan the plugin (plugin.toml
    /// `aax_latency`, 0 by default).
    pub aax_latency: u32,
    /// The editor's picture for VST3 hosts (plugin.toml `vst3_snapshot`), a PNG next to
    /// plugin.toml.
    pub vst3_snapshot: Option<String>,
    /// The standalone app's icon (plugin.toml `icon`), a square PNG next to plugin.toml.
    pub icon: Option<String>,
    /// The plugin sends notes or MIDI (plugin.toml `[midi] output`).
    pub midi_output: bool,
    /// The plugin takes notes or MIDI (plugin.toml `[midi] input`).
    pub midi_input: bool,
    /// plugin.toml names keys: `[[note_name]]`s or `[[keyswitch]]`es.
    pub named_keys: bool,
    /// The plugin has read-only output parameters (meters).
    pub output_params: bool,
    /// The main-bus configurations as (input, output) channel counts, the
    /// default first (plugin.toml `[audio]`; input 0 for instruments). Empty when unknown.
    pub main_channels: Vec<(u32, u32)>,
    /// The (input, output) pairs an AU reports for its first input and output
    /// (`SupportedNumChannels`): [`main_channels`](Self::main_channels), except that a
    /// plugin with no main input but an input `[[bus]]` (an instrument's audio input) shows
    /// that bus's width, as element 0 is that bus.
    pub au_channels: Vec<(u32, u32)>,
    /// In a bundle of several plugins (plugin.toml `[bundle]`), this plugin's
    /// directory and generated module name; `None` for a crate with one plugin.
    pub module: Option<String>,
    /// This plugin's own description for its host descriptor, when it differs
    /// from the bundle's (a bundle's plugins each have one).
    pub description: Option<String>,
}

/// One AAX stem layout a plugin registers, with the plugin ID Pro Tools stores for it (one
/// plugin.toml `[ids] aax_plugin_ids` entry).
#[derive(Debug, Clone)]
pub struct AaxStemConfig {
    /// The configuration's name: `"Mono"` or `"Stereo"`, else the `aax_plugin_ids` key as
    /// written (`"5.1"`, `"mono->stereo"`).
    pub name: String,
    /// The input stem's layout name, or `"none"` for an instrument ([`aax_stem_format_value`]
    /// turns it into the SDK value).
    pub input: String,
    /// The output stem's layout name; the same as `input` for a note effect's pass-through
    /// stem.
    pub output: String,
    /// The four-character AAX plugin ID of this layout, unique within the plugin.
    pub plugin_id: String,
}

/// One AAX aux output stem: an extra output bus.
#[derive(Debug, Clone)]
pub struct AaxAuxOutput {
    /// The output `[[bus]]`'s `name`, shown by Pro Tools for the aux output.
    pub name: String,
    /// `AAX_eStemFormat_Mono` or `_Stereo` ([`aax::aax_aux_stem_format`]).
    pub format: u32,
}

/// One AAX meter: a read-only parameter Pro Tools draws as a meter.
#[derive(Debug, Clone)]
pub struct AaxMeterConfig {
    /// The parameter's host (CLAP) ID.
    pub param_id: u32,
    /// A plugin.toml `meter` value ([`aax::METER_KINDS`]).
    pub kind: String,
    /// The parameter's name as hosts show it; never empty.
    pub name: String,
}

/// Finds the `plugin.toml` next to a package's Cargo.toml.
///
/// # Errors
///
/// [`Error::Missing`], carrying the path looked at, when no `plugin.toml` is there.
pub fn discover_manifest(package_manifest_path: &Path) -> Result<PathBuf> {
    let package_dir = package_manifest_path.parent().unwrap_or(Path::new(""));
    let manifest = package_dir.join(NOVA_MANIFEST_FILE);
    if manifest.exists() {
        Ok(manifest)
    } else {
        Err(Error::Missing { path: manifest })
    }
}

/// Reads a `plugin.toml` (a single plugin or a `[bundle]`) as host-visible metadata.
///
/// # Errors
///
/// Whatever [`CrateManifest::read`] and [`CrateManifest::to_plugin_manifest`] return:
/// [`Error::Read`] for an unreadable file, [`Error::Parse`] for bad TOML or an unknown key,
/// [`Error::Invalid`] for a value that isn't allowed.
pub fn read_manifest(path: &Path) -> Result<PluginManifest> {
    CrateManifest::read(path)?.to_plugin_manifest()
}

impl PluginManifest {
    /// Whether the plugin is built as `format`.
    pub fn supports_format(&self, format: PluginFormat) -> bool {
        self.formats
            .iter()
            .any(|definition| definition.format == format)
    }
}

/// The `clap::Feature` variant name of a CLAP feature string (`"de-esser"` → `DeEsser`).
pub fn clap_feature_variant(feature: &str) -> Option<&'static str> {
    Some(match feature {
        "audio-effect" => "AudioEffect",
        "analyzer" => "Analyzer",
        "ambisonic" => "Ambisonic",
        "chorus" => "Chorus",
        "compressor" => "Compressor",
        "de-esser" => "DeEsser",
        "delay" => "Delay",
        "instrument" => "Instrument",
        "note-effect" => "NoteEffect",
        "note-detector" => "NoteDetector",
        "drum" => "Drum",
        "drum-machine" => "DrumMachine",
        "equalizer" => "Equalizer",
        "expander" => "Expander",
        "filter" => "Filter",
        "flanger" => "Flanger",
        "frequency-shifter" => "FrequencyShifter",
        "gate" => "Gate",
        "glitch" => "Glitch",
        "granular" => "Granular",
        "distortion" => "Distortion",
        "limiter" => "Limiter",
        "mastering" => "Mastering",
        "mixing" => "Mixing",
        "mono" => "Mono",
        "multi-effects" => "MultiEffects",
        "phaser" => "Phaser",
        "phase-vocoder" => "PhaseVocoder",
        "pitch-correction" => "PitchCorrection",
        "pitch-shifter" => "PitchShifter",
        "restoration" => "Restoration",
        "reverb" => "Reverb",
        "sampler" => "Sampler",
        "stereo" => "Stereo",
        "surround" => "Surround",
        "synthesizer" => "Synthesizer",
        "transient-shaper" => "TransientShaper",
        "tremolo" => "Tremolo",
        "utility" => "Utility",
        _ => return None,
    })
}

/// What a four-character code must be, for error messages.
pub const FOUR_CHARACTER_RULE: &str = "must be exactly 4 printable ASCII characters, without '/'";

/// The four bytes of a four-character code (an AU or AAX ID): printable ASCII only,
/// since the code is shown to users and written into bundle metadata, and no `/`,
/// since hosts and validators build paths and registry keys from it.
///
/// # Errors
///
/// [`Error::Invalid`] when `value` isn't exactly four characters, each printable ASCII (space
/// to `~`) and none a `/`.
pub fn four_ascii_bytes(value: &str) -> Result<[u8; 4]> {
    match value.as_bytes() {
        &[a, b, c, d]
            if value
                .bytes()
                .all(|byte| matches!(byte, b' '..=b'~') && byte != b'/') =>
        {
            Ok([a, b, c, d])
        }
        _ => Err(invalid(
            "four-character code",
            format_args!("{value:?} {FOUR_CHARACTER_RULE}"),
        )),
    }
}

/// A four-character code as the big-endian number hosts compare (`OSType`).
///
/// # Errors
///
/// [`Error::Invalid`] for anything [`four_ascii_bytes`] refuses.
pub fn fourcc(value: &str) -> Result<u32> {
    four_ascii_bytes(value).map(u32::from_be_bytes)
}

/// Checks that `value`, plugin.toml's `key`, is a four-character code.
pub(crate) fn check_four_ascii(key: impl std::fmt::Display, value: &str) -> Result<()> {
    four_ascii_bytes(value)
        .map(drop)
        .map_err(|_| invalid(key, format_args!("{FOUR_CHARACTER_RULE} (got {value:?})")))
}

/// Checks that `value`, plugin.toml's `key`, is an AU manufacturer code: four characters
/// with at least one upper-case letter. Apple reserves all-lower-case codes for itself,
/// and auval warns about them.
pub(crate) fn check_au_manufacturer(key: impl std::fmt::Display, value: &str) -> Result<()> {
    check_four_ascii(&key, value)?;
    if !value.bytes().any(|byte| byte.is_ascii_uppercase()) {
        return Err(invalid(
            key,
            format_args!(
                "needs at least one upper-case letter: Apple reserves codes without one (got {value:?}; try {:?})",
                capitalized(value)
            ),
        ));
    }
    Ok(())
}

/// `code` with its first letter upper case.
fn capitalized(code: &str) -> String {
    let mut done = false;
    code.chars()
        .map(|c| {
            if !done && c.is_ascii_alphabetic() {
                done = true;
                c.to_ascii_uppercase()
            } else {
                c
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_formats_key_is_the_name_plugin_toml_reads_it_by() {
        use serde::Deserialize;
        use serde::de::value::{Error, StrDeserializer};
        for format in [
            PluginFormat::Clap,
            PluginFormat::Vst3,
            PluginFormat::Au,
            PluginFormat::Aax,
        ] {
            let read = PluginFormat::deserialize(StrDeserializer::<Error>::new(format.key()));
            assert_eq!(read, Ok(format));
        }
    }

    #[test]
    fn an_au_manufacturer_code_needs_an_upper_case_letter() {
        assert!(check_au_manufacturer("ids.au_manufacturer", "Frql").is_ok());
        assert!(check_au_manufacturer("ids.au_manufacturer", "abC1").is_ok());
        let error = check_au_manufacturer("ids.au_manufacturer", "frql")
            .unwrap_err()
            .to_string();
        assert!(error.contains("ids.au_manufacturer"), "{error}");
        assert!(error.contains("upper-case"), "{error}");
        assert!(error.contains("\"Frql\""), "{error}");
        // Digits alone have no upper-case letter either.
        assert!(check_au_manufacturer("ids.au_manufacturer", "1234").is_err());
        // The four-character rule still comes first.
        let error = check_au_manufacturer("ids.au_manufacturer", "FRQLX")
            .unwrap_err()
            .to_string();
        assert!(error.contains("4 printable"), "{error}");
    }

    #[test]
    fn fourcc_is_big_endian_ascii() {
        assert_eq!(fourcc("SnCl").unwrap(), 0x536E_436C);
        assert!(fourcc("Ab 1").is_ok(), "a space is printable");
        // Too short, too long, not ASCII, a control character, a path separator.
        for bad in [
            "",
            "abc",
            "abcde",
            "abc\u{e9}",
            "ab\tc",
            "ab\u{7f}c",
            "ab/c",
        ] {
            let error = fourcc(bad).unwrap_err().to_string();
            assert!(error.contains(FOUR_CHARACTER_RULE), "{bad:?}: {error}");
        }
    }

    #[test]
    fn auv3_class_prefixes_are_objective_c_identifiers_per_product_and_version() {
        assert_eq!(
            auv3_class_prefix("com.freqlab.nova-gain", "0.1.0"),
            "NovaAUv3_com_freqlab_nova_gain_0_1_0"
        );
    }

    #[test]
    fn the_auv3_backend_is_native_only() {
        let backends: Backends = toml::from_str("auv3 = \"native\"").unwrap();
        assert_eq!(backends.auv3, Auv3Backend::Native);
        let error = toml::from_str::<Backends>("auv3 = \"wrapper\"").unwrap_err();
        assert!(error.to_string().contains("native"), "{error}");
    }

    #[test]
    fn vst3_au_and_standalone_default_to_native_and_take_the_wrapper() {
        let absent: Backends = toml::from_str("").unwrap();
        assert_eq!(absent, Backends::default());
        assert_eq!(
            (absent.vst3, absent.au, absent.standalone),
            (Backend::Native, Backend::Native, Backend::Native)
        );
        let backends: Backends =
            toml::from_str("vst3 = \"wrapper\"\nau = \"wrapper\"\nstandalone = \"wrapper\"")
                .unwrap();
        assert_eq!(
            (backends.vst3, backends.au, backends.standalone),
            (Backend::Wrapper, Backend::Wrapper, Backend::Wrapper)
        );
        let build: nova_schema::BuildSection = toml::from_str("").unwrap();
        assert_eq!(build.backends, Backends::default());
    }

    #[test]
    fn the_aax_backend_defaults_to_the_wrapper_and_takes_native() {
        assert_eq!(Backends::default().aax, Backend::Wrapper);
        let backends: Backends = toml::from_str("aax = \"native\"").unwrap();
        assert_eq!(backends.aax, Backend::Native);
    }

    #[test]
    fn the_windows_runtime_defaults_to_static_and_takes_dll() {
        let build: nova_schema::BuildSection = toml::from_str("").unwrap();
        assert_eq!(build.windows_runtime, WindowsRuntime::Static);
        let build: nova_schema::BuildSection = toml::from_str("windows_runtime = \"dll\"").unwrap();
        assert_eq!(build.windows_runtime, WindowsRuntime::Dll);
        assert!(toml::from_str::<nova_schema::BuildSection>("windows_runtime = \"md\"").is_err());
        let build: nova_schema::BuildSection = toml::from_str("macos_minimum = \"13.0\"").unwrap();
        assert_eq!(build.macos_minimum.as_deref(), Some("13.0"));
    }
}
