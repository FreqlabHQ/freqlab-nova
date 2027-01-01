//! A hosting plugin's saved state: which plugin it hosts and how (identity, isolation,
//! channel mapping, macros, options), followed by the hosted plugin's own state.
//!
//! ```text
//! b"NOVAHOST" | version: u32 LE | settings length: u32 LE | settings (JSON) | hosted state
//! ```
//!
//! The hosted plugin's state is kept byte for byte, so the host never has to understand
//! it, and a session whose plugin is missing on this machine loads as a placeholder that
//! saves the same bytes again.
//!
//! A state comes from a project file, which may come from anyone: [`HostSnapshot::decode`]
//! bounds every size and drops what doesn't fit, and nothing in it is trusted to choose
//! what code runs (the rack loads only what a registered source resolves; see
//! `crate::trust`).

use std::path::PathBuf;

use nova_plugin_host::{PluginDescription, PluginFormat};
use serde::{Deserialize, Serialize};

use crate::binding::Bound;
use crate::macros::{MAX_REMEMBERED, MAX_REMEMBERED_MAPPINGS, MacroMapping, RememberedMapping};
use crate::matrix::ChannelMatrix;
use crate::plugin::{EditorWindow, Isolation};
use crate::slot::LatencyMode;

mod rack;

pub use rack::{RackSettings, RackSnapshot, SlotSettings};

const MAGIC: &[u8; 8] = b"NOVAHOST";
const VERSION: u32 = 1;
const HEADER: usize = MAGIC.len() + 4 + 4;

/// The largest settings block a state may carry (the JSON before the plugin's state).
pub const MAX_SETTINGS_BYTES: usize = 1 << 20;
/// The largest fixed latency budget: one second at 192 kHz. A larger one reads as exact.
pub const MAX_LATENCY_BUDGET: u32 = 192_000;
/// The most macro mappings and values a state keeps.
pub const MAX_MACROS: usize = 1024;
/// Text fields are cut to this many characters (paths to four times as many).
pub const MAX_TEXT: usize = 1024;

/// Which plugin: enough to find it again here, or on another machine by its ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginIdentity {
    /// Its format.
    pub format: PluginFormat,
    /// The plugin's ID in its format (a CLAP ID, a VST3 class ID, an AU's
    /// `type:subtype:manufacturer`).
    pub id: String,
    /// Its name, to show while it is missing.
    pub name: String,
    /// Its vendor, to show while it is missing.
    pub vendor: String,
    /// Its version, as its source named it.
    pub version: String,
    /// Its file or bundle on the machine that saved the state.
    pub path: PathBuf,
    /// The source it came from (a [`crate::source::PluginSource`] name).
    pub source: String,
}

impl PluginIdentity {
    /// The identity of `description` at `version`, from the source named `source`.
    pub fn of(description: &PluginDescription, version: &str, source: &str) -> Self {
        Self {
            format: description.format,
            id: description.id.clone(),
            name: description.name.clone(),
            vendor: description.vendor.clone(),
            version: version.to_owned(),
            path: description.path.clone(),
            source: source.to_owned(),
        }
    }

    /// `clap:com.vendor.plugin`, as [`PluginDescription::identifier`].
    pub fn identifier(&self) -> String {
        format!("{}:{}", self.format.name().to_ascii_lowercase(), self.id)
    }

    /// A description to load from when the plugin isn't in any source (its saved path).
    pub fn to_description(&self) -> PluginDescription {
        PluginDescription {
            format: self.format,
            id: self.id.clone(),
            name: self.name.clone(),
            vendor: self.vendor.clone(),
            version: self.version.clone(),
            description: String::new(),
            url: String::new(),
            manual_url: String::new(),
            support_url: String::new(),
            features: Vec::new(),
            path: self.path.clone(),
            index: 0,
            clap_version: String::new(),
            modified: None,
            ports: None,
        }
    }
}

