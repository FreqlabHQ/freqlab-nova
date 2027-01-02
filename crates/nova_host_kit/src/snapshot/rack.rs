//! A rack's saved state with any number of slots (format version 2):
//!
//! ```text
//! b"NOVAHOST" | 2 | settings length | settings (JSON) | slot 1's state | slot 2's state | ...
//! ```
//!
//! The settings are the rack's (its chain, macros, latency, bypass, the product's extras)
//! and each slot's (its plugin, how it is hosted, its bypass and mix, and its state's
//! length, in the order the states follow). A version 1 state, one plugin's
//! ([`HostSnapshot`]), reads as one slot.

use serde::{Deserialize, Serialize};

use super::{
    HEADER, HostSettings, HostSnapshot, MAGIC, MAX_SETTINGS_BYTES, MAX_TEXT, PluginIdentity,
    SnapshotError, cut, saved_values,
};
use crate::binding::Bound;
use crate::macros::{MacroMapping, RememberedMapping};
use crate::matrix::ChannelMatrix;
use crate::midi_learn::MidiBinding;
use crate::plugin::{EditorWindow, Isolation};
use crate::slot::LatencyMode;
use crate::slot_graph::{MAX_SLOTS, SlotId, Step, Topology};

/// This format's version.
const VERSION: u32 = 2;

/// One slot's settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SlotSettings {
    /// The slot's place in the rack.
    pub id: SlotId,
    /// The hosted plugin, or the placeholder; `None` for an empty slot.
    pub plugin: Option<PluginIdentity>,
    /// Where it runs.
    pub isolation: Isolation,
    /// The user's input matrix; `None` for the default mix.
    pub input_matrix: Option<ChannelMatrix>,
    /// The user's output matrix; `None` for the default mix.
    pub output_matrix: Option<ChannelMatrix>,
    /// Reload the plugin when its bundle changes.
    pub watch: bool,
    /// Ignore a source asking to host another plugin.
    pub pinned: bool,
    /// Follow a source to another identity without asking.
    pub auto_follow: bool,
    /// The source and identity the slot follows ([`crate::binding`]).
    pub bound: Option<Bound>,
    /// The user bypassed this slot.
    pub bypass: bool,
    /// The user soloed this slot.
    pub solo: bool,
    /// The plugin's share of the slot's output, 0 to 1 ([`crate::slot::Slot::set_mix`]).
    /// One that wasn't a number when saved reads back as 1.
    #[serde(deserialize_with = "saved_mix")]
    pub mix: f32,
    /// How many bytes of the plugin's state follow the settings for this slot.
    pub state_length: u64,
}

impl Default for SlotSettings {
    fn default() -> Self {
        Self {
            id: SlotId::FIRST,
            plugin: None,
            isolation: Isolation::default(),
            input_matrix: None,
            output_matrix: None,
            watch: false,
            pinned: false,
            auto_follow: false,
            bound: None,
            bypass: false,
            solo: false,
            mix: 1.0,
            state_length: 0,
        }
    }
}

/// Reads a saved mix: JSON has no NaN, so one that wasn't a number was written as `null`,
/// which reads back as the plugin alone rather than making the state unreadable.
fn saved_mix<'de, D>(deserializer: D) -> Result<f32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<f32>::deserialize(deserializer)?.unwrap_or(1.0))
}

/// The rack's settings and its slots'.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RackSettings {
    /// The slots, as a chain with parallel splits.
    pub topology: Topology,
    /// The slot whose editor shows.
    pub selected: Option<SlotId>,
    /// Each slot, in the order their states follow.
    pub slots: Vec<SlotSettings>,
    /// Where a hosted editor shows when it can't be embedded.
    pub editor_window: EditorWindow,
    /// The macro bank's mappings (each names its slot).
    pub macros: Vec<MacroMapping>,
    /// Each macro's value, by index. One that wasn't a number when saved reads back as NaN.
    #[serde(deserialize_with = "saved_values")]
    pub macro_values: Vec<f64>,
    /// Other plugins' mappings, for a swap back ([`crate::macros::MappingMemory`]).
    pub remembered: Vec<RememberedMapping>,
    /// How latency is reported.
    pub latency: LatencyMode,
    /// The rack's own bypass parameter.
    pub bypass: bool,
    /// MIDI controllers bound to macros ([`crate::midi_learn`]).
    pub midi: Vec<MidiBinding>,
    /// Product-specific settings, kept as given.
    pub extra: serde_json::Value,
}

/// A rack's whole state: its settings and each slot's plugin state, byte for byte.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RackSnapshot {
    /// How the rack and its slots are set up.
    pub settings: RackSettings,
    /// Each slot's plugin state, in [`RackSettings::slots`]' order (empty for none).
    pub states: Vec<Vec<u8>>,
}

