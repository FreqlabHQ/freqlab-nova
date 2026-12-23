//! Finding a hosted plugin's parameters again after it changed: a new build, a rollback, a
//! session restored against another version.
//!
//! IDs alone can't be trusted. A plugin under development may come from any framework, and
//! some number parameters by position, so adding one renumbers the rest; others keep IDs
//! but reuse a removed parameter's ID for a new one. [`rematch`] decides, for each
//! parameter of the previous build, which parameter of the new one it is, in this order:
//!
//! 1. A [`MappingHint`] from the plugin's source (it knows what it renamed and moved).
//! 2. The same ID and the same name: the same parameter.
//! 3. The same name under a new ID: renumbered, followed.
//! 4. The same ID under a new name: a rename when the type, range and step count are the
//!    same; a reused ID when the type differs (the old parameter is gone); undecided when
//!    only the range or step count differs.
//!
//! Anything undecided is [`Matched::Ambiguous`]: the caller keeps the old mapping inactive
//! and asks the user, so automation written for one parameter never silently drives
//! another.

use std::cmp::Ordering;
use std::collections::HashMap;

use nova_plugin_host::ParamInfo;
use serde::{Deserialize, Serialize};

/// A parameter's identity and shape, as the matcher compares them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParamShape {
    /// The parameter's ID in the plugin.
    pub id: u32,
    /// Its name.
    pub name: String,
    /// The lowest plain value.
    pub min: f64,
    /// The highest plain value.
    pub max: f64,
    /// It takes whole steps only.
    pub stepped: bool,
    /// Its steps are named choices.
    #[serde(default)]
    pub enumerated: bool,
}

/// The plain value at a 0..1 `position` over `min..=max` (rounded when `stepped`). A
/// position that isn't a number reads as 0. `[realtime-safe]`
pub(crate) fn plain_value(min: f64, max: f64, stepped: bool, position: f64) -> f64 {
    let position = if position.is_nan() {
        0.0
    } else {
        position.clamp(0.0, 1.0)
    };
    let value = min + position * (max - min);
    if stepped { value.round() } else { value }
}

impl ParamShape {
    /// The shape of a hosted parameter.
    pub fn of(info: &ParamInfo) -> Self {
        Self {
            id: info.id,
            name: info.name.clone(),
            min: info.min,
            max: info.max,
            stepped: info.is_stepped(),
            enumerated: info.is_enum(),
        }
    }

    /// The plain value for a 0..1 position over the range (rounded when stepped). A
    /// position that isn't a number reads as 0.
    pub fn to_plain(&self, normalized: f64) -> f64 {
        plain_value(self.min, self.max, self.stepped, normalized)
    }

    /// The 0..1 position of a plain value: 0 for an empty range or a value that isn't a
    /// number, so the result is always one.
    pub fn to_normalized(&self, plain: f64) -> f64 {
        let span = self.max - self.min;
        let position = (plain - self.min) / span;
        if span > 0.0 && !position.is_nan() {
            position.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    fn same_kind(&self, other: &Self) -> bool {
        self.stepped == other.stepped && self.enumerated == other.enumerated
    }

    /// The same range (and so, when stepped, the same step count).
    fn same_range(&self, other: &Self) -> bool {
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0);
        close(self.min, other.min) && close(self.max, other.max)
    }
}

/// What a plugin's source knows about a new build's parameters: renames and renumberings
/// it made on purpose. The matcher applies it before anything else.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MappingHint {
    /// Parameters renamed.
    pub renames: Vec<Rename>,
    /// Parameters given a new ID.
    pub moves: Vec<Move>,
}

/// The parameter named `from` is now named `to` (its ID may have changed too).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rename {
    /// The old build's name.
    pub from: String,
    /// The new build's name.
    pub to: String,
}

/// The parameter with ID `from` now has ID `to`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Move {
    /// The old build's ID.
    pub from: u32,
    /// The new build's ID.
    pub to: u32,
}

/// Why the matcher couldn't decide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum Ambiguity {
    /// Several of the new parameters have its name.
    SharedName,
    /// Its ID has a new name and the same type, but another range or step count: a rename
    /// that changed the range, or a reused ID.
    ShapeChanged,
    /// Another of the previous parameters claims the same new one, as surely.
    Contested,
}

