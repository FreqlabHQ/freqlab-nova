//! What a scan learns about a plugin.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// A plugin format this crate can host.
///
/// Exhaustive on purpose: hosts dispatch on it, and a new format should fail to compile
/// wherever one is missing rather than fall into a catch-all arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginFormat {
    /// CLAP (`.clap`).
    Clap,
    /// VST3 (`.vst3`).
    Vst3,
    /// Audio Unit v2 (macOS).
    Au,
    /// LV2 (`.lv2` bundles).
    Lv2,
}

impl PluginFormat {
    /// The format's display name: `"CLAP"`, `"VST3"`, `"AU"` or `"LV2"`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Clap => "CLAP",
            Self::Vst3 => "VST3",
            Self::Au => "AU",
            Self::Lv2 => "LV2",
        }
    }
}

/// The broad kind of plugin, from its CLAP features.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    /// Has the `instrument` feature.
    Instrument,
    /// Has the `audio-effect` feature and none of the others.
    Effect,
    /// Has the `note-effect` feature.
    NoteEffect,
    /// Has the `analyzer` feature.
    Analyzer,
    /// None of the above.
    Other,
}

/// A plugin's ports and capabilities, learnt by instantiating it during the scan.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PortSummary {
    /// Channels of each audio input port, main first.
    pub audio_inputs: Vec<u32>,
    /// Channels of each audio output port, main first.
    pub audio_outputs: Vec<u32>,
    /// Number of note (MIDI/event) input ports.
    pub note_inputs: u32,
    /// Number of note (MIDI/event) output ports.
    pub note_outputs: u32,
    /// The note dialects (`CLAP_NOTE_DIALECT_*`) any input note port takes, in every
    /// format: VST3's notes are CLAP's plus MIDI, an Audio Unit's MIDI (with MPE or MIDI
    /// 2.0 when it takes them), LV2's MIDI. 0 when unknown (a list scanned before they
    /// were known).
    #[serde(default)]
    pub note_dialects_in: u32,
    /// The note dialects any output note port sends.
    #[serde(default)]
    pub note_dialects_out: u32,
    /// Number of parameters.
    pub params: u32,
    /// Whether the plugin offers an editor.
    pub has_gui: bool,
    /// Whether the plugin can save and load state (always true for VST3).
    pub has_state: bool,
}

/// A plugin's note (MIDI) ports as they are now, and the note dialects
/// (`CLAP_NOTE_DIALECT_*`) any of them takes or sends, as [`PortSummary`] has them at scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NotePorts {
    /// Note input ports.
    pub inputs: u32,
    /// Note output ports.
    pub outputs: u32,
    /// The dialects the inputs take.
    pub dialects_in: u32,
    /// The dialects the outputs send.
    pub dialects_out: u32,
}

impl NotePorts {
    /// With MIDI 1.0 as the dialect each way a port goes (formats that carry it alone).
    pub(crate) fn midi(inputs: u32, outputs: u32) -> Self {
        let midi = |ports: u32| {
            if ports > 0 {
                clap_sys::ext::note_ports::CLAP_NOTE_DIALECT_MIDI
            } else {
                0
            }
        };
        Self {
            inputs,
            outputs,
            dialects_in: midi(inputs),
            dialects_out: midi(outputs),
        }
    }
}

/// One plugin in a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginDescription {
    /// The plugin's format.
    pub format: PluginFormat,
    /// The plugin's ID in its format: a CLAP ID (`com.vendor.plugin`), a VST3 class ID,
    /// or an AU's `type:subtype:manufacturer`.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Vendor (manufacturer) name.
    pub vendor: String,
    /// Version string as the plugin reports it; empty when it gives none.
    pub version: String,
    /// One-line description; empty when it gives none.
    pub description: String,
    /// Vendor or product website; empty when it gives none.
    pub url: String,
    /// Manual URL; empty when it gives none.
    pub manual_url: String,
    /// Support URL; empty when it gives none.
    pub support_url: String,
    /// Features, in CLAP's words whatever the format (`instrument`, `audio-effect`,
    /// `stereo`, `reverb`...).
    pub features: Vec<String>,
    /// The plugin's file or bundle.
    pub path: PathBuf,
    /// Position in the file's plugin factory.
    pub index: u32,
    /// The CLAP version the plugin was built against, `major.minor.revision`.
    pub clap_version: String,
    /// The file's modification time (seconds since the Unix epoch), to spot updates.
    pub modified: Option<u64>,
    /// Filled when the scan instantiated the plugin.
    pub ports: Option<PortSummary>,
}

