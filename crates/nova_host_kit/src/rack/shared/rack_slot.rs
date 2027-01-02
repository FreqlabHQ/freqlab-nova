//! What the rack keeps for each slot beside the slot itself (its plugin's binding, the
//! build it watches, a load in progress, what went wrong, its settings), and how it makes
//! slots.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nova_plugin_host::PortShape;
use serde::Serialize;

use super::loading::Loading;
use super::presets::RackPresets;
use crate::binding::Binding;
use crate::changes::ChangeSummary;
use crate::hooks::{LoadGate, OutputPolicy};
use crate::macros::MacroMapping;
use crate::plugin::{EditorWindow, Isolation, LoadOptions};
use crate::rack::RackKind;
use crate::rack::layout::RackLayout;
use crate::rematch::ParamShape;
use crate::slot::{LatencyMode, Slot, SlotConfig};
use crate::slot_graph::{Position, SlotId, Topology};
use crate::snapshot::SlotSettings;
use crate::source::WatchedBundleSource;

/// What a slot does in the chain. It is fixed when the slot is made, because it picks the
/// slot's buses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum SlotRole {
    /// Starts the audio, with no main input: an instrument rack's instruments.
    Source,
    /// Takes the audio before it.
    Processor,
}

impl SlotRole {
    /// The role of slot `id` in `topology`, in a rack of `kind`: in an instrument rack the
    /// slots that start the chain are its instruments.
    pub(crate) fn at(kind: RackKind, topology: &Topology, id: SlotId) -> Self {
        if kind == RackKind::Instrument && topology.heads().contains(&id) {
            Self::Source
        } else {
            Self::Processor
        }
    }

    /// The slot's buses in a rack of `kind` whose buses are `layout`. A processor in an
    /// instrument rack takes the main output's shape as its input, and no sidechain.
    pub(crate) fn buses(
        self,
        kind: RackKind,
        layout: &RackLayout,
    ) -> (Vec<PortShape>, Vec<PortShape>) {
        let (inputs, outputs) = layout.shapes();
        if kind == RackKind::Instrument && self == Self::Processor {
            (outputs.first().cloned().into_iter().collect(), outputs)
        } else {
            (inputs, outputs)
        }
    }
}

/// Whether every source in `topology` starts it, as an instrument rack needs: a source
/// further along would cut off the audio before it.
pub(crate) fn sources_lead(topology: &Topology, role_of: impl Fn(SlotId) -> SlotRole) -> bool {
    let heads = topology.heads();
    topology
        .slots()
        .all(|id| role_of(id) == SlotRole::Processor || heads.contains(&id))
}

/// A build's macro mapping: its slot's mappings, each one's value, and the build's
/// parameters.
pub(super) type BuildMapping = (Vec<MacroMapping>, Vec<f64>, Vec<ParamShape>);

/// What the rack keeps for one slot.
pub(crate) struct RackSlot {
    pub(crate) role: SlotRole,
    /// The slot's settings as the user left them: its plugin, where it runs, watching,
    /// pinning, following, bypass and solo. Its matrices, mix and binding live in the slot
    /// and its binding, and are read when the rack saves.
    pub(crate) settings: SlotSettings,
    /// The development build the slot watches.
    pub(crate) dev: Option<WatchedBundleSource>,
    /// The hosted build's mappable parameters, to tell what the next build added.
    pub(super) known: Vec<ParamShape>,
    /// What the slot follows, and whether it is in standby.
    pub(crate) binding: Binding,
    /// Until when the slot shows as reloading.
    pub(super) reloading_until: Option<Instant>,
    /// What the last new build changed.
    pub(crate) changes: Option<ChangeSummary>,
    /// The mapping the build to roll back to had.
    pub(super) last_good_macros: Option<BuildMapping>,
    /// The last thing that went wrong, for the slot's status light.
    pub(crate) error: Option<String>,
    /// A user's pick still loading.
    pub(super) loading: Option<Loading>,
    /// The hosted plugin's presets and the user's.
    pub(crate) presets: RackPresets,
    /// Where the slot goes in the chain once its first load succeeds: a slot added to the
    /// chain stays unwired until then, and a load that fails removes it.
    pub(super) placing: Option<Position>,
}

impl RackSlot {
    pub(super) fn new(role: SlotRole, settings: SlotSettings, data: Option<&Path>) -> Self {
        Self {
            role,
            settings,
            dev: None,
            known: Vec::new(),
            binding: Binding::default(),
            reloading_until: None,
            changes: None,
            last_good_macros: None,
            error: None,
            loading: None,
            presets: RackPresets::new(data),
            placing: None,
        }
    }