/// Which parameter of the new build one of the previous build's is.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Matched {
    /// The same ID and name.
    Kept(u32),
    /// The source's hint names it.
    Hinted(u32),
    /// The same name under a new ID.
    Renumbered(u32),
    /// The same ID under a new name, with the same type, range and step count.
    Renamed(u32),
    /// Undecided: the candidates, best first.
    Ambiguous {
        /// IDs of the new build's parameters it might be.
        candidates: Vec<u32>,
        /// Why the matcher couldn't decide.
        why: Ambiguity,
    },
    /// Not in the new build (or its ID now belongs to a parameter of another type).
    Gone,
}

impl Matched {
    /// The new parameter's ID, when decided.
    pub fn id(&self) -> Option<u32> {
        match *self {
            Self::Kept(id) | Self::Hinted(id) | Self::Renumbered(id) | Self::Renamed(id) => {
                Some(id)
            }
            Self::Ambiguous { .. } | Self::Gone => None,
        }
    }

    /// How sure the match is, for settling two claims on one parameter.
    fn strength(&self) -> u8 {
        match self {
            Self::Kept(_) | Self::Hinted(_) => 3,
            Self::Renumbered(_) => 2,
            Self::Renamed(_) => 1,
            Self::Ambiguous { .. } | Self::Gone => 0,
        }
    }
}

/// The new build's parameters and the source's hint, looked up by ID and by name. Built
/// once per [`rematch`], so matching every parameter of a large plugin stays linear.
struct Lookup<'a> {
    by_id: HashMap<u32, &'a ParamShape>,
    by_name: HashMap<&'a str, Vec<&'a ParamShape>>,
    moves: HashMap<u32, u32>,
    renames: HashMap<&'a str, &'a str>,
}

impl<'a> Lookup<'a> {
    /// Where an ID or a hint appears more than once, the first entry counts.
    fn new(new: &'a [ParamShape], hint: Option<&'a MappingHint>) -> Self {
        let mut lookup = Self {
            by_id: HashMap::with_capacity(new.len()),
            by_name: HashMap::with_capacity(new.len()),
            moves: HashMap::new(),
            renames: HashMap::new(),
        };
        for param in new {
            lookup.by_id.entry(param.id).or_insert(param);
            lookup.by_name.entry(&param.name).or_default().push(param);
        }
        if let Some(hint) = hint {
            for m in &hint.moves {
                lookup.moves.entry(m.from).or_insert(m.to);
            }
            for rename in &hint.renames {
                lookup.renames.entry(&rename.from).or_insert(&rename.to);
            }
        }
        lookup
    }

    fn named(&self, name: &str) -> &[&'a ParamShape] {
        self.by_name.get(name).map_or(&[], Vec::as_slice)
    }

    /// The parameter the hint says `old` is now: by its move, else by its rename when
    /// exactly one parameter has the new name.
    fn hinted(&self, old: &ParamShape) -> Option<u32> {
        let moved = self.moves.get(&old.id).and_then(|to| self.by_id.get(to));
        let renamed = || match self.named(self.renames.get(old.name.as_str())?) {
            [only] => Some(only),
            _ => None,
        };
        moved.or_else(renamed).map(|p| p.id)
    }

    fn match_one(&self, old: &ParamShape) -> Matched {
        if let Some(id) = self.hinted(old) {
            return Matched::Hinted(id);
        }
        let same_id = self.by_id.get(&old.id);
        if let Some(param) = same_id
            && param.name == old.name
        {
            return Matched::Kept(param.id);
        }
        match self.named(&old.name) {
            [only] => return Matched::Renumbered(only.id),
            [] => {}
            several => {
                return Matched::Ambiguous {
                    candidates: several.iter().map(|p| p.id).collect(),
                    why: Ambiguity::SharedName,
                };
            }
        }
        match same_id {
            Some(param) if param.same_kind(old) && param.same_range(old) => {
                Matched::Renamed(param.id)
            }
            Some(param) if param.same_kind(old) => Matched::Ambiguous {
                candidates: vec![param.id],
                why: Ambiguity::ShapeChanged,
            },
            _ => Matched::Gone,
        }
    }
}

/// The claims on one new parameter: how many, the surest, and how many are that sure.
#[derive(Default)]
struct Claims {
    count: usize,
    best: u8,
    at_best: usize,
}