impl From<HostSnapshot> for RackSnapshot {
    /// A version 1 state: one slot, the first, with the one plugin.
    fn from(snapshot: HostSnapshot) -> Self {
        let HostSnapshot {
            settings,
            plugin_state,
        } = snapshot;
        let slot = SlotSettings {
            id: SlotId::FIRST,
            plugin: settings.plugin,
            isolation: settings.isolation,
            input_matrix: settings.input_matrix,
            output_matrix: settings.output_matrix,
            watch: settings.watch,
            pinned: settings.pinned,
            auto_follow: settings.auto_follow,
            bound: settings.bound,
            bypass: false,
            solo: false,
            mix: 1.0,
            state_length: plugin_state.len() as u64,
        };
        Self {
            settings: RackSettings {
                topology: single(SlotId::FIRST),
                selected: Some(SlotId::FIRST),
                slots: vec![slot],
                editor_window: settings.editor_window,
                macros: settings.macros,
                macro_values: settings.macro_values,
                remembered: settings.remembered,
                latency: settings.latency,
                bypass: settings.bypass,
                midi: Vec::new(),
                extra: settings.extra,
            },
            states: vec![plugin_state],
        }
    }
}

/// A chain of one slot.
fn single(id: SlotId) -> Topology {
    Topology::from_steps(vec![Step::Slot(id)]).unwrap_or_default()
}

impl RackSettings {
    /// Within the limits: at most [`MAX_SLOTS`] slots with IDs of their own, a chain that
    /// has each of them once (else all of them in a row), a selection among them, matrices
    /// that validate, a latency budget in range, and the lists and texts cut to size as
    /// [`HostSettings::sanitized`] cuts them.
    pub fn sanitized(mut self) -> Self {
        self.slots.truncate(MAX_SLOTS);
        let mut seen = Vec::new();
        self.slots.retain(|slot| {
            let fresh = !seen.contains(&slot.id);
            seen.push(slot.id);
            fresh
        });
        let ids: Vec<SlotId> = self.slots.iter().map(|slot| slot.id).collect();
        let whole = self.topology.check().is_ok()
            && self.topology.slots().count() == ids.len()
            && self.topology.slots().all(|id| ids.contains(&id));
        if !whole {
            self.topology = Topology::from_steps(ids.iter().copied().map(Step::Slot).collect())
                .unwrap_or_default();
        }
        if !self.selected.is_some_and(|id| ids.contains(&id)) {
            self.selected = ids.first().copied();
        }
        for slot in &mut self.slots {
            slot.input_matrix = slot.input_matrix.take().and_then(|m| m.validated().ok());
            slot.output_matrix = slot.output_matrix.take().and_then(|m| m.validated().ok());
            if !slot.mix.is_finite() {
                slot.mix = 1.0;
            }
            slot.mix = slot.mix.clamp(0.0, 1.0);
            if let Some(bound) = &mut slot.bound {
                cut(&mut bound.source, MAX_TEXT);
                cut(&mut bound.identity, MAX_TEXT);
            }
            if let Some(identity) = slot.plugin.take() {
                let settings = HostSettings {
                    plugin: Some(identity),
                    ..HostSettings::default()
                }
                .sanitized();
                slot.plugin = settings.plugin;
            }
        }
        // The macros, latency and remembered mappings as one plugin's settings have them.
        let shared = HostSettings {
            latency: self.latency,
            macros: std::mem::take(&mut self.macros),
            macro_values: std::mem::take(&mut self.macro_values),
            remembered: std::mem::take(&mut self.remembered),
            ..HostSettings::default()
        }
        .sanitized();
        self.latency = shared.latency;
        self.macros = shared.macros;
        self.macro_values = shared.macro_values;
        self.remembered = shared.remembered;
        self.midi.truncate(16 * 128);
        // A mapping to a slot the rack doesn't have drives nothing.
        self.macros.retain(|mapping| ids.contains(&mapping.slot));
        self
    }
}

/// The settings as JSON, within [`MAX_SETTINGS_BYTES`]: the oldest remembered mappings
/// go first, then the product's extras, then half the macro mappings at a time.
fn fitted(settings: &RackSettings) -> Vec<u8> {
    // Plain data with string keys: serialising can't fail.
    let to_json = |settings: &RackSettings| serde_json::to_vec(settings).unwrap_or_default();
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
    if !fits(&json) {
        log::warn!("rack state: the product's extra settings are not saved (too large)");
        trimmed.extra = serde_json::Value::Null;
        trimmed = trimmed.sanitized();
        json = to_json(&trimmed);
    }
    while !fits(&json) && !trimmed.macros.is_empty() {
        let keep = trimmed.macros.len() / 2;
        trimmed.macros.truncate(keep);
        json = to_json(&trimmed);
    }
    json
}

