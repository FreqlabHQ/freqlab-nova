//! LV2 hosting: plugins found by the Turtle files in their bundles (`*.lv2` folders).
//!
//! A bundle's `manifest.ttl` names its plugins, their binaries and the files describing
//! them; the host reads those with its own Turtle reader (no system libraries), so LV2
//! works the same on every platform.

mod atom;
mod features;
mod instance;
mod logging;
mod node;
mod patch;
mod paths;
mod preset_save;
mod presets;
mod state;
mod store;
mod time;
mod ui;
mod units;
mod worker;
mod world;

use std::path::{Path, PathBuf};

use nova_graph::Node;
use nova_lv2_sys::{ffi, uris};

pub use instance::Lv2Instance;
pub use node::Lv2Node;
pub(crate) use ui::allow_toolkits as allow_toolkit_uis;

use crate::description::{PluginDescription, PluginFormat, PortSummary};
use crate::error::{HostError, ScanError};
use crate::extensions::{PortRequest, PortShapes};
use crate::format::HostedPlugin;
use crate::host::HostRequest;
use crate::params::ParamInfo;
use world::{Direction, PortKind};

/// The plugins in one bundle, as the host lists them. Plugins it can't host (a feature it
/// doesn't offer, a port type it doesn't know) are left out.
///
/// # Errors
///
/// [`ScanError::NotAPlugin`] for a folder without a manifest.
pub fn scan_bundle(bundle: &Path) -> Result<Vec<PluginDescription>, ScanError> {
    if !bundle.join("manifest.ttl").is_file() {
        return Err(ScanError::NotAPlugin {
            path: bundle.to_path_buf(),
        });
    }
    let modified = crate::modified_time(bundle);
    Ok(world::bundle_plugins(bundle)
        .into_iter()
        .filter(|plugin| match instance::loadable(plugin) {
            Ok(()) => true,
            Err(why) => {
                log::info!(target: "nova_plugin_host::lv2", "not listed: {why}");
                false
            }
        })
        .enumerate()
        .map(|(index, plugin)| describe(&plugin, index as u32, modified))
        .collect())
}

fn describe(plugin: &world::Plugin, index: u32, modified: Option<u64>) -> PluginDescription {
    let count = |kind: fn(&PortKind) -> bool, direction| {
        plugin
            .ports
            .iter()
            .filter(|port| kind(&port.kind) && port.direction == direction)
            .count() as u32
    };
    let buses = |direction| {
        plugin
            .buses(direction)
            .iter()
            .map(|bus| bus.ports.len() as u32)
            .collect::<Vec<_>>()
    };
    let control = |kind: &PortKind| *kind == PortKind::Control;
    let notes = note_ports(plugin);
    let ports = PortSummary {
        audio_inputs: buses(Direction::Input),
        audio_outputs: buses(Direction::Output),
        note_inputs: notes.inputs,
        note_outputs: notes.outputs,
        note_dialects_in: notes.dialects_in,
        note_dialects_out: notes.dialects_out,
        params: count(control, Direction::Input),
        has_gui: ui::any(plugin),
        has_state: true,
    };
    PluginDescription {
        format: PluginFormat::Lv2,
        id: plugin.uri.clone(),
        name: plugin.name.clone(),
        vendor: plugin.vendor.clone(),
        version: plugin.version_text(),
        description: String::new(),
        url: String::new(),
        manual_url: String::new(),
        support_url: String::new(),
        features: features(plugin, &ports),
        path: plugin.bundle.clone(),
        index,
        clap_version: String::new(),
        modified,
        ports: Some(ports),
    }
}

/// The atom ports that carry MIDI, each way: LV2 carries MIDI 1.0 only (the host
/// translates other notes into it).
fn note_ports(plugin: &world::Plugin) -> crate::NotePorts {
    let count = |direction| {
        plugin
            .ports
            .iter()
            .filter(|port| {
                matches!(port.kind, PortKind::Atom { midi: true, .. })
                    && port.direction == direction
            })
            .count() as u32
    };
    crate::NotePorts::midi(count(Direction::Input), count(Direction::Output))
}