/// Matches each of `old` (the previous build's parameters, or the ones mappings point at)
/// in `new`, one result per entry of `old`. Two entries never share a decided match: the
/// surer one keeps it and the other is [`Matched::Gone`] (its ID or name belongs to the
/// other now); when they are as sure, both are [`Ambiguity::Contested`].
pub fn rematch(old: &[ParamShape], new: &[ParamShape], hint: Option<&MappingHint>) -> Vec<Matched> {
    let lookup = Lookup::new(new, hint);
    let mut matches: Vec<Matched> = old.iter().map(|o| lookup.match_one(o)).collect();
    let mut claims: HashMap<u32, Claims> = HashMap::new();
    for matched in &matches {
        if let Some(id) = matched.id() {
            let claim = claims.entry(id).or_default();
            let strength = matched.strength();
            claim.count += 1;
            match strength.cmp(&claim.best) {
                Ordering::Greater => (claim.best, claim.at_best) = (strength, 1),
                Ordering::Equal => claim.at_best += 1,
                Ordering::Less => {}
            }
        }
    }
    for matched in &mut matches {
        let Some(id) = matched.id() else {
            continue;
        };
        let claim = &claims[&id];
        if claim.count < 2 {
            continue;
        }
        if matched.strength() < claim.best {
            *matched = Matched::Gone;
        } else if claim.at_best > 1 {
            *matched = Matched::Ambiguous {
                candidates: vec![id],
                why: Ambiguity::Contested,
            };
        }
    }
    matches
}

