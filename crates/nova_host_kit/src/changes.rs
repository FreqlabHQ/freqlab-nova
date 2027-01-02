//! What changed between two builds of a hosted plugin, for the user to see after a reload:
//! parameters added, removed, renamed, renumbered or re-ranged; buses; note ports and
//! dialects; latency; tail; editor size; and what became of the state.

use nova_plugin_host::Tail;
use serde::Serialize;

use crate::rematch::{MappingHint, Matched, ParamShape, rematch};
use crate::slot::StateOutcome;

/// One build's shape ([`crate::slot::Slot::profile`]).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildProfile {
    /// The build's version, as its source names it.
    pub version: String,
    /// Every parameter's ID, name, range and kind.
    pub params: Vec<ParamShape>,
    /// Channels per audio input bus, main first.
    pub inputs: Vec<u32>,
    /// Channels per audio output bus, main first.
    pub outputs: Vec<u32>,
    /// Note input ports.
    pub note_inputs: u32,
    /// Note output ports.
    pub note_outputs: u32,
    /// `CLAP_NOTE_DIALECT_*` bits; 0 when unknown.
    pub dialects_in: u32,
    /// `CLAP_NOTE_DIALECT_*` bits the note outputs send; 0 when unknown.
    pub dialects_out: u32,
    /// The plugin's own latency, once active.
    pub latency: Option<u32>,
    /// The tail in samples (`u32::MAX` for an endless one).
    pub tail: Option<u32>,
    /// The embedded editor's size.
    pub editor: Option<[u32; 2]>,
}

/// A tail as a number of samples, `u32::MAX` for an endless one.
pub fn tail_samples(tail: Tail) -> u32 {
    match tail {
        Tail::None => 0,
        Tail::Samples(samples) => samples,
        Tail::Infinite => u32::MAX,
    }
}

/// A value before and after.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Change<T> {
    /// The old build's value.
    pub from: T,
    /// The new build's value.
    pub to: T,
}

fn change<T: PartialEq + Clone>(from: &T, to: &T) -> Option<Change<T>> {
    (from != to).then(|| Change {
        from: from.clone(),
        to: to.clone(),
    })
}

/// A parameter matched across builds under a new name.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Renamed {
    /// The old build's name.
    pub from: String,
    /// The new build's name.
    pub to: String,
}

/// A matched parameter whose range changed.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RangeChange {
    /// Its name in the new build.
    pub name: String,
    /// `[min, max]` in the old build, in plain values.
    pub from: [f64; 2],
    /// `[min, max]` in the new build, in plain values.
    pub to: [f64; 2],
}

/// Note ports and the dialects they take.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotePorts {
    /// Note input ports.
    pub inputs: u32,
    /// Note output ports.
    pub outputs: u32,
    /// Dialects the inputs take: `clap`, `midi`, `mpe`, `midi2`.
    pub dialects_in: Vec<&'static str>,
    /// Dialects the outputs send: `clap`, `midi`, `mpe`, `midi2`.
    pub dialects_out: Vec<&'static str>,
}

fn dialect_names(dialects: u32) -> Vec<&'static str> {
    [
        (crate::dialect::CLAP, "clap"),
        (crate::dialect::MIDI, "midi"),
        (crate::dialect::MIDI_MPE, "mpe"),
        (crate::dialect::MIDI2, "midi2"),
    ]
    .into_iter()
    .filter(|(bit, _)| dialects & bit != 0)
    .map(|(_, name)| name)
    .collect()
}

impl BuildProfile {
    fn note_ports(&self) -> NotePorts {
        NotePorts {
            inputs: self.note_inputs,
            outputs: self.note_outputs,
            dialects_in: dialect_names(self.dialects_in),
            dialects_out: dialect_names(self.dialects_out),
        }
    }
}

/// What changed from one build to the next.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeSummary {
    /// The old build's version.
    pub from: String,
    /// The new build's version.
    pub to: String,
    /// Names of the parameters only the new build has.
    pub added: Vec<String>,
    /// Names of the old build's parameters found nowhere in the new one.
    pub removed: Vec<String>,
    /// Parameters matched under a new name.
    pub renamed: Vec<Renamed>,
    /// Found again under a new ID.
    pub renumbered: Vec<String>,
    /// Matched parameters whose range changed.
    pub ranges: Vec<RangeChange>,
    /// Parameters the rack couldn't match for sure (their macros are flagged).
    pub undecided: Vec<String>,
    /// Audio channels per bus as `[inputs, outputs]`, if they changed.
    pub buses: Option<Change<[Vec<u32>; 2]>>,
    /// Note ports or dialects, if they changed.
    pub notes: Option<Change<NotePorts>>,
    /// The plugin's latency in samples, if it changed.
    pub latency: Option<Change<Option<u32>>>,
    /// The tail in samples (`u32::MAX`: endless), if it changed.
    pub tail: Option<Change<Option<u32>>>,
    /// The editor's `[width, height]`, if it changed.
    pub editor: Option<Change<Option<[u32; 2]>>>,
    /// What the new build started from.
    pub state: StateOutcome,
}