/// Everything about the hosting except the hosted plugin's own state.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HostSettings {
    /// The hosted plugin, or the placeholder; `None` for an empty host.
    pub plugin: Option<PluginIdentity>,
    /// Where it runs.
    pub isolation: Isolation,
    /// Where its editor shows when it can't be embedded.
    pub editor_window: EditorWindow,
    /// The user's input matrix; `None` for the default mix.
    pub input_matrix: Option<ChannelMatrix>,
    /// The user's output matrix; `None` for the default mix.
    pub output_matrix: Option<ChannelMatrix>,
    /// The macro bank's mappings.
    pub macros: Vec<MacroMapping>,
    /// Each macro's value, by index. One that wasn't a number when saved reads back as NaN.
    #[serde(deserialize_with = "saved_values")]
    pub macro_values: Vec<f64>,
    /// Other plugins' mappings, for a swap back ([`crate::macros::MappingMemory`]).
    pub remembered: Vec<RememberedMapping>,
    /// How latency is reported.
    pub latency: LatencyMode,
    /// Reload the plugin when its bundle changes.
    pub watch: bool,
    /// Ignore a source asking to host another plugin.
    pub pinned: bool,
    /// Follow a source to another identity without asking.
    pub auto_follow: bool,
    /// The source and identity the slot follows ([`crate::binding`]).
    pub bound: Option<Bound>,
    /// The hosting plugin's own bypass parameter.
    pub bypass: bool,
    /// Product-specific settings, kept as given.
    pub extra: serde_json::Value,
}

/// Reads a list of saved values. JSON has no NaN, so a value that wasn't a number was
/// written as `null`; it reads back as NaN, which every reader of these lists skips,
/// rather than making the whole state unreadable.
pub(crate) fn saved_values<'de, D>(deserializer: D) -> Result<Vec<f64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let values = Vec::<Option<f64>>::deserialize(deserializer)?;
    Ok(values
        .into_iter()
        .map(|value| value.unwrap_or(f64::NAN))
        .collect())
}

fn cut(text: &mut String, limit: usize) {
    if let Some((index, _)) = text.char_indices().nth(limit) {
        text.truncate(index);
    }
}

/// At most `limit` mappings, for macros inside the bank's limit, with cut names and only
/// finite ranges. `values`, one per mapping in the same order, lose the values of the
/// mappings that go, so each one left stays with its mapping.
fn sanitize_mappings(mappings: &mut Vec<MacroMapping>, values: &mut Vec<f64>, limit: usize) {
    /// Keeps the items whose position is marked; those past the marks go.
    fn retain_marked<T>(items: &mut Vec<T>, keep: &[bool]) {
        let mut keep = keep.iter();
        items.retain(|_| keep.next().is_some_and(|keep| *keep));
    }
    let keep: Vec<bool> = mappings
        .iter()
        .enumerate()
        .map(|(position, mapping)| position < limit && mapping.index < MAX_MACROS)
        .collect();
    retain_marked(values, &keep);
    retain_marked(mappings, &keep);
    for mapping in mappings {
        cut(&mut mapping.name, MAX_TEXT);
        if mapping
            .range
            .is_some_and(|[min, max]| !min.is_finite() || !max.is_finite())
        {
            mapping.range = None;
        }
    }
}

impl HostSettings {
    /// Within the limits: matrices that don't validate dropped, an oversized latency
    /// budget made exact, macro lists and texts cut to size.
    pub fn sanitized(mut self) -> Self {
        self.input_matrix = self.input_matrix.and_then(|m| m.validated().ok());
        self.output_matrix = self.output_matrix.and_then(|m| m.validated().ok());
        if let LatencyMode::Fixed { samples } = self.latency
            && samples > MAX_LATENCY_BUDGET
        {
            self.latency = LatencyMode::Exact;
        }
        // The bank's values are one per macro, not per mapping: nothing to keep in step.
        sanitize_mappings(&mut self.macros, &mut Vec::new(), MAX_MACROS);
        self.macro_values.truncate(MAX_MACROS);
        self.remembered.truncate(MAX_REMEMBERED);
        let mut budget = MAX_REMEMBERED_MAPPINGS;
        for entry in &mut self.remembered {
            cut(&mut entry.key, MAX_TEXT);
            sanitize_mappings(&mut entry.mappings, &mut entry.values, budget);
            budget -= entry.mappings.len();
        }
        if let Some(bound) = &mut self.bound {
            cut(&mut bound.source, MAX_TEXT);
            cut(&mut bound.identity, MAX_TEXT);
        }
        if let Some(identity) = &mut self.plugin {
            for text in [
                &mut identity.id,
                &mut identity.name,
                &mut identity.vendor,
                &mut identity.version,
                &mut identity.source,
            ] {
                cut(text, MAX_TEXT);
            }
            if identity.path.as_os_str().len() > MAX_TEXT * 4 {
                identity.path = PathBuf::new();
            }
        }
        self
    }
}

