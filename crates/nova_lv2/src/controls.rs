//! The control inputs and their shadows: the last value the host wrote to each.
//!
//! The host's control port buffers are the host's. When the plugin's value changes for
//! its own reasons (a state, a preset, its editor), the port keeps its old value, and
//! passing every port value on each `run` would push that stale value back. So a port
//! counts only when the host moved it: when it differs from its shadow.
//!
//! The shadows live as long as the instance, not one activation: a port the host moves
//! while the plugin is inactive reaches it at the next `run`. Port buffers are only read
//! in `run`, as LV2 allows.
//!
//! After a restore, each parameter the restored state changed takes the host's port
//! value at the next `run` as its shadow, without passing it on: hosts that apply the
//! state before the ports they saved beside it (lilv's order) would otherwise replace a
//! value the state set with a stale port value. A parameter the state left as it was keeps
//! counting the host's moves, so a change the host makes just after a restore isn't lost.
//!
//! A value the plugin's editor set is written back to the host's port by the UI
//! (`write_function`) a little later. Until the port comes back with it, the port still
//! holds the old value, or values the editor passed on the way: those aren't the host's
//! moves, so the port waits ([`Echo`]). A port that doesn't come back within the window
//! it is given is taken as it is, as after a restore.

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
    /// Each parameter a restore changed, whose port the next `run` takes as it is.
    restored: Vec<bool>,
    enabled: f32,
    /// The bypass a restore changed: the enabled port is taken as it is.
    enabled_restored: bool,
    free_wheeling: f32,
    /// Each parameter's write-back the host's port hasn't come back with yet, as `inputs`
    /// lists them, then the enabled port's.
    echoes: Vec<Echo>,
}

/// A value the plugin wrote back to a port, which the port is to come back with.
#[derive(Debug, Clone, Copy, Default)]
struct Echo {
    value: f32,
    /// How long the port is waited for, in frames; 0 when it isn't.
    frames_left: u32,
}

/// What a port's value means while an [`Echo`] is waited for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Heard {
    /// No write-back is waiting: the value is the host's.
    Host,
    /// The port hasn't caught up with the write-back: the value is stale.
    Stale,
    /// The port came back with the value, or stopped being waited for: it is the shadow.
    Settled,
}

impl Echo {
    fn heard(&mut self, value: f32, frames: u32) -> Heard {
        if self.frames_left == 0 {
            return Heard::Host;
        }
        if value.to_bits() == self.value.to_bits() {
            self.frames_left = 0;
            return Heard::Settled;
        }
        self.frames_left = self.frames_left.saturating_sub(frames.max(1));
        if self.frames_left == 0 {
            Heard::Settled
        } else {
            Heard::Stale
        }
    }
}

/// The plugin's values of the parameters that have control inputs, in their plain units,
/// and its bypass: what a restore is compared by.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Values {
    params: Vec<f32>,
    bypass: Option<f32>,
}

impl Values {
    /// The plugin's values now. `[non-realtime]`
    pub(crate) fn of(params: &dyn PluginParamsQuery, map: &PortMap) -> Self {
        let plain = |id: u32| -> f32 {
            params
                .get_value(id)
                .map_or(f32::NAN, |value| params.plain_value(id, value) as f32)
        };
        Self {
            params: map.inputs.iter().map(|&(_, id)| plain(id)).collect(),
            bypass: map.bypass.map(plain),
        }
    }
}

impl Controls {
    /// The shadows of a new instance: the plugin's own values, which the Turtle's defaults
    /// the host starts its ports at are. `[non-realtime]`
    pub(crate) fn new(params: &dyn PluginParamsQuery, map: &PortMap) -> Self {
        let values = Values::of(params, map);
        Self {
            echoes: vec![Echo::default(); values.params.len() + 1],
            restored: vec![false; values.params.len()],
            shadows: values.params,
            enabled: values
                .bypass
                .map_or(1.0, |bypass| if bypass > 0.5 { 0.0 } else { 1.0 }),
            enabled_restored: false,
            free_wheeling: 0.0,
        }
    }

    /// Marks each parameter whose value a restore changed from `before` to `after`.
    /// `[non-realtime]`
    pub(crate) fn restored(&mut self, before: &Values, after: &Values) {
        let changed = |old: f32, new: f32| old.to_bits() != new.to_bits();
        for ((mark, old), new) in self
            .restored
            .iter_mut()
            .zip(&before.params)
            .zip(&after.params)
        {
            *mark |= changed(*old, *new);
        }
        if let (Some(old), Some(new)) = (before.bypass, after.bypass) {
            self.enabled_restored |= changed(old, new);
        }
    }

    /// The plugin wrote `value` back to the port of input `slot` (its place in
    /// `PortMap::inputs`, or one past the last for the enabled port): the shadow is the
    /// value, and the port's other values are stale for the next `window` frames or until
    /// it comes back with it. `[realtime-safe]`
    pub(crate) fn expect(&mut self, slot: usize, value: f32, window: u32) {
        if slot == self.shadows.len() {
            self.enabled = value;
        } else if let Some(shadow) = self.shadows.get_mut(slot) {
            *shadow = value;
        }
        if let Some(echo) = self.echoes.get_mut(slot) {
            *echo = Echo {
                value,
                frames_left: window.max(1),
            };
        }
    }

    /// Each control input the host moved since the last look, as a parameter change at
    /// the block's start; a free-wheeling change becomes a render mode for the main
    /// thread. An unconnected port keeps its shadow. `frames` is the host's block, which
    /// the write-backs waited for count down by. `[realtime-safe]`
    pub(crate) fn read<'a>(
        &mut self,
        instance: &Instance,
        block: &mut InputEventBlock<'a>,
        frames: u32,
    ) {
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
        for (((shadow, restored), echo), &(port, id)) in self
            .shadows
            .iter_mut()
            .zip(&mut self.restored)
            .zip(&mut self.echoes)
            .zip(&instance.map.inputs)
        {
            let Some(value) = ports.read_control(port) else {
                continue;
            };
            if std::mem::take(restored) {
                *shadow = value;
                continue;
            }
            match echo.heard(value, frames) {
                Heard::Host => {}
                Heard::Stale => continue,
                Heard::Settled => {
                    *shadow = value;
                    continue;
                }
            }
            if value.to_bits() == shadow.to_bits() || !value.is_finite() {
                continue;
            }
            *shadow = value;
            block.push(change(id, params.host_value(id, f64::from(value))));
        }
        if let (Some(value), Some(bypass)) = (ports.read_control(ENABLED), instance.map.bypass) {
            let heard = self
                .echoes
                .last_mut()
                .map_or(Heard::Host, |echo| echo.heard(value, frames));
            if std::mem::take(&mut self.enabled_restored) || heard == Heard::Settled {
                self.enabled = value;
            } else if heard == Heard::Host && (value > 0.5) != (self.enabled > 0.5) {
                self.enabled = value;
                let bypassed = if value > 0.5 { 0.0 } else { 1.0 };
                block.push(change(bypass, params.host_value(bypass, bypassed)));
            }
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
