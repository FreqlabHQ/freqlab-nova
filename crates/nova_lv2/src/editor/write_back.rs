//! The plugin's parameter edits on their way to the host's control ports.
//!
//! LV2 has one channel from a plugin to its host's ports: the UI's `write_function`, with
//! `ui:touch` around a drag. So while a UI is open, each value the plugin sends (its
//! editor's, a preset's, a learned controller's) is queued for it with the port it belongs
//! to, and the port's shadow waits for the host to write it back (`Controls::expect`).
//! With no UI open the host's ports stay as they are, which the audio doesn't depend on.

use nova_format_runtime::{MAX_OPEN_GESTURES, OpenGestures};
use nova_lv2_sys::ports::ENABLED;
use nova_plugin_api::{OutputEvent, PARAM_ID_MASK};

use crate::controls::Controls;
use crate::instance::Instance;
use crate::ports::PortMap;

/// How long a port the plugin wrote back is waited for, in seconds: the UI's next idle and
/// the host's pass back to the audio thread take a few of the host's blocks.
const ECHO_SECONDS: f64 = 0.5;

/// One edit for the host: a port's new value, or a gesture's start or end on it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Edit {
    Value { port: u32, value: f32 },
    Touch { port: u32, grabbed: bool },
}

/// The gestures the host has heard begin, and edits the full queue cost; owned by the
/// thread that queues (the audio thread, or the main thread's flush while inactive).
pub(crate) struct WriteBack {
    gestures: OpenGestures,
    dropped: u32,
}

impl WriteBack {
    /// `[non-realtime]`
    pub(crate) fn new() -> Self {
        Self {
            gestures: OpenGestures::with_capacity(MAX_OPEN_GESTURES),
            dropped: 0,
        }
    }

    /// Offers the ends the queue had no room for again; for the start of each block.
    /// `[realtime-safe]`
    pub(crate) fn retry(&mut self, instance: &Instance) {
        let edits = &instance.editor.edits;
        self.gestures.retry_owed_ends(|port| {
            edits.push(Edit::Touch {
                port,
                grabbed: false,
            })
        });
    }

    /// Queues `event`, one of the plugin's output events, for the host's ports when a UI
    /// takes them. `[realtime-safe]`
    pub(crate) fn queue(
        &mut self,
        instance: &Instance,
        controls: &mut Controls,
        event: &OutputEvent<'_>,
    ) {
        let editor = &instance.editor;
        if !editor.takes_edits() {
            return;
        }
        let edits = &editor.edits;
        match event {
            OutputEvent::ParamValue(change) => {
                let Some((slot, port)) = port_of(&instance.map, change.param_id) else {
                    return;
                };
                let params = instance.caps.params.as_ref();
                let id = change.param_id & PARAM_ID_MASK;
                let plain = params.plain_value(id, change.value) as f32;
                let value = if port == ENABLED {
                    // The enabled port is the bypass inverted.
                    if plain > 0.5 { 0.0 } else { 1.0 }
                } else {
                    plain
                };
                if edits.push(Edit::Value { port, value }) {
                    let window = (instance.sample_rate * ECHO_SECONDS) as u32;
                    controls.expect(slot, value, window);
                } else {
                    self.dropped += 1;
                }
            }
            OutputEvent::ParamGestureBegin(gesture) => {
                if let Some((_, port)) = port_of(&instance.map, gesture.param_id)
                    && !self.gestures.begin(port, || {
                        edits.push(Edit::Touch {
                            port,
                            grabbed: true,
                        })
                    })
                {
                    self.dropped += 1;
                }
            }
            OutputEvent::ParamGestureEnd(gesture) => {
                if let Some((_, port)) = port_of(&instance.map, gesture.param_id) {
                    self.gestures.end(port, || {
                        edits.push(Edit::Touch {
                            port,
                            grabbed: false,
                        })
                    });
                }
            }
            _ => {}
        }
    }

    /// Says once how many edits the full queue cost since the last report.
    /// `[realtime-safe]`
    pub(crate) fn report_dropped(&mut self) {
        if self.dropped > 0 {
            nova_log::rtwarn!(
                "lv2: {} of the plugin's edits didn't reach the host (its queue was full)",
                self.dropped
            );
            self.dropped = 0;
        }
    }
}

/// The control input parameter `id` has: its place among the shadows (one past the
/// parameters for the enabled port) and its port index. `[realtime-safe]`
fn port_of(map: &PortMap, id: u32) -> Option<(usize, u32)> {
    let id = id & PARAM_ID_MASK;
    if map.bypass == Some(id) {
        return Some((map.inputs.len(), ENABLED));
    }
    map.inputs
        .iter()
        .position(|&(_, input)| input == id)
        .map(|slot| (slot, map.inputs[slot].0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_parameter_is_found_at_its_port_and_the_bypass_at_the_enabled_port() {
        let map = PortMap {
            inputs: vec![(5, 10), (7, 30)],
            outputs: vec![(6, 20)],
            bypass: Some(40),
            ..PortMap::default()
        };
        assert_eq!(port_of(&map, 30), Some((1, 7)));
        assert_eq!(port_of(&map, 40), Some((2, ENABLED)));
        assert_eq!(
            port_of(&map, 20),
            None,
            "a read-only parameter is written by run"
        );
        assert_eq!(port_of(&map, 99), None);
    }
}