    /// Whether the slot is in the chain, not waiting for its first load.
    pub(crate) fn is_placed(&self) -> bool {
        self.placing.is_none()
    }
}

/// The rack's own settings; each slot's are its [`RackSlot`]'s.
#[derive(Debug, Clone, Default)]
pub(crate) struct RackWide {
    /// Where a hosted editor shows when it can't be embedded.
    pub(crate) editor_window: EditorWindow,
    /// How latency is reported.
    pub(crate) latency: LatencyMode,
    /// Where a new slot's plugin runs until the user chooses.
    pub(crate) isolation: Isolation,
    /// Product-specific settings, kept as given.
    pub(crate) extra: serde_json::Value,
}

/// How the rack makes its slots: each loads, is gated and guards its output alike.
pub(crate) struct SlotTemplate {
    /// How a new slot loads; each slot keeps its own copy, changed per plugin.
    pub(crate) options: LoadOptions,
    pub(super) gate: Option<Arc<dyn LoadGate>>,
    pub(super) policy: Option<Arc<dyn OutputPolicy>>,
    pub(super) crossfade: Duration,
    /// The rack's items in the plugins' context menus.
    pub(super) menu_items: Vec<nova_plugin_host::MenuItem>,
    /// The track the rack is on, when the host said (see `track`).
    pub(super) track: Option<nova_plugin_host::TrackInfo>,
}

impl SlotTemplate {
    /// An empty slot for `role` with these buses. The graph reports the latency (padding
    /// to a fixed budget); its slots report theirs exactly. An empty source plays nothing:
    /// the rack's notes and audio input don't come straight back out of an instrument
    /// rack with no instrument, as they would through an empty effect.
    pub(super) fn make(
        &self,
        role: SlotRole,
        inputs: Vec<PortShape>,
        outputs: Vec<PortShape>,
    ) -> Slot {
        let mut slot = Slot::new(
            SlotConfig {
                inputs,
                outputs,
                crossfade: self.crossfade,
                latency: LatencyMode::Exact,
            },
            self.options.clone(),
        );
        slot.set_gate(self.gate.clone());
        slot.set_policy(self.policy.clone());
        slot.set_context_menu_items(self.menu_items.clone());
        slot.set_track_info(self.track.clone());
        slot.set_through_when_empty(role == SlotRole::Processor);
        slot
    }
}

#[cfg(test)]
mod tests {
    use nova_plugin_api::layout::{ChannelLayout, IoConfig};

    use super::*;
    use crate::rack::RackAudio;
    use crate::slot_graph::Step;

    static INSTRUMENT: [IoConfig; 1] = [IoConfig {
        input: None,
        output: &ChannelLayout::STEREO,
    }];

    #[test]
    fn an_instrument_racks_instruments_start_its_chain() {
        let s = SlotId;
        let layered = Topology::from_steps(vec![
            Step::Split(vec![vec![s(1)], vec![s(2), s(3)]]),
            Step::Slot(s(4)),
        ])
        .unwrap();
        let role = |id| SlotRole::at(RackKind::Instrument, &layered, id);
        assert_eq!(role(s(1)), SlotRole::Source);
        assert_eq!(role(s(2)), SlotRole::Source);
        assert_eq!(role(s(3)), SlotRole::Processor);
        assert_eq!(role(s(4)), SlotRole::Processor);
        assert_eq!(
            SlotRole::at(RackKind::Effect, &layered, s(1)),
            SlotRole::Processor
        );
        assert!(sources_lead(&layered, role));
        let effect_first = Topology::from_steps(vec![
            Step::Slot(s(4)),
            Step::Split(vec![vec![s(1)], vec![s(2), s(3)]]),
        ])
        .unwrap();
        assert!(!sources_lead(&effect_first, role));

        let layout = RackLayout::declared(RackKind::Instrument, &RackAudio::new(&INSTRUMENT, &[]));
        let (inputs, outputs) = SlotRole::Source.buses(RackKind::Instrument, &layout);
        assert!(inputs.is_empty());
        assert_eq!(outputs.len(), 1);
        let (inputs, outputs) = SlotRole::Processor.buses(RackKind::Instrument, &layout);
        assert_eq!(
            inputs, outputs,
            "an effect after the instrument takes its output"
        );
    }
}
