//! The rack's slots: the one it shows (the selected slot), and the graph's wiring.

use super::Main;
use crate::rack::editor::Editor;
use crate::slot::Slot;
use crate::slot_graph::{SlotGraph, SlotId, Step, Topology};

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

    /// Wires the graph as the topology says, for the slots' buses and plugins as they are
    /// now; a routing that is the same already is left alone.
    pub(super) fn rewire(&mut self) {
        let routing = self.topology.routing(self.graph.config(), &self.graph);
        if routing == *self.graph.routing() {
            return;
        }
        if let Err(error) = self.graph.set_routing(routing) {
            log::error!("rack: the slots stay wired as they were: {error}");
        }
    }
}