impl ChangeSummary {
    /// The changes from `old` to `new`, matching parameters as the macros do (`hint`
    /// first).
    pub fn between(
        old: &BuildProfile,
        new: &BuildProfile,
        hint: Option<&MappingHint>,
        state: StateOutcome,
    ) -> Self {
        let matches = rematch(&old.params, &new.params, hint);
        let mut summary = Self {
            from: old.version.clone(),
            to: new.version.clone(),
            added: Vec::new(),
            removed: Vec::new(),
            renamed: Vec::new(),
            renumbered: Vec::new(),
            ranges: Vec::new(),
            undecided: Vec::new(),
            buses: change(
                &[old.inputs.clone(), old.outputs.clone()],
                &[new.inputs.clone(), new.outputs.clone()],
            ),
            notes: change(&old.note_ports(), &new.note_ports()),
            latency: change(&old.latency, &new.latency),
            tail: change(&old.tail, &new.tail),
            editor: change(&old.editor, &new.editor),
            state,
        };
        let mut claimed = Vec::new();
        for (before, matched) in old.params.iter().zip(&matches) {
            match matched {
                Matched::Gone => summary.removed.push(before.name.clone()),
                Matched::Ambiguous { candidates, .. } => {
                    summary.undecided.push(before.name.clone());
                    claimed.extend(candidates.iter().copied());
                }
                decided => {
                    let Some(after) = decided
                        .id()
                        .and_then(|id| new.params.iter().find(|p| p.id == id))
                    else {
                        continue;
                    };
                    claimed.push(after.id);
                    if after.name != before.name {
                        summary.renamed.push(Renamed {
                            from: before.name.clone(),
                            to: after.name.clone(),
                        });
                    } else if after.id != before.id {
                        summary.renumbered.push(after.name.clone());
                    }
                    if [after.min, after.max] != [before.min, before.max] {
                        summary.ranges.push(RangeChange {
                            name: after.name.clone(),
                            from: [before.min, before.max],
                            to: [after.min, after.max],
                        });
                    }
                }
            }
        }
        summary.added = new
            .params
            .iter()
            .filter(|p| !claimed.contains(&p.id))
            .map(|p| p.name.clone())
            .collect();
        summary
    }

    /// Nothing but the version changed.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.removed.is_empty()
            && self.renamed.is_empty()
            && self.renumbered.is_empty()
            && self.ranges.is_empty()
            && self.undecided.is_empty()
            && self.buses.is_none()
            && self.notes.is_none()
            && self.latency.is_none()
            && self.tail.is_none()
            && self.editor.is_none()
    }

    /// The same build loaded again as it was: the same version, nothing changed, and its
    /// state taken back. A reload, with nothing to show.
    pub fn is_same_build(&self) -> bool {
        self.from == self.to && self.is_empty() && self.state == StateOutcome::Restored
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(id: u32, name: &str, max: f64) -> ParamShape {
        ParamShape {
            id,
            name: name.into(),
            min: 0.0,
            max,
            stepped: false,
            enumerated: false,
        }
    }

    fn profile(version: &str, params: Vec<ParamShape>) -> BuildProfile {
        BuildProfile {
            version: version.into(),
            params,
            inputs: vec![2],
            outputs: vec![2],
            note_inputs: 1,
            note_outputs: 0,
            dialects_in: crate::dialect::CLAP,
            dialects_out: 0,
            latency: Some(0),
            tail: Some(0),
            editor: Some([400, 300]),
        }
    }

    #[test]
    fn a_summary_names_every_kind_of_change() {
        let old = profile(
            "1",
            vec![
                shape(0, "Gain", 1.0),
                shape(1, "Cutoff", 20_000.0),
                shape(2, "Mode", 3.0),
                shape(3, "Mix", 1.0),
            ],
        );
        let mut new = profile(
            "2",
            vec![
                shape(9, "Gain", 1.0),
                shape(1, "Cutoff", 10_000.0),
                shape(2, "Character", 3.0),
                shape(4, "Drive", 1.0),
            ],
        );
        new.inputs = vec![2, 2];
        new.dialects_in = crate::dialect::MIDI;
        new.latency = Some(64);
        new.editor = Some([600, 400]);
        let summary = ChangeSummary::between(&old, &new, None, StateOutcome::Restored);
        assert_eq!((summary.from.as_str(), summary.to.as_str()), ("1", "2"));
        assert_eq!(summary.added, ["Drive"]);
        assert_eq!(summary.removed, ["Mix"]);
        assert_eq!(
            summary.renamed,
            [Renamed {
                from: "Mode".into(),
                to: "Character".into()
            }]
        );
        assert_eq!(summary.renumbered, ["Gain"]);
        assert_eq!(summary.ranges[0].to, [0.0, 10_000.0]);
        assert_eq!(summary.buses.unwrap().to, [vec![2, 2], vec![2]]);
        assert_eq!(summary.notes.unwrap().to.dialects_in, ["midi"]);
        assert_eq!(
            summary.latency,
            Some(Change {
                from: Some(0),
                to: Some(64)
            })
        );
        assert!(summary.tail.is_none());
        assert!(summary.editor.is_some());
        assert!(ChangeSummary::between(&old, &old, None, StateOutcome::Restored).is_empty());
    }

    #[test]
    fn only_the_same_build_reloaded_with_its_state_is_the_same_build() {
        let build = profile("1.0.0", vec![shape(0, "Gain", 1.0)]);
        let same = |old: &BuildProfile, new: &BuildProfile, state| {
            ChangeSummary::between(old, new, None, state).is_same_build()
        };
        assert!(same(&build, &build, StateOutcome::Restored));
        // A new build, though nothing in its shape changed: it can be rolled back.
        let next = profile("1.0.0 (build 2)", vec![shape(0, "Gain", 1.0)]);
        assert!(!same(&build, &next, StateOutcome::Restored));
        let mut wider = build.clone();
        wider.params[0].max = 2.0;
        assert!(!same(&build, &wider, StateOutcome::Restored));
        assert!(!same(&build, &build, StateOutcome::Refused));
        assert!(!same(&build, &build, StateOutcome::Rebuilt { values: 1 }));
    }
}
