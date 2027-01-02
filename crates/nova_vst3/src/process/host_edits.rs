//! The host's own editing as the plugin hears it: its gestures (`IEditControllerHostEditing`)
//! as gesture events around the block's parameter changes, and, after a load in Live, the
//! changes that send a loaded parameter back to its old value
//! (`quirks::guards_a_load_against_stale_values`).

use nova_format_runtime::Held;
use nova_plugin_api::{InputEvent, InputEventBlock, ParamGestureEvent};

use crate::instance::{HostGesture, Instance};
use crate::quirks::StaleValues;

/// Most host gestures one block takes; the rest wait for the next.
const BLOCK_GESTURES: usize = 64;

pub(super) struct HostEdits {
    gestures: [HostGesture; BLOCK_GESTURES],
    taken: usize,
    stale: Held<StaleValues>,
    /// This is the first block since a load offered stale values.
    guarding: bool,
}

impl HostEdits {
    /// `[non-realtime]`
    pub(super) fn new() -> Self {
        Self {
            gestures: [HostGesture {
                param_id: 0,
                begin: false,
            }; BLOCK_GESTURES],
            taken: 0,
            stale: Held::new(std::sync::Arc::new(StaleValues::default())),
            guarding: false,
        }
    }

    /// Takes the host's gestures queued since the last block and passes their beginnings to
    /// the plugin at the block's start; picks up a load's stale values. Before the block's
    /// parameter changes. `[realtime-safe]`
    pub(super) fn begin<'a>(&mut self, instance: &Instance, block: &mut InputEventBlock<'a>) {
        if self.stale.refresh(&instance.stale_values) {
            self.guarding = !self.stale.is_empty();
        }
        self.taken = 0;
        while self.taken < BLOCK_GESTURES {
            let Some(gesture) = instance.host_gestures.pop() else {
                break;
            };
            self.gestures[self.taken] = gesture;
            self.taken += 1;
        }
        for gesture in self.gestures[..self.taken].iter().filter(|g| g.begin) {
            block.push(InputEvent::ParamGestureBegin(ParamGestureEvent {
                time: 0,
                param_id: gesture.param_id,
            }));
        }
    }

    /// Whether a change of `id` to `value` (normalised) in this block is one a load made
    /// stale; the host is told the loaded value at the next idle tick. `[realtime-safe]`
    pub(super) fn drops_stale(&self, instance: &Instance, id: u32, value: f64) -> bool {
        if !self.guarding || !self.stale.is_stale(id, value) {
            return false;
        }
        if !instance.relearn.push(id) {
            nova_log::rtwarn!("vst3: the stale value of {id} was dropped, not reported");
        }
        true
    }

    /// Passes the ends of the host's gestures to the plugin after the block's last change.
    /// After the block's parameter changes. `[realtime-safe]`
    pub(super) fn end<'a>(&mut self, block: &mut InputEventBlock<'a>, frames: usize) {
        self.guarding = false;
        let time = frames.saturating_sub(1) as u32;
        for gesture in self.gestures[..self.taken].iter().filter(|g| !g.begin) {
            block.push(InputEvent::ParamGestureEnd(ParamGestureEvent {
                time,
                param_id: gesture.param_id,
            }));
        }
        self.taken = 0;
    }
}
