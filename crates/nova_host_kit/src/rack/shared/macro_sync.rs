//! The macro bank published to the processor and the host: targets, values, names.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

use nova_plugin_api::ParamRescanFlags;

use super::macro_cell::CellTarget;
use super::{Main, Shared};
use crate::lock::lock;
use crate::slot::Slot;
use crate::slot_graph::SlotId;

impl Main {
    /// Publishes the bank to the processor and the host (names, values).
    pub(crate) fn sync_macros(&mut self, shared: &Shared) {
        for (slot, cell) in self.macros.slots().iter().zip(&shared.macros) {
            // A mapping to a slot the graph no longer has drives nothing.
            let target = slot.target.as_ref().filter(|target| target.present);
            cell.set_target(target.and_then(|target| {
                Some(CellTarget {
                    to: self.graph.param_target(target.slot)?,
                    param_id: target.param_id(),
                    min: target.shape.min,
                    max: target.shape.max,
                    stepped: target.shape.stepped,
                })
            }));
            shared.publish_values(self.values_generation, || cell.value.set(slot.value));
            cell.pending.store(true, Ordering::Release);
        }
        let labels = self.slot_labels();
        *lock(&shared.names) = (0..self.macros.len())
            .map(|i| self.macros.name_with(i, |slot| labels.get(&slot).cloned()))
            .collect();
        shared
            .host_params
            .rescan(ParamRescanFlags::INFO | ParamRescanFlags::TEXT | ParamRescanFlags::VALUES);
        if !shared.active.load(Ordering::Acquire) {
            self.apply_macros_inactive(shared);
        }
    }
    /// While inactive there are no blocks to carry macro values: set them directly on
    /// each macro's slot's plugin.
    pub(crate) fn apply_macros_inactive(&mut self, shared: &Shared) {
        for cell in &shared.macros {
            if cell.pending.swap(false, Ordering::AcqRel)
                && let Some(plain) = cell.plain()
                && let Some(plugin) = self
                    .graph
                    .slot_mut(plain.to.slot())
                    .and_then(Slot::plugin_mut)
                && let Err(error) = plugin.set_param(plain.param_id, plain.value)
            {
                log::debug!("rack: the hosted plugin refused a macro's value: {error}");
            }
        }
    }
    /// Reads the macro values the host set into the bank (before saving).
    pub(super) fn take_macro_values(&mut self, shared: &Shared) {
        for (index, cell) in shared.macros.iter().enumerate() {
            self.macros.set_value(index, cell.value.get());
        }
    }

    /// Each slot's name for a macro's: its plugin's, numbered in chain order when two
    /// slots host the same plugin (`Serum 2`).
    pub(crate) fn slot_labels(&self) -> BTreeMap<SlotId, String> {
        let named: Vec<(SlotId, String)> = self
            .topology
            .slots()
            .filter_map(|id| {
                let plugin = self.graph.slot(id).and_then(Slot::plugin)?;
                Some((id, plugin.name()))
            })
            .collect();
        let mut labels = BTreeMap::new();
        for (id, name) in &named {
            let same: Vec<_> = named.iter().filter(|(_, other)| other == name).collect();
            let label = match same.iter().position(|(other, _)| other == id) {
                Some(at) if same.len() > 1 => format!("{name} {}", at + 1),
                _ => name.clone(),
            };
            labels.insert(*id, label);
        }
        labels
    }
}
