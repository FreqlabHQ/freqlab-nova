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

use std::collections::HashSet;

use nova_plugin_host::ParamInfo;
use serde::{Deserialize, Serialize};

use crate::rematch::{Ambiguity, MappingHint, Matched, ParamShape, carry, rematch};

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
    /// The parameter as last matched (its ID, name, range and type).
    pub shape: ParamShape,
    /// False while the hosted plugin has no parameter like it (removed, or ambiguous): the
    /// mapping is kept, the macro does nothing, and it comes back if the parameter does.
    pub present: bool,
    /// Why the user should look at this mapping, if they should.
    pub flag: Option<MacroFlag>,
}

impl MacroTarget {
    /// A present, unflagged target for `info`.
    pub fn from_param(info: &ParamInfo) -> Self {
        Self {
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
        match self.slots.get(index).and_then(|slot| slot.target.as_ref()) {
            Some(target) if target.present => format!("{}: {}", index + 1, target.name()),
            _ => format!("Macro {}", index + 1),
        }
    }

    /// Macros flagged for the user, with their flags.
    pub fn flagged(&self) -> impl Iterator<Item = (usize, &MacroFlag)> {
        self.slots.iter().enumerate().filter_map(|(index, slot)| {
            let flag = slot.target.as_ref()?.flag.as_ref()?;
            Some((index, flag))
        })
    }

    /// Sets a macro's value (from the host); returns the hosted parameter and its plain
    /// value to send, if the macro is mapped to a present parameter. A value that isn't a
    /// number is ignored.
    pub fn set_value(&mut self, index: usize, normalized: f64) -> Option<(u32, f64)> {
        let slot = self.slots.get_mut(index)?;
        if !normalized.is_finite() {
            return None;
        }
        slot.value = normalized.clamp(0.0, 1.0);
        let target = slot.target.as_ref().filter(|target| target.present)?;
        Some((target.param_id(), target.shape.to_plain(slot.value)))
    }

    /// The hosted parameter changed by itself (its editor, a preset): the macros mapped to
    /// it follow. Returns their indices and new values, for the host to be told. A value
    /// that isn't a number (a plugin under development may send one) moves nothing.
    pub fn follow_hosted(&mut self, param_id: u32, plain: f64) -> Vec<(usize, f64)> {
        let mut changed = Vec::new();
        if !plain.is_finite() {
            return changed;
        }
        for (index, slot) in self.slots.iter_mut().enumerate() {
            if let Some(target) = slot
                .target
                .as_ref()
                .filter(|t| t.present && t.param_id() == param_id)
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

    /// Maps macro `index` to `param`, taking the parameter's current value so nothing
    /// jumps. False for an index outside the bank.
    pub fn map(&mut self, index: usize, param: &ParamInfo, current: Option<f64>) -> bool {
        let Some(slot) = self.slots.get_mut(index) else {
            return false;
        };
        let target = MacroTarget::from_param(param);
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

    /// Maps every macro, in order, to the hosted plugin's mappable parameters (the first
    /// `len()` of them), replacing any mapping. `current` reads a parameter's value.
    pub fn auto_map(&mut self, params: &[ParamInfo], current: impl Fn(u32) -> Option<f64>) {
        self.clear();
        for (index, param) in params
            .iter()
            .filter(|p| is_mappable(p))
            .take(self.len())
            .enumerate()
        {
            self.map(index, param, current(param.id));
        }
    }

    /// After the hosted plugin changed (a new build, a rollback, a parameter rescan, a
    /// session restored): each mapped macro finds its parameter again with
    /// [`rematch`], `hint` first. A decided match takes the new parameter's shape, its
    /// value carried in plain units (clamped and flagged when it doesn't fit); an
    /// undecided one stays mapped to the old parameter, inactive and flagged; a missing one
    /// stays mapped, inactive, and comes back if the parameter does.
    pub fn rebind(&mut self, params: &[ParamInfo], hint: Option<&MappingHint>) -> RebindReport {
        let new: Vec<ParamShape> = params.iter().map(ParamShape::of).collect();
        let mut old: Vec<ParamShape> = Vec::new();
        for target in self.slots.iter().filter_map(|slot| slot.target.as_ref()) {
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
            let Some(target) = slot.target.as_mut() else {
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

    /// Gives the parameters a new build added the free macros, in order: those mappable
    /// parameters that none of `previous` (the last build's parameters) matches, and no
    /// macro drives or is asked about. Returns the macros mapped. Macros reserved for
    /// removed parameters are never reused.
    pub fn adopt_new(
        &mut self,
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
        for target in self.slots.iter().filter_map(|slot| slot.target.as_ref()) {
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
                self.map(index, param, current(param.id));
                index
            })
            .collect()
    }

    /// Settles a flagged macro the way the matcher suggested: an ambiguous one is mapped
    /// to its first candidate (the value carried from the old parameter), a clamped one
    /// loses its flag.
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

    /// Keeps `bank`'s mapping as `key`'s (nothing when it maps nothing).
    pub fn remember(&mut self, key: &str, bank: &MacroBank) {
        self.entries.retain(|entry| entry.key != key);
        let mappings = bank.mappings();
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

    /// Restores `key`'s mapping into `bank` (inactive until rebound); false when none is
    /// remembered.
    pub fn recall(&mut self, key: &str, bank: &mut MacroBank) -> bool {
        let Some(at) = self.entries.iter().position(|entry| entry.key == key) else {
            return false;
        };
        let entry = self.entries.remove(at);
        let mut values = bank.values();
        for (mapping, value) in entry.mappings.iter().zip(&entry.values) {
            if let Some(slot) = values.get_mut(mapping.index) {
                *slot = *value;
            }
        }
        bank.restore(&entry.mappings, &values);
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
mod tests {
    use super::*;
    use crate::rematch::Rename;

    const STEPPED: u32 = 1 << 0; // CLAP_PARAM_IS_STEPPED
    const HIDDEN: u32 = 1 << 2; // CLAP_PARAM_IS_HIDDEN
    const READONLY: u32 = 1 << 3; // CLAP_PARAM_IS_READONLY

    fn param(id: u32, name: &str, min: f64, max: f64, flags: u32) -> ParamInfo {
        ParamInfo {
            id,
            name: name.into(),
            module: String::new(),
            min,
            max,
            default: min,
            flags,
        }
    }

    fn synth() -> Vec<ParamInfo> {
        vec![
            param(10, "Cutoff", 20.0, 20_000.0, 0),
            param(11, "Meter", 0.0, 1.0, READONLY),
            param(12, "Secret", 0.0, 1.0, HIDDEN),
            param(13, "Voices", 1.0, 16.0, STEPPED),
            param(14, "Resonance", 0.0, 1.0, 0),
        ]
    }

    fn shapes(params: &[ParamInfo]) -> Vec<ParamShape> {
        params.iter().map(ParamShape::of).collect()
    }

    #[test]
    fn host_ids_are_fixed_and_names_follow_the_mapping() {
        let mut bank = MacroBank::new(&[100, 101, 102]);
        assert_eq!(bank.index_of(101), Some(1));
        assert_eq!(bank.name(0), "Macro 1");
        bank.auto_map(&synth(), |_| None);
        assert_eq!(bank.name(0), "1: Cutoff");
        // The meter and the hidden parameter are skipped.
        assert_eq!(bank.name(1), "2: Voices");
        assert_eq!(bank.name(2), "3: Resonance");
        assert_eq!(bank.slot(2).unwrap().host_id, 102);
    }

    #[test]
    fn values_scale_over_the_target_range_and_steps_round() {
        let mut bank = MacroBank::new(&[1, 2]);
        let params = synth();
        bank.map(0, &params[0], None);
        bank.map(1, &params[3], None);
        assert_eq!(bank.set_value(0, 0.5), Some((10, 10_010.0)));
        assert_eq!(bank.set_value(1, 0.5), Some((13, 9.0)));
        assert_eq!(bank.set_value(1, 7.0), Some((13, 16.0)));
        // A hosted change moves the macro, without a jump back.
        assert_eq!(bank.follow_hosted(10, 20.0), vec![(0, 0.0)]);
        assert!(bank.follow_hosted(10, 20.0).is_empty());
    }

    #[test]
    fn a_value_that_is_not_a_number_never_reaches_a_macro() {
        let mut bank = MacroBank::new(&[1]);
        let params = synth();
        bank.map(0, &params[0], Some(15_005.0));
        let before = bank.values();
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(bank.follow_hosted(10, bad).is_empty());
            assert_eq!(bank.set_value(0, bad), None);
            bank.map(0, &params[0], Some(bad));
            assert_eq!(bank.values(), before);
        }
        let shape = ParamShape::of(&params[0]);
        assert_eq!(shape.to_normalized(f64::NAN), 0.0);
        assert_eq!(shape.to_plain(f64::NAN), shape.min);
    }

    #[test]
    fn mapping_takes_the_current_value() {
        let mut bank = MacroBank::new(&[1]);
        bank.map(0, &synth()[0], Some(15_005.0));
        assert!((bank.slot(0).unwrap().value - 0.75).abs() < 1e-9);
    }

    #[test]
    fn a_rebuild_is_rematched_and_missing_parameters_keep_their_macro() {
        let mut bank = MacroBank::new(&[1, 2, 3]);
        let params = synth();
        bank.map(0, &params[0], None);
        bank.map(1, &params[4], None);
        bank.map(2, &params[3], None);
        bank.set_value(0, 0.25);
        // Cutoff kept its ID with a narrower range, Resonance was renumbered, Voices is gone.
        let rebuilt = vec![
            param(10, "Cutoff", 20.0, 10_000.0, 0),
            param(40, "Resonance", 0.0, 2.0, 0),
        ];
        let report = bank.rebind(&rebuilt, None);
        assert_eq!(
            report,
            RebindReport {
                kept: 1,
                renumbered: 1,
                missing: 1,
                ..RebindReport::default()
            }
        );
        // 0.25 of the old range is 5015 Hz, carried in hertz.
        let (_, cutoff) = bank.set_value(0, bank.slot(0).unwrap().value).unwrap();
        assert!((cutoff - 5015.0).abs() < 1e-6, "{cutoff}");
        assert_eq!(bank.set_value(1, 1.0), Some((40, 2.0)));
        assert_eq!(bank.set_value(2, 1.0), None);
        assert_eq!(bank.name(2), "Macro 3");
        // It comes back with the parameter.
        bank.rebind(&synth(), None);
        assert_eq!(bank.name(2), "3: Voices");
    }

    #[test]
    fn an_undecided_match_keeps_the_mapping_inactive_until_accepted() {
        let mut bank = MacroBank::new(&[1]);
        bank.map(0, &param(13, "Voices", 1.0, 16.0, STEPPED), None);
        bank.set_value(0, 1.0);
        // The same ID, renamed, with another step count: a rename or a reused ID.
        let rebuilt = vec![param(13, "Polyphony", 1.0, 32.0, STEPPED)];
        assert_eq!(bank.rebind(&rebuilt, None).ambiguous, 1);
        assert_eq!(bank.set_value(0, 1.0), None, "it drives nothing meanwhile");
        assert_eq!(bank.name(0), "Macro 1");
        let flags: Vec<_> = bank.flagged().collect();
        assert_eq!(
            flags,
            [(
                0,
                &MacroFlag::Ambiguous {
                    why: Ambiguity::ShapeChanged,
                    candidates: vec![Candidate {
                        param_id: 13,
                        name: "Polyphony".into()
                    }]
                }
            )]
        );
        bank.accept(0, &rebuilt).unwrap();
        assert_eq!(bank.name(0), "1: Polyphony");
        // 16 voices carried in plain units onto the wider range.
        assert_eq!(
            bank.set_value(0, bank.slot(0).unwrap().value),
            Some((13, 16.0))
        );
        assert_eq!(bank.flagged().count(), 0);
    }

    #[test]
    fn a_value_outside_a_new_range_is_clamped_and_flagged() {
        let mut bank = MacroBank::new(&[1]);
        bank.map(0, &synth()[0], Some(15_000.0));
        let report = bank.rebind(&[param(10, "Cutoff", 20.0, 10_000.0, 0)], None);
        assert_eq!(report.clamped, 1);
        assert_eq!(
            bank.set_value(0, bank.slot(0).unwrap().value),
            Some((10, 10_000.0))
        );
        assert!(matches!(
            bank.flagged().next(),
            Some((0, MacroFlag::Clamped { .. }))
        ));
        bank.accept(0, &[]).unwrap();
        assert_eq!(bank.flagged().count(), 0);
    }

    #[test]
    fn added_parameters_take_free_macros_and_removed_ones_stay_reserved() {
        let mut bank = MacroBank::new(&[1, 2, 3, 4]);
        let first = vec![
            param(0, "Drive", 0.0, 1.0, 0),
            param(1, "Tone", 0.0, 1.0, 0),
        ];
        bank.auto_map(&first, |_| None);
        // Index-numbered: "Mix" inserted first renumbers the others, and "Tone" is gone.
        let second = vec![
            param(0, "Mix", 0.0, 1.0, 0),
            param(1, "Drive", 0.0, 1.0, 0),
            param(2, "Air", 0.0, 1.0, 0),
        ];
        bank.rebind(&second, None);
        let added = bank.adopt_new(&second, &shapes(&first), None, |_| None);
        assert_eq!(added, [2, 3]);
        assert_eq!(
            (0..4).map(|i| bank.name(i)).collect::<Vec<_>>(),
            ["1: Drive", "Macro 2", "3: Mix", "4: Air"]
        );
        // Tone's macro is reserved: no free macro is left for another addition, and Tone
        // comes back to it.
        let third = vec![
            param(0, "Mix", 0.0, 1.0, 0),
            param(1, "Drive", 0.0, 1.0, 0),
            param(2, "Air", 0.0, 1.0, 0),
            param(3, "Tone", 0.0, 1.0, 0),
            param(4, "Width", 0.0, 1.0, 0),
        ];
        bank.rebind(&third, None);
        assert!(
            bank.adopt_new(&third, &shapes(&second), None, |_| None)
                .is_empty()
        );
        assert_eq!(bank.name(1), "2: Tone");
    }

    #[test]
    fn a_hint_renames_without_asking() {
        let mut bank = MacroBank::new(&[1]);
        bank.map(0, &param(3, "Res", 0.0, 1.0, 0), None);
        let rebuilt = vec![param(8, "Resonance", 0.0, 4.0, 0)];
        let hint = MappingHint {
            renames: vec![Rename {
                from: "Res".into(),
                to: "Resonance".into(),
            }],
            ..MappingHint::default()
        };
        assert_eq!(bank.rebind(&rebuilt, Some(&hint)).kept, 1);
        assert_eq!(bank.name(0), "1: Resonance");
    }

    #[test]
    fn mappings_round_trip_through_the_state() {
        let mut bank = MacroBank::new(&[1, 2, 3]);
        bank.auto_map(&synth(), |_| None);
        bank.set_value(2, 0.25);
        let (mappings, values) = (bank.mappings(), bank.values());
        let mut restored = MacroBank::new(&[1, 2, 3]);
        restored.restore(&mappings, &values);
        // Inactive until the hosted plugin is there.
        assert_eq!(restored.set_value(0, 0.5), None);
        restored.rebind(&synth(), None);
        restored.set_value(2, 0.25);
        assert_eq!(restored, bank);
        // Out-of-range indices and NaN values are dropped, not trusted.
        let mut short = MacroBank::new(&[1]);
        short.restore(
            &[MacroMapping {
                index: 5,
                param_id: 1,
                name: "x".into(),
                range: None,
                stepped: false,
                enumerated: false,
            }],
            &[f64::NAN],
        );
        assert_eq!(short.mappings(), vec![]);
        assert_eq!(short.values(), vec![0.5]);
    }

    #[test]
    fn a_mapping_without_a_saved_range_never_confirms_a_rename() {
        let mut bank = MacroBank::new(&[1]);
        bank.restore(
            &[MacroMapping {
                index: 0,
                param_id: 4,
                name: "Mix".into(),
                range: None,
                stepped: false,
                enumerated: false,
            }],
            &[0.3],
        );
        assert_eq!(
            bank.rebind(&[param(4, "Drive", 0.0, 1.0, 0)], None)
                .ambiguous,
            1
        );
        let mut kept = bank.clone();
        kept.restore(&bank.mappings(), &[0.3]);
        kept.rebind(&[param(4, "Mix", 0.0, 1.0, 0)], None);
        assert_eq!(kept.slot(0).unwrap().value, 0.3, "carried as it was");
    }

    #[test]
    fn a_swap_back_recalls_the_plugins_own_mapping() {
        let mut memory = MappingMemory::default();
        let mut bank = MacroBank::new(&[1, 2]);
        let a = synth();
        bank.map(1, &a[0], None);
        bank.set_value(1, 0.8);
        memory.remember("clap:a", &bank);
        // B maps afresh.
        bank.auto_map(&[param(1, "Room", 0.0, 1.0, 0)], |_| None);
        memory.remember("clap:b", &bank);
        assert!(memory.recall("clap:a", &mut bank));
        bank.rebind(&a, None);
        assert_eq!(bank.name(0), "Macro 1");
        assert_eq!(bank.name(1), "2: Cutoff");
        assert!((bank.slot(1).unwrap().value - 0.8).abs() < 1e-12);
        assert!(!memory.recall("clap:c", &mut bank));
    }

    #[test]
    fn the_memory_keeps_the_most_recent_within_its_limits() {
        let mut memory = MappingMemory::default();
        let mut bank = MacroBank::new(&(0..200).collect::<Vec<_>>());
        let many: Vec<ParamInfo> = (0..200)
            .map(|id| param(id, &format!("P{id}"), 0.0, 1.0, 0))
            .collect();
        bank.auto_map(&many, |_| None);
        for n in 0..40 {
            memory.remember(&format!("plugin {n}"), &bank);
        }
        let total: usize = memory.entries().iter().map(|e| e.mappings.len()).sum();
        assert!(memory.entries().len() <= MAX_REMEMBERED);
        assert!(total <= MAX_REMEMBERED_MAPPINGS);
        assert_eq!(memory.entries().last().unwrap().key, "plugin 39");
        // An empty bank forgets the plugin rather than remembering nothing.
        memory.remember("plugin 39", &MacroBank::new(&[1]));
        assert!(memory.entries().iter().all(|e| e.key != "plugin 39"));
    }
}
