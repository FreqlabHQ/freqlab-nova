//! The control inputs and their shadows: the last value the host wrote to each.
//!
//! The host's control port buffers are the host's. When the plugin's value changes for
//! its own reasons (a state, a preset, its editor), the port keeps its old value, and
//! passing every port value on each `run` would push that stale value back. So a port
//! counts only when the host moved it: when it differs from its shadow.
//!
//! The shadows live as long as the instance, not one activation. A port the host moves
//! while the plugin is inactive reaches the plugin through the inactive processor before
//! a state is saved and at activation, so a state saved then has the host's value.

use std::sync::atomic::Ordering;

use nova_lv2_sys::ports::{ENABLED, FREE_WHEELING};
use nova_plugin_api::{InputEvent, InputEventBlock, ParamValueEvent, PluginParamsQuery};

use crate::instance::{Instance, RENDER_OFFLINE, RENDER_REALTIME};
use crate::ports::PortMap;

/// Every control input's shadow.
#[derive(Debug, Clone)]
pub(crate) struct Controls {
    /// Each parameter's, as `PortMap::inputs` lists them.
    shadows: Vec<f32>,
    enabled: f32,
    free_wheeling: f32,
}

impl Controls {
    /// The shadows of a new instance: the plugin's own values, which the Turtle's defaults
    /// the host starts its ports at are. `[non-realtime]`
    pub(crate) fn new(params: &dyn PluginParamsQuery, map: &PortMap) -> Self {
        let plain = |id: u32| -> f32 {
            params
                .get_value(id)
                .map_or(f32::NAN, |value| params.plain_value(id, value) as f32)
        };
        Self {
            shadows: map.inputs.iter().map(|&(_, id)| plain(id)).collect(),
            enabled: map
                .bypass
                .map_or(1.0, |id| if plain(id) > 0.5 { 0.0 } else { 1.0 }),
            free_wheeling: 0.0,
        }
    }

    /// The host's port values as they are, without passing them on: after a restore, so
    /// the state's values stand whichever order the host applied state and ports in.
    /// `[realtime-safe]`
    pub(crate) fn rebase(&mut self, instance: &Instance) {
        let ports = &instance.ports;
        for (shadow, &(port, _)) in self.shadows.iter_mut().zip(&instance.map.inputs) {
            if let Some(value) = ports.read_control(port) {
                *shadow = value;
            }
        }
        if let Some(value) = ports.read_control(ENABLED) {
            self.enabled = value;
        }
    }

    /// Each control input the host moved since the last look, as a parameter change at
    /// the block's start; a free-wheeling change becomes a render mode for the main
    /// thread. An unconnected port keeps its shadow. `[realtime-safe]`
    pub(crate) fn read<'a>(&mut self, instance: &Instance, block: &mut InputEventBlock<'a>) {
        if instance.requests.rebase.swap(false, Ordering::AcqRel) {
            self.rebase(instance);
        }
        let ports = &instance.ports;
        let params = instance.caps.params.as_ref();
        let change = |param_id: u32, value: f64| {
            InputEvent::ParamValue(ParamValueEvent {
                time: 0,
                param_id,
                value,
                note_id: -1,
                port_index: -1,
                channel: -1,
                key: -1,
            })
        };
        for (shadow, &(port, id)) in self.shadows.iter_mut().zip(&instance.map.inputs) {
            let Some(value) = ports.read_control(port) else {
                continue;
            };
            if value.to_bits() == shadow.to_bits() || !value.is_finite() {
                continue;
            }
            *shadow = value;
            block.push(change(id, params.host_value(id, f64::from(value))));
        }
        if let (Some(value), Some(bypass)) = (ports.read_control(ENABLED), instance.map.bypass)
            && (value > 0.5) != (self.enabled > 0.5)
        {
            self.enabled = value;
            let bypassed = if value > 0.5 { 0.0 } else { 1.0 };
            block.push(change(bypass, params.host_value(bypass, bypassed)));
        }
        if let Some(value) = ports.read_control(FREE_WHEELING)
            && (value > 0.5) != (self.free_wheeling > 0.5)
        {
            self.free_wheeling = value;
            let mode = if value > 0.5 {
                RENDER_OFFLINE
            } else {
                RENDER_REALTIME
            };
            instance.requests.render_mode.store(mode, Ordering::Release);
        }
    }
}
