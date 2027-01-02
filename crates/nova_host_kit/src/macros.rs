//! A fixed bank of macro parameters a hosting plugin shows its own host, each mapped to a
//! parameter of whatever plugin it hosts.
//!
//! The bank's host IDs never change (they come from the hosting plugin's `params.lock`), so
//! a DAW's automation of "Macro 3" survives swapping the hosted plugin for another or
//! reloading a new build of it: only the macro's name and target change.
//!
//! After a new build, [`MacroBank::rebind`] finds each target again with
//! [`crate::rematch`] (never by ID alone), carries values in plain units across range
//! changes, and flags what it couldn't decide instead of retargeting it.
//! [`MacroBank::adopt_new`] gives parameters the build added the free macros, and a removed
//! parameter's macro stays reserved, inactive, in case it comes back. A
//! [`MappingMemory`] keeps each hosted plugin's mapping, so swapping A → B → A gives A its
//! own mapping back.
//!
//! With several hosted plugins ([`crate::slot_graph`]), each target names its slot: the
//! operations about one plugin (mapping, rebinding, following it) take the slot and touch
//! only its macros, and one bank serves them all.

use std::collections::HashSet;

use nova_plugin_host::ParamInfo;
use serde::{Deserialize, Serialize};

use crate::rematch::{Ambiguity, MappingHint, Matched, ParamShape, carry, rematch};
use crate::slot_graph::SlotId;

/// Why a macro needs the user's attention after a rebind.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum MacroFlag {
    /// The matcher couldn't decide which parameter this is now. The mapping is kept but
    /// drives nothing until the user accepts a candidate or maps it by hand.
    Ambiguous {
        /// Why the matcher couldn't decide.
        why: Ambiguity,
        /// The parameters it might be, likeliest first.
        candidates: Vec<Candidate>,
    },
    /// The parameter's range changed and the macro's plain value didn't fit: it was
    /// clamped (`from` → `to`, plain units).
    Clamped {
        /// The macro's plain value before.
        from: f64,
        /// The plain value it was clamped to.
        to: f64,
    },
}

/// A parameter the user may accept for an ambiguous macro.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    /// The hosted parameter's ID.
    pub param_id: u32,
    /// Its name.
    pub name: String,
}

/// The hosted parameter a macro drives.
#[derive(Debug, Clone, PartialEq)]
pub struct MacroTarget {
    /// Whose plugin it is.
    pub slot: SlotId,
    /// The parameter as last matched (its ID, name, range and type).
    pub shape: ParamShape,
    /// False while the hosted plugin has no parameter like it (removed, or ambiguous): the
    /// mapping is kept, the macro does nothing, and it comes back if the parameter does.
    pub present: bool,
    /// Why the user should look at this mapping, if they should.
    pub flag: Option<MacroFlag>,
}

impl MacroTarget {
    /// A present, unflagged target for `info`, of `slot`'s plugin.
    pub fn from_param(slot: SlotId, info: &ParamInfo) -> Self {
        Self {
            slot,
            shape: ParamShape::of(info),
            present: true,
            flag: None,
        }
    }

    /// The hosted parameter's ID, as last matched.
    pub fn param_id(&self) -> u32 {
        self.shape.id
    }

    /// The hosted parameter's name, as last matched.
    pub fn name(&self) -> &str {
        &self.shape.name
    }
}

/// One macro: its permanent host ID, its value and its target.
#[derive(Debug, Clone, PartialEq)]
pub struct MacroSlot {
    /// The ID the hosting plugin's own host knows the macro by; never changes.
    pub host_id: u32,
    /// 0..1.
    pub value: f64,
    /// The hosted parameter it drives; `None` when unmapped.
    pub target: Option<MacroTarget>,
}

/// A saved mapping (the hosting plugin's state). The range and type let a rebind after a
/// session load tell a rename from a reused ID.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MacroMapping {
    /// The macro's position in the bank.
    pub index: usize,
    /// Whose plugin's parameter it is; the one slot in states from before there were
    /// several.
    #[serde(default = "SlotId::first")]
    pub slot: SlotId,
    /// The hosted parameter's ID.
    pub param_id: u32,
    /// The hosted parameter's name.
    pub name: String,
    /// `[min, max]`; absent in older saved states.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<[f64; 2]>,
    /// The parameter takes whole steps only.
    #[serde(default)]
    pub stepped: bool,
    /// Its steps are named choices.
    #[serde(default)]
    pub enumerated: bool,
}

