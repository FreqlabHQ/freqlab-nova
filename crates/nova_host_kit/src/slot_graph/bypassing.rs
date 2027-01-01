//! Which slots of a chain a rack's bypass and the user's bypass and solo switch off.
//!
//! - A slot is bypassed when the user bypassed it, when the rack is bypassed, or when
//!   another slot is soloed and it isn't a source (solo never silences what starts the
//!   audio).
//! - Solo mutes the lanes beside a soloed slot's lane. In a split with no soloed slot,
//!   only the lanes that still play something stay; when none does, only the first stays,
//!   so the dry signal isn't added up once per lane.
//! - The rack's bypass bypasses every slot and keeps only the first lane of each split,
//!   for the same reason.

use std::collections::BTreeSet;

use super::{SlotId, Step, Topology};

/// What the user set on one slot, for [`Topology::bypassing`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SlotSwitches {
    /// The user bypassed it.
    pub bypass: bool,
    /// The user soloed it.
    pub solo: bool,
    /// It starts the audio (an instrument): solo never bypasses it.
    pub source: bool,
}

/// Which slots are bypassed, and which are left out of their splits (see
/// [`Skipped::muted`](super::topology::Skipped::muted)).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bypassing {
    /// The slots to bypass.
    pub bypassed: BTreeSet<SlotId>,
    /// The slots whose lanes are left out.
    pub muted: BTreeSet<SlotId>,
}

impl Topology {
    /// Which slots are bypassed and muted, from the rack's bypass and each slot's
    /// `switches` (see the module).
    pub fn bypassing(
        &self,
        rack_bypass: bool,
        switches: impl Fn(SlotId) -> SlotSwitches,
    ) -> Bypassing {
        let soloing = self.slots().any(|id| switches(id).solo);
        let bypassed: BTreeSet<SlotId> = self
            .slots()
            .filter(|&id| {
                let slot = switches(id);
                rack_bypass || slot.bypass || (soloing && !slot.solo && !slot.source)
            })
            .collect();
        let mut muted = BTreeSet::new();
        for step in self.steps() {
            let Step::Split(lanes) = step else {
                continue;
            };
            let keep: Vec<bool> = if rack_bypass {
                first_only(lanes.len())
            } else if soloing {
                let soloed: Vec<bool> = lanes
                    .iter()
                    .map(|lane| lane.iter().any(|&id| switches(id).solo))
                    .collect();
                let playing: Vec<bool> = lanes
                    .iter()
                    .map(|lane| lane.iter().any(|id| !bypassed.contains(id)))
                    .collect();
                if soloed.contains(&true) {
                    soloed
                } else if playing.contains(&true) {
                    playing
                } else {
                    first_only(lanes.len())
                }
            } else {
                vec![true; lanes.len()]
            };
            for (lane, keep) in lanes.iter().zip(keep) {
                if !keep {
                    muted.extend(lane.iter().copied());
                }
            }
        }
        Bypassing { bypassed, muted }
    }
}

fn first_only(lanes: usize) -> Vec<bool> {
    (0..lanes).map(|lane| lane == 0).collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn s(id: u32) -> SlotId {
        SlotId(id)
    }

    fn set(ids: &[u32]) -> BTreeSet<SlotId> {
        ids.iter().copied().map(SlotId).collect()
    }

    /// `[1] ─┬─ [2] ─ [3] ─┬─ [5]`
    /// `     └─ [4] ───────┘`
    fn chain() -> Topology {
        Topology::from_steps(vec![
            Step::Slot(s(1)),
            Step::Split(vec![vec![s(2), s(3)], vec![s(4)]]),
            Step::Slot(s(5)),
        ])
        .unwrap()
    }

    fn with(switches: &[(u32, SlotSwitches)]) -> impl Fn(SlotId) -> SlotSwitches {
        let map: BTreeMap<SlotId, SlotSwitches> =
            switches.iter().map(|(id, sw)| (SlotId(*id), *sw)).collect();
        move |id| map.get(&id).copied().unwrap_or_default()
    }

    const BYPASS: SlotSwitches = SlotSwitches {
        bypass: true,
        solo: false,
        source: false,
    };
    const SOLO: SlotSwitches = SlotSwitches {
        bypass: false,
        solo: true,
        source: false,
    };
    const SOURCE: SlotSwitches = SlotSwitches {
        bypass: false,
        solo: false,
        source: true,
    };

    #[test]
    fn nothing_set_switches_nothing_off() {
        assert_eq!(chain().bypassing(false, with(&[])), Bypassing::default());
    }

    #[test]
    fn a_users_bypass_bypasses_that_slot_and_mutes_no_lane() {
        let bypassing = chain().bypassing(false, with(&[(4, BYPASS)]));
        assert_eq!(bypassing.bypassed, set(&[4]));
        assert_eq!(bypassing.muted, set(&[]));
    }

    #[test]
    fn solo_bypasses_every_other_slot_and_mutes_the_lanes_beside_it() {
        let bypassing = chain().bypassing(false, with(&[(3, SOLO)]));
        assert_eq!(bypassing.bypassed, set(&[1, 2, 4, 5]));
        assert_eq!(bypassing.muted, set(&[4]));

        // Two soloed slots in two lanes: both lanes play.
        let bypassing = chain().bypassing(false, with(&[(2, SOLO), (4, SOLO)]));
        assert_eq!(bypassing.bypassed, set(&[1, 3, 5]));
        assert_eq!(bypassing.muted, set(&[]));
    }

    #[test]
    fn solo_elsewhere_keeps_one_dry_lane_of_a_split() {
        let bypassing = chain().bypassing(false, with(&[(5, SOLO)]));
        assert_eq!(bypassing.bypassed, set(&[1, 2, 3, 4]));
        assert_eq!(bypassing.muted, set(&[4]), "the dry signal once, not twice");
    }

    #[test]
    fn solo_never_bypasses_a_source_and_keeps_the_lanes_that_play() {
        // Two layered instruments, then an effect.
        let layered = Topology::from_steps(vec![
            Step::Split(vec![vec![s(1)], vec![s(2)]]),
            Step::Slot(s(3)),
        ])
        .unwrap();
        let bypassing = layered.bypassing(false, with(&[(1, SOURCE), (2, SOURCE), (3, SOLO)]));
        assert_eq!(bypassing.bypassed, set(&[]));
        assert_eq!(bypassing.muted, set(&[]));

        // Soloing one of them mutes the other's lane.
        let bypassing = layered.bypassing(false, with(&[(1, SOURCE), (2, SOLO), (3, BYPASS)]));
        assert_eq!(bypassing.bypassed, set(&[3]));
        assert_eq!(bypassing.muted, set(&[1]));

        // A source the user bypassed is bypassed, and its lane left out while the other
        // plays.
        let source_off = SlotSwitches {
            bypass: true,
            ..SOURCE
        };
        let bypassing = layered.bypassing(false, with(&[(1, source_off), (2, SOURCE), (3, SOLO)]));
        assert_eq!(bypassing.bypassed, set(&[1]));
        assert_eq!(bypassing.muted, set(&[1]));
    }

    #[test]
    fn the_racks_bypass_bypasses_everything_and_keeps_the_first_lane() {
        let bypassing = chain().bypassing(true, with(&[(4, SOLO), (1, SOURCE)]));
        assert_eq!(bypassing.bypassed, set(&[1, 2, 3, 4, 5]));
        assert_eq!(bypassing.muted, set(&[4]));
    }
}