/// The plugin's kind in CLAP's feature words, from its LV2 classes and ports (its audio
/// buses, not its CV ones).
fn features(plugin: &world::Plugin, ports: &PortSummary) -> Vec<String> {
    let audio = |direction| {
        plugin
            .buses(direction)
            .into_iter()
            .find(|bus| !bus.cv)
            .map(|bus| bus.ports.len())
    };
    let (audio_in, audio_out) = (audio(Direction::Input), audio(Direction::Output));
    let class = |name: &str| {
        plugin
            .classes
            .iter()
            .any(|class| class.strip_prefix(uris::lv2::NS) == Some(name))
    };
    let mut features = Vec::new();
    let mut add = |feature: &str| {
        if !features.iter().any(|known| known == feature) {
            features.push(feature.to_owned());
        }
    };
    if class("InstrumentPlugin") || (ports.note_inputs > 0 && audio_in.is_none()) {
        add("instrument");
    } else if class("MIDIPlugin") {
        add("note-effect");
    } else if class("AnalyserPlugin") {
        add("analyzer");
    } else if audio_in.is_some() {
        add("audio-effect");
    }
    for (name, feature) in [
        ("ReverbPlugin", "reverb"),
        ("DelayPlugin", "delay"),
        ("DistortionPlugin", "distortion"),
        ("WaveshaperPlugin", "distortion"),
        ("EQPlugin", "equalizer"),
        ("ParaEQPlugin", "equalizer"),
        ("MultiEQPlugin", "equalizer"),
        ("FilterPlugin", "filter"),
        ("LowpassPlugin", "filter"),
        ("HighpassPlugin", "filter"),
        ("BandpassPlugin", "filter"),
        ("CompressorPlugin", "compressor"),
        ("LimiterPlugin", "limiter"),
        ("GatePlugin", "gate"),
        ("ExpanderPlugin", "expander"),
        ("ChorusPlugin", "chorus"),
        ("FlangerPlugin", "flanger"),
        ("PhaserPlugin", "phaser"),
        ("PitchPlugin", "pitch-shifter"),
        ("AmplifierPlugin", "utility"),
        ("MixerPlugin", "mixing"),
    ] {
        if class(name) {
            add(feature);
        }
    }
    match audio_out {
        Some(1) => add("mono"),
        Some(2) => add("stereo"),
        _ => {}
    }
    features
}

