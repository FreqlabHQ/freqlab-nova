//! The rack's chain of slots (on the main thread): adding, removing and moving slots,
//! which one the editor shows, and each slot's bypass, solo and mix.

use nova_plugin_host::Tail;

use super::rack_slot::sources_lead;
use super::{Main, NO_SLOT, Shared, SlotRole, Wanted};
use crate::catalog::{self, Kind};
use crate::rack::RackKind;
use crate::slot::Slot;
use crate::slot_graph::{MAX_SLOTS, Position, SlotId, Step, Topology};

/// Why a place in an instrument rack's chain is refused.
const SOURCES_LEAD: &str = "in an instrument rack the instruments start the chain";

impl Main {
    /// Adds a slot at `at` and loads `identifier` into it (from `source` only, when given)
    /// as a pick does. The slot joins the chain, and the editor shows it, once the plugin
    /// has loaded; until then it is unwired, and a load that fails removes it.
    pub(crate) fn add_slot(
        &mut self,
        shared: &Shared,
        at: Position,
        identifier: &str,
        source: Option<&str>,
    ) -> Result<SlotId, String> {
        if self.slots.len() >= MAX_SLOTS {
            return Err(format!("a rack holds at most {MAX_SLOTS} slots"));
        }
        // Where it would go, tried on a copy of the chain with an ID no slot has.
        let kind = shared.spec.kind;
        let probe = SlotId(u32::MAX);
        let at = self.layered(kind, identifier, at);
        let mut chain = self.topology.clone();
        chain.insert(probe, at).map_err(|error| error.to_string())?;
        let role = SlotRole::at(kind, &chain, probe);
        if !sources_lead(&chain, |id| self.role_of(id).unwrap_or(role)) {
            return Err(SOURCES_LEAD.to_owned());
        }
        let (inputs, outputs) = role.buses(kind, &shared.layout());
        let id = self
            .graph
            .insert(self.template.make(inputs, outputs))
            .map_err(|error| error.to_string())?;
        let mut rack_slot = self.new_rack_slot(id, role);
        rack_slot.placing = Some(at);
        self.slots.insert(id, rack_slot);
        self.chain_error = None;
        if let Err(error) = self.pick(shared, id, Wanted::plugin(identifier, source)) {
            self.discard_unplaced(shared, id);
            return Err(error);
        }
        Ok(id)
    }

    /// Where a plugin added at `at` goes: in an instrument rack an instrument added after
    /// the instruments is layered beside them (after them it would take their audio and
    /// drop it); anything else goes where it was asked to.
    fn layered(&self, kind: RackKind, identifier: &str, at: Position) -> Position {
        let instrument = kind == RackKind::Instrument
            && self
                .installed
                .catalog()
                .find(identifier)
                .is_some_and(|plugin| catalog::kind_of(plugin) == Kind::Instrument);
        if instrument {
            beside_the_instruments(&self.topology, at)
        } else {
            at
        }
    }

    fn role_of(&self, id: SlotId) -> Option<SlotRole> {
        self.slots.get(&id).map(|slot| slot.role)
    }

    /// Puts slot `id` in the chain where it was added, once its first load succeeded, and
    /// selects it: the old slot's editor leaves, and the load opens the new one's.
    pub(super) fn place(&mut self, shared: &Shared, id: SlotId) {
        let Some(at) = self.slots.get_mut(&id).and_then(|slot| slot.placing.take()) else {
            return;
        };
        // The chain may have changed while it loaded: then it goes at the end.
        if let Err(error) = self.topology.insert(id, at) {
            log::info!("rack: {id} goes at the end of the chain: {error}");
            let end = Position::Step(self.topology.steps().len());
            if let Err(error) = self.topology.insert(id, end) {
                log::error!("rack: {id} isn't in the chain: {error}");
            }
        }
        if let Some((editor, slot)) = self.editor_and_slot() {
            editor.plugin_leaving(slot);
        }
        self.selected = Some(id);
        shared.host_state.mark_dirty();
    }