impl MacroMapping {
    fn shape(&self) -> ParamShape {
        // An unknown range never matches another, so a rename can't be confirmed (it is
        // asked instead), and values carry as they are.
        let [min, max] = self.range.unwrap_or([f64::NAN, f64::NAN]);
        ParamShape {
            id: self.param_id,
            name: self.name.clone(),
            min,
            max,
            stepped: self.stepped,
            enumerated: self.enumerated,
        }
    }
}

/// What [`MacroBank::rebind`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RebindReport {
    /// Same ID and name, or named by the source's hint.
    pub kept: usize,
    /// Found under a new ID by name.
    pub renumbered: usize,
    /// The same ID renamed, with the same type and range.
    pub renamed: usize,
    /// Undecided: kept inactive and flagged.
    pub ambiguous: usize,
    /// Gone from the build: kept inactive (reserved).
    pub missing: usize,
    /// Values that didn't fit a changed range: clamped and flagged.
    pub clamped: usize,
}

/// Why [`MacroBank::accept`] couldn't settle a macro (each holds the macro's index).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AcceptError {
    /// The bank has no macro at that index.
    NoMacro(usize),
    /// The macro isn't mapped to a parameter.
    Unmapped(usize),
    /// The parameter the matcher suggested isn't in the plugin any more; the macro stays
    /// flagged.
    CandidateGone(usize),
}

impl std::fmt::Display for AcceptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoMacro(index) => write!(f, "no macro {}", index + 1),
            Self::Unmapped(index) => write!(f, "macro {} isn't mapped", index + 1),
            Self::CandidateGone(index) => write!(
                f,
                "macro {}'s suggested parameter isn't in the plugin any more",
                index + 1
            ),
        }
    }
}

impl std::error::Error for AcceptError {}

/// The bank. Its length is fixed when created.
#[derive(Debug, Clone, PartialEq)]
pub struct MacroBank {
    slots: Vec<MacroSlot>,
}

/// Whether a hosted parameter can sensibly be driven by a macro.
pub fn is_mappable(info: &ParamInfo) -> bool {
    !info.is_hidden() && !info.is_read_only() && info.max > info.min
}

/// Where a macro starts, and its host parameter's default: mid-range.
pub(crate) const MACRO_DEFAULT: f64 = 0.5;

impl MacroBank {
    /// One macro per host ID, in order, all mid-range and unmapped.
    pub fn new(host_ids: &[u32]) -> Self {
        Self {
            slots: host_ids
                .iter()
                .map(|&host_id| MacroSlot {
                    host_id,
                    value: MACRO_DEFAULT,
                    target: None,
                })
                .collect(),
        }
    }

    /// How many macros the bank has.
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// The bank has no macros.
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Every macro, in order.
    pub fn slots(&self) -> &[MacroSlot] {
        &self.slots
    }

    /// The macro at `index`, if the bank has one.
    pub fn slot(&self, index: usize) -> Option<&MacroSlot> {
        self.slots.get(index)
    }

    /// The macro with this host ID.
    pub fn index_of(&self, host_id: u32) -> Option<usize> {
        self.slots.iter().position(|slot| slot.host_id == host_id)
    }

    /// The name hosts show: `"3: Cutoff"` when mapped, `"Macro 3"` when not.
    pub fn name(&self, index: usize) -> String {
        self.name_with(index, |_| None)
    }

    /// [`name`](Self::name), with whose plugin it is when the macros drive the parameters
    /// of more than one slot: `"3: Cutoff (Serum)"`. `label` names a slot.
    pub fn name_with(&self, index: usize, label: impl Fn(SlotId) -> Option<String>) -> String {
        let Some(target) = self
            .slots
            .get(index)
            .and_then(|slot| slot.target.as_ref())
            .filter(|target| target.present)
        else {
            return format!("Macro {}", index + 1);
        };
        let mut slots = self
            .slots
            .iter()
            .filter_map(|slot| slot.target.as_ref())
            .filter(|target| target.present)
            .map(|target| target.slot);
        let first = slots.next();
        let several = slots.any(|slot| Some(slot) != first);
        match label(target.slot).filter(|_| several) {
            Some(label) => format!("{}: {} ({label})", index + 1, target.name()),
            None => format!("{}: {}", index + 1, target.name()),
        }
    }