impl PluginDescription {
    /// A unique, stable identifier across formats.
    pub fn identifier(&self) -> String {
        format!("{}:{}", self.format.name().to_ascii_lowercase(), self.id)
    }

    /// Whether [`features`](Self::features) contains `feature` exactly.
    pub fn has_feature(&self, feature: &str) -> bool {
        self.features.iter().any(|f| f == feature)
    }

    /// The broad kind of plugin, from the first of `instrument`, `note-effect`, `analyzer`
    /// and `audio-effect` it has.
    pub fn category(&self) -> Category {
        if self.has_feature("instrument") {
            Category::Instrument
        } else if self.has_feature("note-effect") {
            Category::NoteEffect
        } else if self.has_feature("analyzer") {
            Category::Analyzer
        } else if self.has_feature("audio-effect") {
            Category::Effect
        } else {
            Category::Other
        }
    }

    /// Whether [`category`](Self::category) is [`Category::Instrument`].
    pub fn is_instrument(&self) -> bool {
        self.category() == Category::Instrument
    }
}

/// A file's modification time in seconds since the Unix epoch. For a macOS bundle, the
/// newest of the bundle and its binary (installers often touch only one).
pub fn modified_time(path: &std::path::Path) -> Option<u64> {
    let seconds = |path: &std::path::Path| {
        std::fs::metadata(path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|elapsed| elapsed.as_secs())
    };
    let own = seconds(path);
    let binary = crate::library::binary_path(path)
        .ok()
        .filter(|binary| binary != path)
        .and_then(|binary| seconds(&binary));
    // `None` orders before any time: either one known is enough.
    own.max(binary)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn description(features: &[&str]) -> PluginDescription {
        PluginDescription {
            format: PluginFormat::Clap,
            id: "com.example.thing".into(),
            name: "Thing".into(),
            vendor: String::new(),
            version: String::new(),
            description: String::new(),
            url: String::new(),
            manual_url: String::new(),
            support_url: String::new(),
            features: features.iter().map(|f| f.to_string()).collect(),
            path: PathBuf::from("/x.clap"),
            index: 0,
            clap_version: "1.2.2".into(),
            modified: None,
            ports: None,
        }
    }

    #[test]
    fn the_category_comes_from_the_clap_features() {
        assert_eq!(
            description(&["instrument", "synthesizer"]).category(),
            Category::Instrument
        );
        assert_eq!(description(&["audio-effect"]).category(), Category::Effect);
        assert_eq!(
            description(&["note-effect"]).category(),
            Category::NoteEffect
        );
        assert_eq!(
            description(&["audio-effect", "analyzer"]).category(),
            Category::Analyzer
        );
        assert_eq!(description(&[]).category(), Category::Other);
        assert_eq!(description(&[]).identifier(), "clap:com.example.thing");
    }

    #[test]
    fn descriptions_round_trip_through_json() {
        let mut original = description(&["audio-effect"]);
        original.ports = Some(PortSummary {
            audio_inputs: vec![2],
            audio_outputs: vec![2, 2],
            note_inputs: 1,
            params: 3,
            has_state: true,
            ..PortSummary::default()
        });
        let json = serde_json::to_string(&original).unwrap();
        assert_eq!(
            serde_json::from_str::<PluginDescription>(&json).unwrap(),
            original
        );
    }
}