/// The settings as JSON, within [`MAX_SETTINGS_BYTES`] (see [`HostSnapshot::encode`]).
fn fitted_settings(settings: &HostSettings) -> Vec<u8> {
    // Plain data with string keys: serialising can't fail.
    let to_json = |settings: &HostSettings| serde_json::to_vec(settings).unwrap_or_default();
    let fits = |json: &Vec<u8>| json.len() <= MAX_SETTINGS_BYTES;
    let mut json = to_json(settings);
    if fits(&json) {
        return json;
    }
    let mut trimmed = settings.clone();
    while !fits(&json) && !trimmed.remembered.is_empty() {
        trimmed.remembered.remove(0);
        json = to_json(&trimmed);
    }
    if fits(&json) {
        return json;
    }
    log::warn!(
        "host state: {} bytes of settings (at most {MAX_SETTINGS_BYTES}); the product's \
         extra settings are not saved",
        json.len()
    );
    trimmed.extra = serde_json::Value::Null;
    trimmed = trimmed.sanitized();
    json = to_json(&trimmed);
    // What remains has fixed limits, apart from the mappings' names.
    while !fits(&json) && !trimmed.macros.is_empty() {
        let keep = trimmed.macros.len() / 2;
        trimmed.macros.truncate(keep);
        json = to_json(&trimmed);
    }
    json
}

/// A hosting plugin's whole state: [`encode`](Self::encode) and [`decode`](Self::decode)
/// convert it to and from the bytes its host saves.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HostSnapshot {
    /// How the plugin is hosted.
    pub settings: HostSettings,
    /// The hosted plugin's own state, byte for byte (empty when there is none).
    pub plugin_state: Vec<u8>,
}

/// Why a state blob was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SnapshotError {
    /// The bytes don't start with a host state's header.
    NotHostState,
    /// A later build wrote it, in this format version.
    NewerVersion(u32),
    /// The bytes end inside the settings.
    Truncated,
    /// The settings are too long or aren't valid JSON of their shape.
    Settings(String),
}

impl std::fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotHostState => f.write_str("not a Nova host state"),
            Self::NewerVersion(version) => {
                write!(
                    f,
                    "host state version {version} is newer than this build reads"
                )
            }
            Self::Truncated => f.write_str("the state ends inside its settings"),
            Self::Settings(error) => write!(f, "the state's settings don't read: {error}"),
        }
    }
}

impl std::error::Error for SnapshotError {}

impl HostSnapshot {
    /// The state's bytes, always ones [`decode`](Self::decode) accepts. Settings larger
    /// than it reads give way in this order until they fit: remembered mappings, oldest
    /// first; the product's `extra`; then everything past [`HostSettings::sanitized`]'s
    /// limits and the macro mappings.
    pub fn encode(&self) -> Vec<u8> {
        let settings = fitted_settings(&self.settings);
        let mut bytes = Vec::with_capacity(HEADER + settings.len() + self.plugin_state.len());
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&VERSION.to_le_bytes());
        bytes.extend_from_slice(&(settings.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&settings);
        bytes.extend_from_slice(&self.plugin_state);
        bytes
    }