    /// Macros flagged for the user, with their flags.
    pub fn flagged(&self) -> impl Iterator<Item = (usize, &MacroFlag)> {
        self.slots.iter().enumerate().filter_map(|(index, slot)| {
            let flag = slot.target.as_ref()?.flag.as_ref()?;
            Some((index, flag))
        })
    }

    /// Sets a macro's value (from the host); returns the slot, the hosted parameter and its
    /// plain value to send, if the macro is mapped to a present parameter. A value that
    /// isn't a number is ignored.
    pub fn set_value(&mut self, index: usize, normalized: f64) -> Option<(SlotId, u32, f64)> {
        let slot = self.slots.get_mut(index)?;
        if !normalized.is_finite() {
            return None;
        }
        slot.value = normalized.clamp(0.0, 1.0);
        let target = slot.target.as_ref().filter(|target| target.present)?;
        Some((
            target.slot,
            target.param_id(),
            target.shape.to_plain(slot.value),
        ))
    }

    /// The macros mapped to `param_id` of `slot_id`'s plugin, while it has that parameter.
    pub fn following(&self, slot_id: SlotId, param_id: u32) -> impl Iterator<Item = usize> + '_ {
        self.slots
            .iter()
            .enumerate()
            .filter_map(move |(index, slot)| {
                slot.target
                    .as_ref()
                    .is_some_and(|t| t.present && t.slot == slot_id && t.param_id() == param_id)
                    .then_some(index)
            })
    }

    /// `slot`'s plugin changed a parameter by itself (its editor, a preset): the macros
    /// mapped to it follow. Returns their indices and new values, for the host to be told.
    /// A value that isn't a number (a plugin under development may send one) moves nothing.
    pub fn follow_hosted(
        &mut self,
        slot_id: SlotId,
        param_id: u32,
        plain: f64,
    ) -> Vec<(usize, f64)> {
        let mut changed = Vec::new();
        if !plain.is_finite() {
            return changed;
        }
        for (index, slot) in self.slots.iter_mut().enumerate() {
            if let Some(target) = slot
                .target
                .as_ref()
                .filter(|t| t.present && t.slot == slot_id && t.param_id() == param_id)
            {
                let value = target.shape.to_normalized(plain);
                if value != slot.value {
                    slot.value = value;
                    changed.push((index, value));
                }
            }
        }
        changed
    }

    /// Maps macro `index` to `param` of `slot_id`'s plugin, taking the parameter's current
    /// value so nothing jumps. False for an index outside the bank.
    pub fn map(
        &mut self,
        index: usize,
        slot_id: SlotId,
        param: &ParamInfo,
        current: Option<f64>,
    ) -> bool {
        let Some(slot) = self.slots.get_mut(index) else {
            return false;
        };
        let target = MacroTarget::from_param(slot_id, param);
        if let Some(plain) = current.filter(|plain| plain.is_finite()) {
            slot.value = target.shape.to_normalized(plain);
        }
        slot.target = Some(target);
        true
    }

    /// Unmaps macro `index`, keeping its value; nothing for an index outside the bank.
    pub fn unmap(&mut self, index: usize) {
        if let Some(slot) = self.slots.get_mut(index) {
            slot.target = None;
        }
    }

    /// Unmaps every macro, keeping the values.
    pub fn clear(&mut self) {
        for slot in &mut self.slots {
            slot.target = None;
        }
    }

    /// Unmaps the macros mapped to `slot_id`'s plugin (it left), keeping their values.
    pub fn clear_slot(&mut self, slot_id: SlotId) {
        for slot in &mut self.slots {
            if slot.target.as_ref().is_some_and(|t| t.slot == slot_id) {
                slot.target = None;
            }
        }
    }

    /// Maps `slot_id`'s plugin's mappable parameters, in order, to the free macros, in
    /// order, replacing that plugin's own mappings (other plugins' stay). `current` reads a
    /// parameter's value.
    pub fn auto_map(
        &mut self,
        slot_id: SlotId,
        params: &[ParamInfo],
        current: impl Fn(u32) -> Option<f64>,
    ) {
        self.clear_slot(slot_id);
        let free: Vec<usize> = (0..self.slots.len())
            .filter(|&index| self.slots[index].target.is_none())
            .collect();
        for (index, param) in free
            .into_iter()
            .zip(params.iter().filter(|p| is_mappable(p)))
        {
            self.map(index, slot_id, param, current(param.id));
        }
    }

    /// After the hosted plugin changed (a new build, a rollback, a parameter rescan, a
    /// session restored): each mapped macro finds its parameter again with
    /// [`rematch`], `hint` first. A decided match takes the new parameter's shape, its
    /// value carried in plain units (clamped and flagged when it doesn't fit); an
    /// undecided one stays mapped to the old parameter, inactive and flagged; a missing one
    /// stays mapped, inactive, and comes back if the parameter does.
    ///
    /// Only the macros of `slot_id`'s plugin, whose parameters `params` are.
    pub fn rebind(
        &mut self,
        slot_id: SlotId,
        params: &[ParamInfo],
        hint: Option<&MappingHint>,
    ) -> RebindReport {
        let new: Vec<ParamShape> = params.iter().map(ParamShape::of).collect();
        let mut old: Vec<ParamShape> = Vec::new();
        for target in self
            .slots
            .iter()
            .filter_map(|slot| slot.target.as_ref())
            .filter(|target| target.slot == slot_id)
        {
            if !old
                .iter()
                .any(|o| o.id == target.shape.id && o.name == target.shape.name)
            {
                old.push(target.shape.clone());
            }
        }
        let matches = rematch(&old, &new, hint);
        let mut report = RebindReport::default();
        for slot in &mut self.slots {
            let Some(target) = slot.target.as_mut().filter(|t| t.slot == slot_id) else {
                continue;
            };
            let Some(at) = old
                .iter()
                .position(|o| o.id == target.shape.id && o.name == target.shape.name)
            else {
                continue;
            };
            let matched = &matches[at];
            match matched {
                Matched::Ambiguous { candidates, why } => {
                    report.ambiguous += 1;
                    target.present = false;
                    target.flag = Some(MacroFlag::Ambiguous {
                        why: *why,
                        candidates: candidates
                            .iter()
                            .filter_map(|id| new.iter().find(|p| p.id == *id))
                            .map(|p| Candidate {
                                param_id: p.id,
                                name: p.name.clone(),
                            })
                            .collect(),
                    });
                }
                Matched::Gone => {
                    report.missing += 1;
                    target.present = false;
                    target.flag = None;
                }
                decided => {
                    match decided {
                        Matched::Renumbered(_) => report.renumbered += 1,
                        Matched::Renamed(_) => report.renamed += 1,
                        _ => report.kept += 1,
                    }
                    let Some(shape) = decided.id().and_then(|id| new.iter().find(|p| p.id == id))
                    else {
                        continue;
                    };
                    let (value, clamped) = carry(slot.value, &target.shape, shape);
                    target.flag = clamped.then(|| {
                        report.clamped += 1;
                        MacroFlag::Clamped {
                            from: target.shape.to_plain(slot.value),
                            to: shape.to_plain(value),
                        }
                    });
                    slot.value = value;
                    target.shape = shape.clone();
                    target.present = true;
                }
            }
        }
        report
    }

    /// Gives the parameters a new build of `slot_id`'s plugin added the free macros, in
    /// order: those mappable parameters that none of `previous` (the last build's
    /// parameters) matches, and no macro drives or is asked about. Returns the macros
    /// mapped. Macros reserved for removed parameters are never reused.
    pub fn adopt_new(
        &mut self,
        slot_id: SlotId,
        params: &[ParamInfo],
        previous: &[ParamShape],
        hint: Option<&MappingHint>,
        current: impl Fn(u32) -> Option<f64>,
    ) -> Vec<usize> {
        let new: Vec<ParamShape> = params.iter().map(ParamShape::of).collect();
        let mut known: HashSet<u32> = HashSet::new();
        for matched in rematch(previous, &new, hint) {
            match matched {
                Matched::Ambiguous { candidates, .. } => known.extend(candidates),
                decided => known.extend(decided.id()),
            }
        }
        for target in self
            .slots
            .iter()
            .filter_map(|slot| slot.target.as_ref())
            .filter(|target| target.slot == slot_id)
        {
            // A removed parameter's macro doesn't claim its old ID: a new parameter may
            // reuse it.
            if target.present {
                known.insert(target.shape.id);
            }
            if let Some(MacroFlag::Ambiguous { candidates, .. }) = &target.flag {
                known.extend(candidates.iter().map(|c| c.param_id));
            }
        }
        let added: Vec<&ParamInfo> = params
            .iter()
            .filter(|p| is_mappable(p) && !known.contains(&p.id))
            .collect();
        let free: Vec<usize> = (0..self.slots.len())
            .filter(|&index| self.slots[index].target.is_none())
            .collect();
        free.into_iter()
            .zip(added)
            .map(|(index, param)| {
                self.map(index, slot_id, param, current(param.id));
                index
            })
            .collect()
    }

    /// Settles a flagged macro the way the matcher suggested: an ambiguous one is mapped
    /// to its first candidate (the value carried from the old parameter), a clamped one
    /// loses its flag. `params` are the macro's slot's plugin's.
    ///
    /// # Errors
    ///
    /// - [`AcceptError::NoMacro`]: `index` is outside the bank.
    /// - [`AcceptError::Unmapped`]: the macro has no target.
    /// - [`AcceptError::CandidateGone`]: the first candidate isn't in `params`; the macro
    ///   stays flagged.
    pub fn accept(&mut self, index: usize, params: &[ParamInfo]) -> Result<(), AcceptError> {
        let slot = self
            .slots
            .get_mut(index)
            .ok_or(AcceptError::NoMacro(index))?;
        let target = slot.target.as_mut().ok_or(AcceptError::Unmapped(index))?;
        match target.flag.take() {
            None => Ok(()),
            Some(MacroFlag::Clamped { .. }) => Ok(()),
            Some(MacroFlag::Ambiguous { candidates, why }) => {
                let chosen = candidates
                    .first()
                    .and_then(|c| params.iter().find(|p| p.id == c.param_id));
                let Some(info) = chosen else {
                    target.flag = Some(MacroFlag::Ambiguous { why, candidates });
                    return Err(AcceptError::CandidateGone(index));
                };
                let shape = ParamShape::of(info);
                let (value, clamped) = carry(slot.value, &target.shape, &shape);
                target.flag = clamped.then(|| MacroFlag::Clamped {
                    from: target.shape.to_plain(slot.value),
                    to: shape.to_plain(value),
                });
                slot.value = value;
                target.shape = shape;
                target.present = true;
                Ok(())
            }
        }
    }

    /// The mappings, for the hosting plugin's state.
    pub fn mappings(&self) -> Vec<MacroMapping> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(index, slot)| {
                let target = slot.target.as_ref()?;
                let shape = &target.shape;
                Some(MacroMapping {
                    index,
                    slot: target.slot,
                    param_id: shape.id,
                    name: shape.name.clone(),
                    range: (shape.min.is_finite() && shape.max.is_finite())
                        .then_some([shape.min, shape.max]),
                    stepped: shape.stepped,
                    enumerated: shape.enumerated,
                })
            })
            .collect()
    }

    /// Every macro's value (0..1), in order.
    pub fn values(&self) -> Vec<f64> {
        self.slots.iter().map(|slot| slot.value).collect()
    }

    /// Restores saved mappings and values. Targets start inactive until
    /// [`rebind`](Self::rebind) finds them in the hosted plugin; mappings past the bank's
    /// end are dropped.
    pub fn restore(&mut self, mappings: &[MacroMapping], values: &[f64]) {
        self.clear();
        for (slot, value) in self.slots.iter_mut().zip(values) {
            if value.is_finite() {
                slot.value = value.clamp(0.0, 1.0);
            }
        }
        for mapping in mappings {
            if let Some(slot) = self.slots.get_mut(mapping.index) {
                slot.target = Some(MacroTarget {
                    slot: mapping.slot,
                    shape: mapping.shape(),
                    present: false,
                    flag: None,
                });
            }
        }
    }

    /// Restores one plugin's saved mappings (with each one's value) as `slot_id`'s,
    /// replacing its own; a macro another plugin holds now keeps its mapping. Targets start
    /// inactive until [`rebind`](Self::rebind).
    pub fn restore_slot(&mut self, slot_id: SlotId, mappings: &[MacroMapping], values: &[f64]) {
        self.clear_slot(slot_id);
        for (mapping, value) in mappings.iter().zip(values) {
            if let Some(slot) = self
                .slots
                .get_mut(mapping.index)
                .filter(|slot| slot.target.is_none())
            {
                if value.is_finite() {
                    slot.value = value.clamp(0.0, 1.0);
                }
                slot.target = Some(MacroTarget {
                    slot: slot_id,
                    shape: mapping.shape(),
                    present: false,
                    flag: None,
                });
            }
        }
    }
}

