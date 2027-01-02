//! The rack's slots: the one it shows (the selected slot), and the graph's wiring.

use std::collections::BTreeSet;

use super::{Main, SlotRole};
use crate::rack::editor::Editor;
use crate::slot::Slot;
use crate::slot_graph::{Bypassing, Skipped, SlotGraph, SlotId, SlotSwitches, Step, Topology};

/// Why something that needs a slot wasn't done.
pub(crate) const NO_SLOT: &str = "the rack has no slot to host a plugin in";

/// A chain of `id` alone, or an empty one.
pub(super) fn chain_of(id: Option<SlotId>) -> Topology {
    let steps = id.map(Step::Slot).into_iter().collect();
    Topology::from_steps(steps).unwrap_or_else(|error| {
        log::error!("rack: the slots aren't chained: {error}");
        Topology::default()
    })
}

/// Slot `id` of `graph`: a borrow of the graph alone, beside the rest of [`Main`].
fn selected_mut(graph: &mut SlotGraph, id: Option<SlotId>) -> Option<&mut Slot> {
    graph.slot_mut(id?)
}

impl Main {
    /// The selected slot.
    pub(crate) fn slot(&self) -> Option<&Slot> {
        self.graph.slot(self.selected?)
    }

    /// The selected slot, mutably.
    pub(crate) fn slot_mut(&mut self) -> Option<&mut Slot> {
        selected_mut(&mut self.graph, self.selected)
    }

    /// The editor, when open, with the selected slot.
    pub(crate) fn editor_and_slot(&mut self) -> Option<(&mut Editor, &mut Slot)> {
        let editor = self.editor.as_mut()?;
        Some((editor, selected_mut(&mut self.graph, self.selected)?))
    }

    /// `slot`, else the selected slot, if the rack has it.
    pub(crate) fn slot_or_selected(&self, slot: Option<SlotId>) -> Result<SlotId, String> {
        match slot.or(self.selected) {
            Some(id) if self.slots.contains_key(&id) => Ok(id),
            Some(id) => Err(format!("the rack has no {id}")),
            None => Err(super::NO_SLOT.to_owned()),
        }
    }

    /// Which slots the rack's bypass and the user's bypass and solo switch off.
    pub(crate) fn bypassing(&self) -> Bypassing {
        self.topology.bypassing(self.rack_bypass, |id| {
            self.slots
                .get(&id)
                .map_or_else(SlotSwitches::default, |slot| SlotSwitches {
                    bypass: slot.settings.bypass,
                    solo: slot.settings.solo,
                    source: slot.role == SlotRole::Source,
                })
        })
    }

    /// Takes up the rack's bypass parameter, rewiring when it changed.
    pub(crate) fn sync_bypass(&mut self, shared: &super::Shared) {
        let bypass = shared.bypass.load(std::sync::atomic::Ordering::Acquire);
        if bypass != self.rack_bypass {
            self.rack_bypass = bypass;
            self.rewire();
        }
    }

    /// Bypasses the slots the bypass and solo switches say, and wires the graph as the
    /// topology says without the lanes they mute, for the slots' buses and plugins as they
    /// are now. A bypassed slot whose plugin is missing can't pass its input through, so
    /// the audio goes around it. A routing that is the same already is left alone.
    pub(crate) fn rewire(&mut self) {
        let Bypassing { bypassed, muted } = self.bypassing();
        let mut around = BTreeSet::new();
        for id in self.topology.slots() {
            let Some(slot) = self.graph.slot_mut(id) else {
                continue;
            };
            let off = bypassed.contains(&id);
            slot.set_bypassed(off);
            if off && slot.plugin().is_none() && slot.placeholder().is_some() {
                around.insert(id);
            }
        }
        let skipped = Skipped { muted, around };
        let routing = self
            .topology
            .routing_with(self.graph.config(), &self.graph, &skipped);
        if routing == *self.graph.routing() {
            return;
        }
        if let Err(error) = self.graph.set_routing(routing) {
            log::error!("rack: the slots stay wired as they were: {error}");
        }
    }
}