/// A value carried from one shape to another in plain units: the new 0..1 position, and
/// whether the plain value had to be clamped into the new range. A value whose old range
/// isn't known (a mapping saved without it) carries as it is.
pub fn carry(normalized: f64, from: &ParamShape, to: &ParamShape) -> (f64, bool) {
    let known = from.min.is_finite() && from.max.is_finite();
    if !known || from.same_range(to) {
        return (normalized.clamp(0.0, 1.0), false);
    }
    let plain = from.to_plain(normalized);
    let clamped = plain < to.min.min(to.max) || plain > to.max.max(to.min);
    let plain = if to.stepped { plain.round() } else { plain };
    (to.to_normalized(plain), clamped)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(id: u32, name: &str, min: f64, max: f64, stepped: bool) -> ParamShape {
        ParamShape {
            id,
            name: name.into(),
            min,
            max,
            stepped,
            enumerated: false,
        }
    }

    fn cutoff(id: u32) -> ParamShape {
        shape(id, "Cutoff", 20.0, 20_000.0, false)
    }

    #[test]
    fn the_same_id_and_name_is_kept_and_a_new_id_with_the_name_is_followed() {
        let old = [cutoff(1), shape(2, "Drive", 0.0, 1.0, false)];
        // Index-numbered plugin: a parameter inserted first shifts the others.
        let new = [
            shape(0, "Mix", 0.0, 1.0, false),
            cutoff(1),
            shape(3, "Drive", 0.0, 1.0, false),
        ];
        assert_eq!(
            rematch(&old, &new, None),
            [Matched::Kept(1), Matched::Renumbered(3)]
        );
    }

    #[test]
    fn a_new_name_on_the_same_id_is_a_rename_only_when_the_shape_agrees() {
        let old = [
            shape(1, "Freq", 20.0, 20_000.0, false),
            shape(2, "Voices", 1.0, 16.0, true),
            shape(3, "Amount", 0.0, 1.0, false),
        ];
        let new = [
            shape(1, "Cutoff", 20.0, 20_000.0, false),
            // Same kind, another step count: rename or reuse? Ask.
            shape(2, "Polyphony", 1.0, 32.0, true),
            // Another kind: the ID was reused, the old parameter is gone.
            shape(3, "Mode", 0.0, 3.0, true),
        ];
        assert_eq!(
            rematch(&old, &new, None),
            [
                Matched::Renamed(1),
                Matched::Ambiguous {
                    candidates: vec![2],
                    why: Ambiguity::ShapeChanged
                },
                Matched::Gone,
            ]
        );
    }

    #[test]
    fn a_name_several_parameters_share_is_ambiguous() {
        let old = [shape(5, "Gain", -60.0, 12.0, false)];
        let new = [
            shape(6, "Gain", -60.0, 12.0, false),
            shape(7, "Gain", -60.0, 12.0, false),
        ];
        assert_eq!(
            rematch(&old, &new, None),
            [Matched::Ambiguous {
                candidates: vec![6, 7],
                why: Ambiguity::SharedName
            }]
        );
    }

    #[test]
    fn the_hint_comes_first() {
        let old = [cutoff(1), shape(2, "Res", 0.0, 1.0, false)];
        // Without the hint, ID 1 would read as kept; the source says Cutoff moved to 9 and
        // Res became Resonance, and ID 1 is now something else of the same shape.
        let new = [
            cutoff(1),
            shape(9, "Cutoff", 20.0, 20_000.0, false),
            shape(4, "Resonance", 0.0, 1.0, false),
        ];
        let hint = MappingHint {
            renames: vec![Rename {
                from: "Res".into(),
                to: "Resonance".into(),
            }],
            moves: vec![Move { from: 1, to: 9 }],
        };
        assert_eq!(
            rematch(&old, &new, Some(&hint)),
            [Matched::Hinted(9), Matched::Hinted(4)]
        );
        // A hint naming nothing in the new build is ignored.
        let stale = MappingHint {
            moves: vec![Move { from: 1, to: 99 }],
            ..MappingHint::default()
        };
        assert_eq!(rematch(&old[..1], &new, Some(&stale)), [Matched::Kept(1)]);
    }

    #[test]
    fn of_two_claims_on_one_parameter_the_surer_wins() {
        // Index-numbered: "A" (ID 1) was removed, so "B" moved from ID 2 to ID 1. "B" is
        // found by name, which beats "A"'s look of a rename on ID 1: "A" is gone.
        let old = [
            shape(1, "A", 0.0, 1.0, false),
            shape(2, "B", 0.0, 1.0, false),
        ];
        let new = [shape(1, "B", 0.0, 1.0, false)];
        assert_eq!(
            rematch(&old, &new, None),
            [Matched::Gone, Matched::Renumbered(1)]
        );
        // Two renames claiming one ID are as sure as each other: ask.
        let twins = [
            shape(1, "A", 0.0, 1.0, false),
            shape(1, "A2", 0.0, 1.0, false),
        ];
        let contested = Matched::Ambiguous {
            candidates: vec![1],
            why: Ambiguity::Contested,
        };
        assert_eq!(
            rematch(&twins, &[shape(1, "C", 0.0, 1.0, false)], None),
            [contested.clone(), contested]
        );
    }

    #[test]
    fn a_plugin_with_thousands_of_renumbered_parameters_is_followed() {
        // Index-numbered, with one parameter inserted first: every ID shifts by one.
        let named = |id: u32, index: u32| shape(id, &format!("P{index}"), 0.0, 1.0, false);
        let old: Vec<ParamShape> = (0..20_000).map(|n| named(n, n)).collect();
        let new: Vec<ParamShape> = std::iter::once(shape(0, "New", 0.0, 1.0, false))
            .chain((0..20_000).map(|n| named(n + 1, n)))
            .collect();
        let matches = rematch(&old, &new, None);
        assert_eq!(matches.len(), old.len());
        for (index, matched) in matches.iter().enumerate() {
            assert_eq!(*matched, Matched::Renumbered(index as u32 + 1));
        }
    }

    #[test]
    fn values_carry_in_plain_units_and_say_when_they_were_clamped() {
        let old = cutoff(1);
        let narrower = shape(1, "Cutoff", 20.0, 10_000.0, false);
        // 0.25 of 20..20000 is 5015 Hz, which is about half of 20..10000.
        let (value, clamped) = carry(0.25, &old, &narrower);
        assert!((narrower.to_plain(value) - 5015.0).abs() < 1e-6);
        assert!(!clamped);
        // 15005 Hz doesn't fit: the top of the new range, flagged.
        assert_eq!(carry(0.75, &old, &narrower), (1.0, true));
        // A stepped parameter lands on a step.
        let voices = shape(2, "Voices", 1.0, 16.0, true);
        let more = shape(2, "Voices", 1.0, 32.0, true);
        let (value, clamped) = carry(1.0, &voices, &more);
        assert_eq!((more.to_plain(value), clamped), (16.0, false));
        assert_eq!(carry(0.4, &voices, &voices), (0.4, false));
    }
}