/// How many hosted plugins' mappings a [`MappingMemory`] keeps.
pub const MAX_REMEMBERED: usize = 16;
/// How many mappings it keeps across them all (so a session's state stays small).
pub const MAX_REMEMBERED_MAPPINGS: usize = 2048;

/// One hosted plugin's mapping, remembered while another is hosted.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RememberedMapping {
    /// The plugin, or the project a source names (see `crate::binding`).
    pub key: String,
    /// Its macros' mappings.
    pub mappings: Vec<MacroMapping>,
    /// Each mapped macro's value, in `mappings`' order.
    #[serde(deserialize_with = "crate::snapshot::saved_values")]
    pub values: Vec<f64>,
}

/// Each hosted plugin's macro mapping, so a swap back restores it instead of mapping
/// afresh (and retargeting automation written for it). The most recently used are kept,
/// within [`MAX_REMEMBERED`] plugins and [`MAX_REMEMBERED_MAPPINGS`] mappings.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MappingMemory {
    /// Least recently used first.
    entries: Vec<RememberedMapping>,
}

impl MappingMemory {
    /// From a saved session, trimmed to the limits.
    pub fn from_saved(entries: Vec<RememberedMapping>) -> Self {
        let mut memory = Self { entries };
        for entry in &mut memory.entries {
            entry.values.truncate(entry.mappings.len());
            entry.values.resize(entry.mappings.len(), MACRO_DEFAULT);
        }
        memory.trim();
        memory
    }