impl RackSnapshot {
    /// The selected slot (else the first) with the rack's settings, as one plugin's state:
    /// for a host with one slot. The other slots are left out.
    pub fn into_single(self) -> HostSnapshot {
        let Self {
            settings,
            mut states,
        } = self;
        let at = settings
            .selected
            .and_then(|id| settings.slots.iter().position(|slot| slot.id == id))
            .unwrap_or(0);
        let plugin_state = if at < states.len() {
            states.swap_remove(at)
        } else {
            Vec::new()
        };
        let slot = settings.slots.get(at).cloned().unwrap_or_default();
        HostSnapshot {
            settings: HostSettings {
                plugin: slot.plugin,
                isolation: slot.isolation,
                editor_window: settings.editor_window,
                input_matrix: slot.input_matrix,
                output_matrix: slot.output_matrix,
                macros: settings
                    .macros
                    .into_iter()
                    .filter(|mapping| mapping.slot == slot.id)
                    .collect(),
                macro_values: settings.macro_values,
                remembered: settings.remembered,
                latency: settings.latency,
                watch: slot.watch,
                pinned: slot.pinned,
                auto_follow: slot.auto_follow,
                bound: slot.bound,
                bypass: settings.bypass,
                extra: settings.extra,
            },
            plugin_state,
        }
    }

    /// The state's bytes, always ones [`decode`](Self::decode) accepts. Each slot's state
    /// length is written from [`states`](Self::states) (a slot without one has none).
    pub fn encode(&self) -> Vec<u8> {
        let mut settings = self.settings.clone();
        for (index, slot) in settings.slots.iter_mut().enumerate() {
            slot.state_length = self.states.get(index).map_or(0, |state| state.len() as u64);
        }
        let json = fitted(&settings);
        let states: usize = settings
            .slots
            .iter()
            .enumerate()
            .filter_map(|(index, _)| self.states.get(index))
            .map(Vec::len)
            .sum();
        let mut bytes = Vec::with_capacity(HEADER + json.len() + states);
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&VERSION.to_le_bytes());
        bytes.extend_from_slice(&(json.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&json);
        for (index, _) in settings.slots.iter().enumerate() {
            if let Some(state) = self.states.get(index) {
                bytes.extend_from_slice(state);
            }
        }
        bytes
    }

    /// Empty bytes are an empty rack; a version 1 state reads as one slot; anything else
    /// must be a version 2 state whose slots' states fit in its bytes.
    ///
    /// # Errors
    ///
    /// As [`HostSnapshot::decode`], and [`SnapshotError::Truncated`] when the slots' states
    /// don't fit in what follows the settings.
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
        if version < VERSION {
            return HostSnapshot::decode(bytes).map(Self::from);
        }
        if version > VERSION {
            return Err(SnapshotError::NewerVersion(version));
        }
        let length = word(MAGIC.len() + 4) as usize;
        if length > MAX_SETTINGS_BYTES {
            return Err(SnapshotError::Settings(format!(
                "{length} bytes of settings (at most {MAX_SETTINGS_BYTES})"
            )));
        }
        let json = bytes
            .get(HEADER..HEADER.saturating_add(length))
            .ok_or(SnapshotError::Truncated)?;
        let settings: RackSettings = serde_json::from_slice(json)
            .map_err(|error| SnapshotError::Settings(error.to_string()))?;
        // The states are read in the saved order, before any slot is dropped.
        let mut rest = &bytes[HEADER + length..];
        let mut states = Vec::with_capacity(settings.slots.len().min(MAX_SLOTS));
        for slot in settings.slots.iter().take(MAX_SLOTS) {
            let length = usize::try_from(slot.state_length)
                .ok()
                .filter(|length| *length <= rest.len())
                .ok_or(SnapshotError::Truncated)?;
            states.push((slot.id, rest[..length].to_vec()));
            rest = &rest[length..];
        }
        let settings = settings.sanitized();
        // The states of the slots that stayed, in their order.
        let states = settings
            .slots
            .iter()
            .map(|slot| {
                states
                    .iter()
                    .position(|(id, _)| *id == slot.id)
                    .map(|at| std::mem::take(&mut states[at].1))
                    .unwrap_or_default()
            })
            .collect();
        Ok(Self { settings, states })
    }
}

#[cfg(test)]
#[path = "rack_tests.rs"]
mod tests;