    /// Drops a slot added to the chain whose plugin didn't load.
    pub(super) fn discard_unplaced(&mut self, shared: &Shared, id: SlotId) {
        if self.slots.get(&id).is_some_and(|slot| !slot.is_placed()) {
            self.drop_slot(shared, id);
        }
    }

    /// Takes slot `id` out of the chain: its macros are unmapped (their mapping
    /// remembered for a swap back), its editor closes, and the slot beside it is selected.
    /// The rack's only slot is emptied instead.
    pub(crate) fn remove_slot(&mut self, shared: &Shared, id: SlotId) -> Result<(), String> {
        if !self.slots.contains_key(&id) {
            return Err(format!("the rack has no {id}"));
        }
        if self.slots.len() == 1 {
            self.unload(shared, id);
            return Ok(());
        }
        let order: Vec<SlotId> = self.topology.slots().collect();
        let at = order.iter().position(|slot| *slot == id);
        let neighbour = at.and_then(|at| {
            order
                .get(at + 1)
                .or_else(|| at.checked_sub(1).and_then(|before| order.get(before)))
                .copied()
        });
        let selected = self.selected == Some(id);
        if selected && let Some((editor, slot)) = self.editor_and_slot() {
            editor.plugin_leaving(slot);
        }
        if let Some(key) = self.mapping_key(id) {
            self.memory.remember(&key, id, &self.macros);
        }
        self.drop_slot(shared, id);
        if selected {
            self.selected = neighbour.or_else(|| self.topology.slots().next());
            if let Some((editor, slot)) = self.editor_and_slot() {
                editor.plugin_changed(slot, shared);
            }
        }
        Ok(())
    }

    /// Takes slot `id` out of the graph, the chain and the macros.
    fn drop_slot(&mut self, shared: &Shared, id: SlotId) {
        self.end_gestures(shared, Some(id));
        self.abandon_load(id);
        self.close_child_editor(id);
        self.slots.remove(&id);
        self.topology.remove(id);
        if let Err(error) = self.graph.remove(id) {
            log::warn!("rack: {error}");
        }
        self.macros.clear_slot(id);
        self.rewire();
        self.sync_macros(shared);
    }

    /// Moves slot `id` to `to` (a place as the chain is once the slot is out).
    pub(crate) fn move_slot(
        &mut self,
        shared: &Shared,
        id: SlotId,
        to: Position,
    ) -> Result<(), String> {
        let mut chain = self.topology.clone();
        chain.move_to(id, to).map_err(|error| error.to_string())?;
        if shared.spec.kind == RackKind::Instrument
            && !sources_lead(&chain, |slot| {
                self.role_of(slot).unwrap_or(SlotRole::Processor)
            })
        {
            return Err(SOURCES_LEAD.to_owned());
        }
        self.topology = chain;
        self.rewire();
        // Slot labels in macro names follow the order.
        self.sync_macros(shared);
        Ok(())
    }

    /// Shows slot `id` in the editor: the old slot's plugin editor closes and the new
    /// one's opens.
    pub(crate) fn select(&mut self, shared: &Shared, id: SlotId) -> Result<(), String> {
        if !self.slots.get(&id).is_some_and(|slot| slot.is_placed()) {
            return Err(format!("the rack has no {id} in its chain"));
        }
        if self.selected == Some(id) {
            return Ok(());
        }
        if let Some((editor, slot)) = self.editor_and_slot() {
            editor.plugin_leaving(slot);
        }
        self.selected = Some(id);
        if let Some((editor, slot)) = self.editor_and_slot() {
            editor.plugin_changed(slot, shared);
        }
        Ok(())
    }

    /// The user's bypass of slot `id`.
    pub(crate) fn set_slot_bypass(&mut self, id: SlotId, on: bool) -> Result<(), String> {
        self.slots.get_mut(&id).ok_or(NO_SLOT)?.settings.bypass = on;
        self.rewire();
        Ok(())
    }