    /// The remembered mappings, least recently used first.
    pub fn entries(&self) -> &[RememberedMapping] {
        &self.entries
    }

    /// Keeps `bank`'s mapping of `slot_id`'s plugin as `key`'s (nothing when it maps
    /// nothing).
    pub fn remember(&mut self, key: &str, slot_id: SlotId, bank: &MacroBank) {
        self.entries.retain(|entry| entry.key != key);
        let mappings: Vec<_> = bank
            .mappings()
            .into_iter()
            .filter(|mapping| mapping.slot == slot_id)
            .collect();
        if mappings.is_empty() {
            return;
        }
        let values = mappings
            .iter()
            .map(|m| bank.slot(m.index).map_or(MACRO_DEFAULT, |slot| slot.value))
            .collect();
        self.entries.push(RememberedMapping {
            key: key.to_owned(),
            mappings,
            values,
        });
        self.trim();
    }

    /// Restores `key`'s mapping into `bank` as `slot_id`'s plugin's (inactive until
    /// rebound), where no other plugin holds the macro now; false when none is remembered.
    pub fn recall(&mut self, key: &str, slot_id: SlotId, bank: &mut MacroBank) -> bool {
        let Some(at) = self.entries.iter().position(|entry| entry.key == key) else {
            return false;
        };
        let entry = self.entries.remove(at);
        bank.restore_slot(slot_id, &entry.mappings, &entry.values);
        self.entries.push(entry);
        true
    }

    fn trim(&mut self) {
        while self.entries.len() > MAX_REMEMBERED
            || self.entries.iter().map(|e| e.mappings.len()).sum::<usize>()
                > MAX_REMEMBERED_MAPPINGS
        {
            self.entries.remove(0);
        }
    }
}

#[cfg(test)]
mod tests;
