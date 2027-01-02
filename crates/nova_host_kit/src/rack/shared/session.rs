//! The rack's state: what a session saves, and restoring it (on the main thread).

use std::sync::atomic::Ordering;

use super::{Main, Shared, SlotRole, Start, Wanted};
use crate::macros::MappingMemory;
use crate::plugin::Isolation;
use crate::slot::Placeholder;
use crate::slot_graph::{SlotId, Step, Topology};
use crate::snapshot::{PluginIdentity, RackSettings, RackSnapshot, SlotSettings};
use crate::source::WatchedBundleSource;

impl Main {
    /// The rack's state: the chain's slots in chain order, each with its plugin's state.
    /// A slot still loading its first plugin isn't in the chain yet, and isn't saved.
    pub(crate) fn snapshot(&mut self, shared: &Shared) -> RackSnapshot {
        self.take_macro_values(shared);
        let order: Vec<SlotId> = self.topology.slots().collect();
        let mut slots = Vec::with_capacity(order.len());
        let mut states = Vec::with_capacity(order.len());
        for id in order {
            let (Some(slot), Some(rack_slot)) = (self.graph.slot_mut(id), self.slots.get(&id))
            else {
                continue;
            };
            let (input, output) = slot.user_matrices();
            slots.push(SlotSettings {
                id,
                input_matrix: input.cloned(),
                output_matrix: output.cloned(),
                bound: rack_slot.binding.bound().cloned(),
                mix: slot.mix(),
                state_length: 0,
                ..rack_slot.settings.clone()
            });
            states.push(slot.plugin_state());
        }
        let saved: Vec<SlotId> = slots.iter().map(|slot| slot.id).collect();
        RackSnapshot {
            settings: RackSettings {
                topology: self.topology.clone(),
                selected: self.selected.filter(|id| saved.contains(id)),
                slots,
                editor_window: self.settings.editor_window,
                macros: self.macros.mappings(),
                macro_values: self.macros.values(),
                remembered: self.memory.entries().to_vec(),
                latency: self.settings.latency,
                bypass: shared.bypass.load(Ordering::Acquire),
                midi: shared.midi_learn.bindings(),
                extra: self.settings.extra.clone(),
            },
            states,
        }
    }

    /// Replaces the rack's slots, chain and macros with a saved state's, and loads each
    /// slot's plugin with its state. A plugin runs in process only where the user allowed
    /// it on this machine, and a watched build resumes only for a bundle the user chose
    /// here. A state without slots leaves one empty slot.
    pub(crate) fn apply_snapshot(&mut self, shared: &Shared, snapshot: RackSnapshot) {
        let RackSnapshot { settings, states } = snapshot;
        let RackSettings {
            topology,
            selected,
            slots: saved,
            editor_window,
            macros,
            macro_values,
            remembered,
            latency,
            bypass,
            midi,
            extra,
        } = settings;
        let mut saved: Vec<(SlotSettings, Vec<u8>)> = saved
            .into_iter()
            .zip(states.into_iter().chain(std::iter::repeat_with(Vec::new)))
            .collect();
        let topology = if saved.is_empty() {
            let id = self.selected.unwrap_or(SlotId::FIRST);
            saved.push((
                SlotSettings {
                    id,
                    isolation: self.settings.isolation,
                    ..SlotSettings::default()
                },
                Vec::new(),
            ));
            Topology::from_steps(vec![Step::Slot(id)]).unwrap_or_default()
        } else {
            topology
        };
        self.graph.set_latency_mode(latency);
        self.settings.latency = latency;
        self.settings.extra = extra;
        // The plugins playing now go, with their editors.
        let current: Vec<SlotId> = self.slots.keys().copied().collect();
        for id in current {
            self.abandon_load(id);
            self.close_child_editor(id);
        }
        let kind = shared.spec.kind;
        let wanted: Vec<SlotId> = saved.iter().map(|(slot, _)| slot.id).collect();
        for id in self.graph.ids().collect::<Vec<_>>() {
            let keeps = wanted.contains(&id)
                && self.slots.get(&id).map(|slot| slot.role)
                    == Some(SlotRole::at(kind, &topology, id));
            if !keeps {
                self.slots.remove(&id);
                if let Err(error) = self.graph.remove(id) {
                    log::warn!("rack: {error}");
                }
            }
        }
        for (settings, _) in &saved {
            self.restore_slot(shared, &topology, settings);
        }
        self.topology = topology;
        self.selected = selected
            .filter(|id| self.slots.contains_key(id))
            .or_else(|| self.topology.slots().next());
        self.macros.restore(&macros, &macro_values);
        self.memory = MappingMemory::from_saved(remembered);
        shared.midi_learn.cancel();
        shared.midi_learn.restore(&midi);
        shared.publish_values(self.values_generation, || {
            shared.bypass.store(bypass, Ordering::Release);
        });
        self.rack_bypass = shared.bypass.load(Ordering::Acquire);
        self.show_editor_window(shared, editor_window);
        self.announce_names = true;
        self.rewire();
        for (settings, state) in saved {
            self.restore_plugin(shared, settings, state);
        }
        self.sync_macros(shared);
        self.rewire();
        if let Some((editor, slot)) = self.editor_and_slot() {
            editor.plugin_changed(slot, shared);
        }
    }

