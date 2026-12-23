//! What a slot reports: diagnostics for the panel, and the hosted build's profile for the
//! "what changed" summary.

use super::{Slot, counts};
use crate::changes::BuildProfile;
use crate::diagnostics::{ASSUMED_SAMPLE_RATE, Diagnostics};
use crate::plugin::Isolation;
use crate::rematch::ParamShape;

impl Slot {
    /// What the diagnostics panel shows.
    pub fn diagnostics(&mut self) -> Diagnostics {
        let load = self.meter.take();
        let mut diagnostics = Diagnostics {
            load,
            timings: self.timings,
            log: self.log.entries().cloned().collect(),
            reported_latency: self.reported_latency(),
            ..Diagnostics::default()
        };
        let sample_rate = self.sample_rate().unwrap_or(ASSUMED_SAMPLE_RATE);
        if let Some(current) = &self.current {
            let plugin = &current.plugin;
            let description = plugin.description();
            diagnostics.name = plugin.name();
            diagnostics.format = description.format.name().into();
            diagnostics.version = current.version.clone();
            diagnostics.isolation = match plugin.isolation() {
                Isolation::InProcess => "in-process".into(),
                Isolation::OutOfProcess => "out-of-process".into(),
            };
            diagnostics.process_id = plugin.process_id();
            diagnostics.inputs = counts(&current.inputs);
            diagnostics.outputs = counts(&current.outputs);
            diagnostics.midi_input = current.events;
            diagnostics.params = plugin.params().len();
            diagnostics.thread_violations = plugin.thread_violations();
            diagnostics.dropouts = plugin.dropouts();
            diagnostics.tail = plugin.tail(sample_rate).map(|tail| format!("{tail:?}"));
            diagnostics.latency = self.plugin_latency().unwrap_or(0);
        }
        diagnostics
    }

    /// The hosted plugin's own latency, while active.
    fn plugin_latency(&self) -> Option<u32> {
        let active = self.active.as_ref()?;
        let chain = active.chain.as_ref()?;
        active
            .graph
            .node_info(chain.plugin())
            .map(|info| info.latency)
    }

    /// The hosted build's shape: parameters, buses, note ports, latency, tail and editor
    /// size, to compare with the next build's.
    pub fn profile(&self) -> Option<BuildProfile> {
        let current = self.current.as_ref()?;
        let plugin = &current.plugin;
        let sample_rate = self.sample_rate().unwrap_or(ASSUMED_SAMPLE_RATE);
        let ports = plugin.description().ports.as_ref();
        Some(BuildProfile {
            version: current.version.clone(),
            params: plugin.params().iter().map(ParamShape::of).collect(),
            inputs: counts(&current.inputs),
            outputs: counts(&current.outputs),
            note_inputs: ports.map_or(u32::from(current.events), |p| p.note_inputs),
            note_outputs: ports.map_or(0, |p| p.note_outputs),
            dialects_in: current.dialects_in,
            dialects_out: ports.map_or(0, |p| p.note_dialects_out),
            latency: self.plugin_latency(),
            tail: plugin.tail(sample_rate).map(crate::changes::tail_samples),
            editor: plugin.editor_size().map(|size| [size.width, size.height]),
        })
    }
}