    /// The user's solo of slot `id`.
    pub(crate) fn set_solo(&mut self, id: SlotId, on: bool) -> Result<(), String> {
        self.slots.get_mut(&id).ok_or(NO_SLOT)?.settings.solo = on;
        self.rewire();
        Ok(())
    }

    /// Slot `id`'s plugin's share of its output, 0 to 1.
    pub(crate) fn set_mix(&mut self, id: SlotId, mix: f32) -> Result<(), String> {
        if !mix.is_finite() {
            return Err("a mix is a number from 0 to 1".into());
        }
        self.graph.slot_mut(id).ok_or(NO_SLOT)?.set_mix(mix);
        Ok(())
    }

    /// The chain's tail at `sample_rate`, in samples: serial slots' tails add up, and a
    /// split takes its longest lane's.
    pub(super) fn chain_tail(&self, sample_rate: f64) -> u32 {
        chain_tail(&self.topology, |id| {
            self.graph
                .slot(id)
                .and_then(Slot::plugin)
                .and_then(|plugin| plugin.tail(sample_rate))
                .map_or(0, Tail::clap_frames)
        })
    }
}

/// Where an instrument asked for at `at` goes in an instrument rack's `topology`: there,
/// if it starts the chain; otherwise in a lane of its own beside the first instrument.
fn beside_the_instruments(topology: &Topology, at: Position) -> Position {
    let Some(first) = topology.heads().first().copied() else {
        return at;
    };
    let mut chain = topology.clone();
    let probe = SlotId(u32::MAX);
    if chain.insert(probe, at).is_ok() && chain.heads().contains(&probe) {
        at
    } else {
        Position::ParallelTo(first)
    }
}

/// `topology`'s tail from each slot's, in samples; an infinite one
/// ([`Tail::clap_frames`]) stays infinite.
fn chain_tail(topology: &Topology, tail: impl Fn(SlotId) -> u32) -> u32 {
    let infinite = Tail::Infinite.clap_frames();
    let add = |a: u32, b: u32| a.saturating_add(b).min(infinite);
    topology.steps().iter().fold(0, |total, step| {
        let step = match step {
            Step::Slot(id) => tail(*id),
            Step::Split(lanes) => lanes
                .iter()
                .map(|lane| lane.iter().fold(0, |sum, id| add(sum, tail(*id))))
                .max()
                .unwrap_or(0),
        };
        add(total, step)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_instrument_added_after_the_instruments_is_layered_beside_them() {
        let s = SlotId;
        let chain = Topology::from_steps(vec![Step::Slot(s(1)), Step::Slot(s(2))]).unwrap();
        // At the end, after an effect: beside the first instrument instead.
        assert_eq!(
            beside_the_instruments(&chain, Position::Step(2)),
            Position::ParallelTo(s(1))
        );
        // At the start, or beside the instrument: where it was asked.
        assert_eq!(
            beside_the_instruments(&chain, Position::Step(0)),
            Position::Step(0)
        );
        assert_eq!(
            beside_the_instruments(&chain, Position::ParallelTo(s(1))),
            Position::ParallelTo(s(1))
        );
        assert_eq!(
            beside_the_instruments(&Topology::default(), Position::Step(0)),
            Position::Step(0)
        );
    }

    #[test]
    fn tails_add_up_along_the_chain_and_a_split_takes_its_longest_lane() {
        let s = SlotId;
        let chain = Topology::from_steps(vec![
            Step::Slot(s(1)),
            Step::Split(vec![vec![s(2), s(3)], vec![s(4)]]),
        ])
        .unwrap();
        let tails = |id: SlotId| [0, 10, 20, 30, 40][id.0 as usize];
        assert_eq!(chain_tail(&chain, tails), 10 + 50);
        let infinite = Tail::Infinite.clap_frames();
        assert_eq!(
            chain_tail(&chain, |id| if id == s(3) { infinite } else { 1 }),
            infinite
        );
        assert_eq!(chain_tail(&Topology::default(), tails), 0);
    }
}