impl HostedPlugin for Lv2Instance {
    fn format(&self) -> PluginFormat {
        PluginFormat::Lv2
    }
    fn name(&self) -> String {
        Lv2Instance::name(self).to_owned()
    }
    fn params(&self) -> Vec<ParamInfo> {
        Lv2Instance::params(self)
    }
    fn param_value(&self, id: u32) -> Option<f64> {
        Lv2Instance::param_value(self, id)
    }
    fn set_param(&mut self, id: u32, value: f64) -> Result<(), HostError> {
        Lv2Instance::set_param(self, id, value)
    }
    fn param_to_text(&self, id: u32, value: f64) -> Option<String> {
        Lv2Instance::param_to_text(self, id, value)
    }
    fn text_to_param(&self, id: u32, text: &str) -> Option<f64> {
        Lv2Instance::text_to_param(self, id, text)
    }
    fn save_state(&self) -> Result<Vec<u8>, HostError> {
        Lv2Instance::save_state(self)
    }
    fn load_state(&mut self, bytes: &[u8]) -> Result<(), HostError> {
        Lv2Instance::load_state(self, bytes)
    }
    fn is_active(&self) -> bool {
        Lv2Instance::is_active(self)
    }
    fn activate(&mut self, sample_rate: f64, max_block: u32) -> Result<Box<dyn Node>, HostError> {
        Ok(Box::new(Lv2Instance::activate(
            self,
            sample_rate,
            max_block,
        )?))
    }
    fn poll(&mut self) -> Vec<HostRequest> {
        Lv2Instance::poll(self)
    }
    fn configure_ports(&mut self, _requests: &[PortRequest]) -> Result<(), HostError> {
        // An LV2 plugin's ports are fixed by its description.
        Err(HostError::Unsupported("LV2 port layouts"))
    }
    fn port_shapes(&self) -> PortShapes {
        Lv2Instance::port_shapes(self)
    }
    fn note_ports(&self) -> crate::NotePorts {
        note_ports(self.plugin())
    }
    fn set_offline(&mut self, offline: bool) -> Result<(), HostError> {
        Lv2Instance::set_offline(self, offline)
    }
    fn presets(&mut self) -> Vec<crate::PluginPreset> {
        Lv2Instance::presets(self)
    }
    fn load_preset(&mut self, preset: &crate::PresetRef) -> Result<(), HostError> {
        match preset {
            crate::PresetRef::Lv2 { uri } => Lv2Instance::load_preset(self, uri),
            _ => Err(HostError::Unsupported("a preset of another format")),
        }
    }
    fn can_save_presets(&self) -> bool {
        self.preset_folder().is_some()
    }
    fn save_preset(&mut self, name: &str) -> Result<crate::PluginPreset, HostError> {
        Lv2Instance::save_preset(self, name)
    }
    fn delete_preset(&mut self, preset: &crate::PresetRef) -> Result<(), HostError> {
        match preset {
            crate::PresetRef::Lv2 { uri } => Lv2Instance::delete_preset(self, uri),
            _ => Err(HostError::Unsupported("a preset of another format")),
        }
    }
    /// LV2 has no way to report a tail: the default, as an estimate.
    fn tail(&self, sample_rate: f64) -> Option<crate::Tail> {
        Some(crate::default_tail(sample_rate))
    }
    fn tail_is_estimate(&self) -> bool {
        true
    }
}

/// LV2's folders on this OS: `LV2_PATH` when set (its folders, in order), then the
/// standard ones.
pub fn lv2_search_paths() -> Vec<PathBuf> {
    search_paths(|name| std::env::var_os(name))
}

fn search_paths(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = var("LV2_PATH")
        .map(|value| std::env::split_paths(&value).collect())
        .unwrap_or_default();
    let home = |rest: &str| var("HOME").map(|home| PathBuf::from(home).join(rest));
    if cfg!(target_os = "macos") {
        paths.extend(home(".lv2"));
        paths.extend(home("Library/Audio/Plug-Ins/LV2"));
        paths.push("/Library/Audio/Plug-Ins/LV2".into());
        paths.push("/usr/local/lib/lv2".into());
        paths.push("/usr/lib/lv2".into());
    } else if cfg!(windows) {
        paths.extend(var("APPDATA").map(|dir| PathBuf::from(dir).join("LV2")));
        paths.extend(var("COMMONPROGRAMFILES").map(|dir| PathBuf::from(dir).join("LV2")));
    } else {
        paths.extend(home(".lv2"));
        paths.push("/usr/local/lib/lv2".into());
        paths.push("/usr/lib/lv2".into());
        paths.push("/usr/local/lib64/lv2".into());
        paths.push("/usr/lib64/lv2".into());
    }
    let mut unique = Vec::new();
    for path in paths {
        if !unique.contains(&path) {
            unique.push(path);
        }
    }
    unique
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lv2_path_comes_first_then_the_standard_folders() {
        let joined = std::env::join_paths(["/opt/lv2", "/srv/lv2"]).unwrap();
        let paths = search_paths(|name| match name {
            "LV2_PATH" => Some(joined.clone()),
            "HOME" => Some("/home/me".into()),
            "APPDATA" => Some("C:/Users/me/AppData/Roaming".into()),
            _ => None,
        });
        assert_eq!(
            paths[..2],
            [PathBuf::from("/opt/lv2"), PathBuf::from("/srv/lv2")]
        );
        assert!(paths.len() > 2);
    }
}