    /// Empty bytes are an empty host; anything else must be a host state this build reads.
    ///
    /// # Errors
    ///
    /// [`SnapshotError::NotHostState`] for bytes that aren't a host state,
    /// [`SnapshotError::NewerVersion`] for one a later build wrote,
    /// [`SnapshotError::Truncated`] for one that ends inside its settings, and
    /// [`SnapshotError::Settings`] for settings that are too long or don't read.
    pub fn decode(bytes: &[u8]) -> Result<Self, SnapshotError> {
        if bytes.is_empty() {
            return Ok(Self::default());
        }
        if bytes.len() < HEADER || &bytes[..MAGIC.len()] != MAGIC {
            return Err(SnapshotError::NotHostState);
        }
        let word = |at: usize| {
            u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
        };
        let version = word(MAGIC.len());
        if version > VERSION {
            return Err(SnapshotError::NewerVersion(version));
        }
        let length = word(MAGIC.len() + 4) as usize;
        if length > MAX_SETTINGS_BYTES {
            return Err(SnapshotError::Settings(format!(
                "{length} bytes of settings (at most {MAX_SETTINGS_BYTES})"
            )));
        }
        let settings = bytes
            .get(HEADER..HEADER.saturating_add(length))
            .ok_or(SnapshotError::Truncated)?;
        let settings: HostSettings = serde_json::from_slice(settings)
            .map_err(|error| SnapshotError::Settings(error.to_string()))?;
        Ok(Self {
            settings: settings.sanitized(),
            plugin_state: bytes[HEADER + length..].to_vec(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slot_graph::SlotId;

    fn snapshot() -> HostSnapshot {
        HostSnapshot {
            settings: HostSettings {
                plugin: Some(PluginIdentity {
                    format: PluginFormat::Vst3,
                    id: "ABCD".into(),
                    name: "Verb".into(),
                    vendor: "Acme".into(),
                    version: "1.2".into(),
                    path: "/Library/Audio/Plug-Ins/VST3/Verb.vst3".into(),
                    source: "Installed".into(),
                }),
                isolation: Isolation::InProcess,
                editor_window: EditorWindow::Separate,
                input_matrix: Some(ChannelMatrix::adapt(2, 1).unwrap()),
                macros: vec![MacroMapping {
                    slot: SlotId::FIRST,
                    index: 3,
                    param_id: 7,
                    name: "Mix".into(),
                    range: Some([0.0, 100.0]),
                    stepped: false,
                    enumerated: false,
                }],
                remembered: vec![RememberedMapping {
                    key: "clap:com.acme.other".into(),
                    mappings: vec![MacroMapping {
                        slot: SlotId::FIRST,
                        index: 0,
                        param_id: 2,
                        name: "Room".into(),
                        range: None,
                        stepped: true,
                        enumerated: true,
                    }],
                    values: vec![0.75],
                }],
                macro_values: vec![0.5, 0.25],
                latency: LatencyMode::Fixed { samples: 512 },
                watch: true,
                auto_follow: true,
                bound: Some(Bound {
                    source: "Studio".into(),
                    identity: "project-7".into(),
                }),
                extra: serde_json::json!({ "badge": "Trial" }),
                ..HostSettings::default()
            },
            plugin_state: vec![0, 1, 2, 255],
        }
    }

    #[test]
    fn a_snapshot_round_trips_with_the_plugin_state_untouched() {
        let state = snapshot();
        assert_eq!(HostSnapshot::decode(&state.encode()).unwrap(), state);
        assert_eq!(HostSnapshot::decode(&[]).unwrap(), HostSnapshot::default());
        assert_eq!(
            state.settings.plugin.as_ref().unwrap().identifier(),
            "vst3:ABCD"
        );
    }

    #[test]
    fn settings_saved_before_the_editor_window_choice_read_back_attached() {
        let saved: HostSettings =
            serde_json::from_str(r#"{ "isolation": "out-of-process", "pinned": true }"#).unwrap();
        assert_eq!(saved.editor_window, EditorWindow::Attached);
        assert!(saved.pinned);
    }

    #[test]
    fn oversized_settings_are_cut_to_the_limits() {
        let mut state = snapshot();
        state.settings.latency = LatencyMode::Fixed { samples: u32::MAX };
        state.settings.macros = (0..5000)
            .map(|index| MacroMapping {
                slot: SlotId::FIRST,
                index,
                param_id: 1,
                name: "x".repeat(5000),
                range: Some([f64::NEG_INFINITY, 1.0]),
                stepped: false,
                enumerated: false,
            })
            .collect();
        state.settings.remembered = (0..100)
            .map(|n| RememberedMapping {
                key: format!("plugin {n}"),
                mappings: state.settings.macros[..100].to_vec(),
                values: vec![0.5; 500],
            })
            .collect();
        state.settings.macro_values = vec![0.5; 5000];
        state.settings.plugin.as_mut().unwrap().name = "n".repeat(100_000);
        // Past the 1 MiB settings limit as JSON, so applied to the settings directly (decode
        // runs the same function on what it reads).
        let decoded = state.settings.sanitized();
        assert_eq!(decoded.latency, LatencyMode::Exact);
        assert_eq!(decoded.macros.len(), MAX_MACROS);
        assert!(decoded.macros.iter().all(|m| m.name.len() == MAX_TEXT));
        assert!(decoded.macros.iter().all(|m| m.range.is_none()));
        assert!(decoded.remembered.len() <= MAX_REMEMBERED);
        let remembered: usize = decoded.remembered.iter().map(|e| e.mappings.len()).sum();
        assert!(remembered <= MAX_REMEMBERED_MAPPINGS);
        assert!(
            decoded
                .remembered
                .iter()
                .all(|e| e.values.len() <= e.mappings.len())
        );
        assert_eq!(decoded.macro_values.len(), MAX_MACROS);
        assert_eq!(decoded.plugin.unwrap().name.len(), MAX_TEXT);
        // A settings length past the limit is refused before anything is read.
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(
            HostSnapshot::decode(&bytes),
            Err(SnapshotError::Settings(_))
        ));
    }

    #[test]
    fn a_remembered_mapping_that_is_dropped_takes_its_value_with_it() {
        let mapping = |index| MacroMapping {
            slot: SlotId::FIRST,
            index,
            param_id: index as u32,
            name: String::new(),
            range: None,
            stepped: false,
            enumerated: false,
        };
        let mut state = snapshot();
        state.settings.remembered = vec![RememberedMapping {
            key: "plugin".into(),
            // The second names a macro no bank has.
            mappings: vec![mapping(0), mapping(MAX_MACROS), mapping(1)],
            values: vec![0.1, 0.2, 0.3, 0.4],
        }];
        let decoded = state.settings.sanitized();
        let entry = &decoded.remembered[0];
        let indices: Vec<usize> = entry.mappings.iter().map(|m| m.index).collect();
        assert_eq!(indices, [0, 1]);
        assert_eq!(
            entry.values,
            [0.1, 0.3],
            "each value still beside its mapping"
        );
    }

    #[test]
    fn remembered_mappings_give_way_so_a_saved_state_always_reads_back() {
        let mut state = snapshot();
        let long = MacroMapping {
            slot: SlotId::FIRST,
            index: 0,
            param_id: 1,
            name: "n".repeat(MAX_TEXT),
            range: None,
            stepped: false,
            enumerated: false,
        };
        state.settings.remembered = (0..MAX_REMEMBERED)
            .map(|n| RememberedMapping {
                key: format!("plugin {n}"),
                mappings: vec![long.clone(); MAX_REMEMBERED_MAPPINGS / MAX_REMEMBERED],
                values: vec![0.5; MAX_REMEMBERED_MAPPINGS / MAX_REMEMBERED],
            })
            .collect();
        let decoded = HostSnapshot::decode(&state.encode()).unwrap();
        assert!(decoded.settings.remembered.len() < MAX_REMEMBERED);
        assert_eq!(
            decoded.settings.remembered.last().unwrap().key,
            format!("plugin {}", MAX_REMEMBERED - 1),
            "the most recent are kept"
        );
    }

    /// A hosted plugin under development may report a value that isn't a number; JSON
    /// writes it as `null`, which must not make the project's state unreadable.
    #[test]
    fn a_state_holding_any_value_reads_back() {
        let odd = [
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::MAX,
            f64::MIN_POSITIVE,
            -0.0,
            1e-320,
        ];
        let mut seed: u64 = 0x0dd_ba11;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for case in 0..2000 {
            let mut value = || match next() % 3 {
                0 => odd[(next() % odd.len() as u64) as usize],
                _ => f64::from_bits(next()),
            };
            let mut state = snapshot();
            state.settings.macro_values = (0..case % 7).map(|_| value()).collect();
            state.settings.remembered[0].values = vec![value()];
            let decoded = HostSnapshot::decode(&state.encode())
                .unwrap_or_else(|error| panic!("{:?}: {error}", state.settings.macro_values));
            assert_eq!(decoded.plugin_state, state.plugin_state);
            for (saved, read) in state
                .settings
                .macro_values
                .iter()
                .zip(&decoded.settings.macro_values)
            {
                assert!(if saved.is_finite() {
                    read == saved
                } else {
                    read.is_nan()
                });
            }
        }
        // Settings bytes holding `null` values load too.
        let settings = br#"{"macroValues":[0.5,null],"remembered":[{"key":"k","values":[null]}]}"#;
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&(settings.len() as u32).to_le_bytes());
        bytes.extend_from_slice(settings);
        let decoded = HostSnapshot::decode(&bytes).unwrap().settings;
        assert_eq!(decoded.macro_values[0], 0.5);
        assert!(decoded.macro_values[1].is_nan());
    }

    #[test]
    fn settings_of_any_size_encode_to_a_state_that_reads_back() {
        let mut state = snapshot();
        state.settings.extra = serde_json::json!({ "blob": "x".repeat(2 * MAX_SETTINGS_BYTES) });
        let decoded = HostSnapshot::decode(&state.encode()).unwrap();
        assert_eq!(decoded.settings.extra, serde_json::Value::Null);
        assert_eq!(decoded.settings.plugin, state.settings.plugin);
        assert_eq!(decoded.settings.macros, state.settings.macros);
        assert_eq!(decoded.plugin_state, state.plugin_state);

        // Names a JSON string escapes to six bytes a character.
        state.settings.extra = serde_json::Value::Null;
        state.settings.macros = (0..MAX_MACROS)
            .map(|index| MacroMapping {
                slot: SlotId::FIRST,
                index,
                param_id: 1,
                name: "\u{1}".repeat(MAX_TEXT),
                range: None,
                stepped: false,
                enumerated: false,
            })
            .collect();
        let decoded = HostSnapshot::decode(&state.encode()).unwrap();
        assert!(!decoded.settings.macros.is_empty());
        assert_eq!(decoded.settings.plugin, state.settings.plugin);
    }

    /// Seeded damage (flipped bytes, cut short, random lengths and garbage) never panics,
    /// and whatever decodes is within the limits.
    #[test]
    fn damaged_states_never_panic() {
        let good = snapshot().encode();
        let mut seed: u64 = 0x005e_ed0f_ca11_ab1e;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for case in 0..4000 {
            let mut bytes = good.clone();
            match case % 4 {
                0 => {
                    for _ in 0..1 + next() % 8 {
                        let at = (next() as usize) % bytes.len();
                        bytes[at] ^= 1 << (next() % 8);
                    }
                }
                1 => bytes.truncate((next() as usize) % bytes.len()),
                2 => {
                    let length = (next() as u32).to_le_bytes();
                    bytes[12..16].copy_from_slice(&length);
                }
                _ => {
                    let len = (next() % 512) as usize;
                    bytes = MAGIC.to_vec();
                    bytes.extend((0..len).map(|_| next() as u8));
                }
            }
            if let Ok(decoded) = HostSnapshot::decode(&bytes) {
                let settings = decoded.settings;
                assert!(settings.macros.len() <= MAX_MACROS);
                assert!(settings.macro_values.len() <= MAX_MACROS);
                assert!(settings.remembered.len() <= MAX_REMEMBERED);
                if let LatencyMode::Fixed { samples } = settings.latency {
                    assert!(samples <= MAX_LATENCY_BUDGET);
                }
                for matrix in [settings.input_matrix, settings.output_matrix]
                    .into_iter()
                    .flatten()
                {
                    assert!(matrix.inputs() <= crate::matrix::MAX_MATRIX_CHANNELS);
                }
            }
        }
    }

    #[test]
    fn the_widest_matrices_fit_the_settings() {
        // Every cell an awkward gain, so the JSON is as long as a matrix's can be.
        let wide = crate::matrix::MAX_MATRIX_CHANNELS;
        let mut matrix = ChannelMatrix::zeros(wide, wide).unwrap();
        for input in 0..wide {
            for output in 0..wide {
                matrix.set(input, output, -0.123_456_79).unwrap();
            }
        }
        let mut state = snapshot();
        state.settings.input_matrix = Some(matrix.clone());
        state.settings.output_matrix = Some(matrix.clone());
        let decoded = HostSnapshot::decode(&state.encode()).unwrap();
        assert_eq!(decoded.settings.input_matrix, Some(matrix.clone()));
        assert_eq!(decoded.settings.output_matrix, Some(matrix));
    }

    #[test]
    fn bad_states_are_refused_and_bad_matrices_dropped() {
        assert_eq!(
            HostSnapshot::decode(b"NOVARACK\x01\0\0\0"),
            Err(SnapshotError::NotHostState)
        );
        let mut future = snapshot().encode();
        future[8] = 9;
        assert_eq!(
            HostSnapshot::decode(&future),
            Err(SnapshotError::NewerVersion(9))
        );
        let mut truncated = snapshot().encode();
        truncated.truncate(HEADER + 5);
        assert_eq!(
            HostSnapshot::decode(&truncated),
            Err(SnapshotError::Truncated)
        );
        let settings = br#"{"inputMatrix":{"inputs":2,"outputs":2,"gains":[1]}}"#;
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&(settings.len() as u32).to_le_bytes());
        bytes.extend_from_slice(settings);
        let decoded = HostSnapshot::decode(&bytes).unwrap();
        assert_eq!(decoded.settings.input_matrix, None);
    }
}