    /// Makes (or empties) slot `saved.id` as saved, its plugin not loaded yet.
    fn restore_slot(&mut self, shared: &Shared, topology: &Topology, saved: &SlotSettings) {
        let id = saved.id;
        let kind = shared.spec.kind;
        let role = SlotRole::at(kind, topology, id);
        if self.graph.slot(id).is_none() {
            let (inputs, outputs) = role.buses(kind, &shared.layout());
            if let Err(error) = self
                .graph
                .insert_as(id, self.template.make(role, inputs, outputs))
            {
                log::error!("rack: {id} isn't restored: {error}");
                return;
            }
        }
        // In process only where the user allowed this plugin in process on this machine.
        let isolation = match &saved.plugin {
            Some(identity) if self.trust.allows_in_process(&identity.identifier()) => {
                saved.isolation
            }
            _ => Isolation::OutOfProcess,
        };
        let mut rack_slot = self.new_rack_slot(id, role);
        rack_slot.settings = SlotSettings {
            isolation,
            ..saved.clone()
        };
        rack_slot.binding.restore(
            saved.bound.clone(),
            saved.plugin.as_ref().map(PluginIdentity::identifier),
        );
        rack_slot.binding.pinned = saved.pinned;
        rack_slot.binding.auto_follow = saved.auto_follow;
        let Some(slot) = self.graph.slot_mut(id) else {
            return;
        };
        slot.unload();
        slot.restore_matrices(saved.input_matrix.clone(), saved.output_matrix.clone());
        slot.set_standby(false);
        slot.set_mix(saved.mix);
        slot.options_mut().isolation = isolation;
        // A watched build resumes only for a bundle the user chose here.
        if saved.watch
            && let Some(identity) = &saved.plugin
            && self.trust.is_approved_bundle(&identity.path)
        {
            let helper = slot.options().helper.as_deref();
            rack_slot.dev = Some(WatchedBundleSource::new(identity.path.clone(), helper));
        }
        self.slots.insert(id, rack_slot);
    }

    /// Loads slot `saved.id`'s plugin with its saved state; a plugin that can't be loaded
    /// stays as a placeholder, with its state, for saving.
    fn restore_plugin(&mut self, shared: &Shared, saved: SlotSettings, state: Vec<u8>) {
        let id = saved.id;
        let Some(identity) = saved.plugin else {
            return;
        };
        let identifier = identity.identifier();
        let Err(error) = self.load(
            shared,
            id,
            Wanted::plugin(&identifier, None),
            Start::Session(state.clone()),
        ) else {
            return;
        };
        log::warn!("rack: {id}: {error}");
        if let Some(slot) = self.graph.slot_mut(id)
            && slot.placeholder().is_none()
        {
            slot.set_placeholder(Some(Placeholder {
                description: identity.to_description(),
                version: identity.version.clone(),
                state,
                reason: error,
            }));
        }
        if let Some(rack_slot) = self.slots.get_mut(&id) {
            rack_slot.settings.plugin = Some(identity);
        }
    }
}
