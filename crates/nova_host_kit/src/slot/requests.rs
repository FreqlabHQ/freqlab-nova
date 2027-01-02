//! What the hosted plugin asks of the slot ([`HostRequest`]), as the slot's events; the
//! slot does some of it itself (state for crash recovery, rewiring for new ports).

use std::time::Instant;

use nova_plugin_host::HostRequest;

use super::{STATE_REFRESH, Slot, SlotEvent};
use crate::diagnostics::Level;
use crate::plugin::EditorState;

/// The event for a request that needs nothing of the slot but the plugin's editor state
/// (`embedded`); `None` for the rest, which [`Slot::take_requests`] handles, and for
/// requests the slot has no use for.
pub(super) fn event_for(request: HostRequest, embedded: bool) -> Option<SlotEvent> {
    Some(match request {
        HostRequest::ParamsRescan(_) => SlotEvent::ParamsChanged,
        HostRequest::ParamChanged { id, value } => SlotEvent::ParamChanged { id, value },
        HostRequest::ParamGesture { id, begin } => SlotEvent::ParamGesture { id, begin },
        HostRequest::TailChanged => SlotEvent::TailChanged,
        HostRequest::GuiResize { width, height } => SlotEvent::EditorResize { width, height },
        HostRequest::GuiResizeHintsChanged => SlotEvent::EditorHintsChanged,
        HostRequest::ContextMenu { target, x, .. } => SlotEvent::ContextMenu {
            target,
            x: embedded.then_some(x),
        },
        HostRequest::ContextMenuAction { target, action } => {
            SlotEvent::ContextMenuAction { target, action }
        }
        HostRequest::PresetLoaded { location, load_key } => {
            SlotEvent::PresetLoaded { location, load_key }
        }
        _ => return None,
    })
}

/// Whether the plugin's buses or note ports changed, so its chain is wired again.
fn ports_changed(request: &HostRequest) -> bool {
    matches!(
        request,
        HostRequest::AudioPortsRescan(_)
            | HostRequest::NotePortsRescan(_)
            | HostRequest::AudioPortsConfigRescan
    )
}

impl Slot {
    /// The plugin's requests since the last poll, into `events`. `active`: the host has
    /// the slot active, so a restart means something.
    pub(super) fn take_requests(&mut self, events: &mut Vec<SlotEvent>, active: bool) {
        let Some(current) = self.current.as_mut() else {
            return;
        };
        let mut rewire = false;
        for request in current.plugin.poll() {
            match request {
                HostRequest::Restart | HostRequest::LatencyChanged => {
                    // The running node keeps its old compensation; restarting the host
                    // re-activates the plugin, which then reports the new latency.
                    if active {
                        events.push(SlotEvent::RestartRequested);
                    }
                }
                HostRequest::StateDirty => {
                    events.push(SlotEvent::StateDirty);
                    if self
                        .last_state_at
                        .is_none_or(|at| at.elapsed() >= STATE_REFRESH)
                        && let Ok(bytes) = current.plugin.save_state()
                    {
                        self.last_state = Some(bytes);
                        self.last_state_at = Some(Instant::now());
                    }
                }
                HostRequest::GuiClosed { .. } => {
                    current.plugin.editor_closed();
                    events.push(SlotEvent::EditorClosed);
                }
                HostRequest::Fault(fault) => self.log.push(Level::Warning, fault.to_string()),
                HostRequest::Crashed(crash) => {
                    let text = crash.to_string();
                    self.log.push(
                        Level::Error,
                        format!("{} crashed: {text}", current.plugin.name()),
                    );
                    self.crash = Some(crash);
                    events.push(SlotEvent::Crashed(text));
                }
                HostRequest::Restarted => {
                    self.crash = None;
                    self.log
                        .push(Level::Info, "the plugin's process was restarted");
                }
                HostRequest::NotePortsRescan(_) => {
                    // The chain is wired for what it reports now: its dialects, and
                    // whether notes go in and come out.
                    let ports = current.plugin.note_ports();
                    current.dialects_in = ports.dialects_in;
                    current.note_ports = Some(ports);
                    rewire = true;
                }
                request if ports_changed(&request) => rewire = true,
                request => {
                    let embedded = current.plugin.editor_state() == EditorState::Embedded;
                    events.extend(event_for(request, embedded));
                }
            }
        }
        if rewire {
            self.rewire();
        }
    }
}

#[cfg(test)]
mod tests {
    use nova_plugin_host::{ContextMenuTarget, PresetLocation};

    use super::*;

    #[test]
    fn a_gesture_and_a_preset_from_the_plugin_reach_the_host() {
        assert_eq!(
            event_for(HostRequest::ParamGesture { id: 7, begin: true }, false),
            Some(SlotEvent::ParamGesture { id: 7, begin: true })
        );
        assert_eq!(
            event_for(
                HostRequest::PresetLoaded {
                    location: PresetLocation::Plugin,
                    load_key: "Pad".into(),
                },
                false
            ),
            Some(SlotEvent::PresetLoaded {
                location: PresetLocation::Plugin,
                load_key: "Pad".into(),
            })
        );
    }

    #[test]
    fn a_context_menu_has_a_position_only_across_an_embedded_editor() {
        let menu = || HostRequest::ContextMenu {
            target: ContextMenuTarget::Global,
            screen: 0,
            x: 40,
            y: 12,
        };
        assert_eq!(
            event_for(menu(), true),
            Some(SlotEvent::ContextMenu {
                target: ContextMenuTarget::Global,
                x: Some(40),
            })
        );
        assert_eq!(
            event_for(menu(), false),
            Some(SlotEvent::ContextMenu {
                target: ContextMenuTarget::Global,
                x: None,
            })
        );
    }

    #[test]
    fn new_ports_rewire_the_chain_and_requests_the_slot_has_no_use_for_are_dropped() {
        for request in [
            HostRequest::AudioPortsRescan(1),
            HostRequest::NotePortsRescan(1),
            HostRequest::AudioPortsConfigRescan,
        ] {
            assert!(ports_changed(&request));
            assert_eq!(event_for(request, false), None);
        }
        assert_eq!(event_for(HostRequest::GuiShow, false), None);
        assert!(!ports_changed(&HostRequest::ParamsRescan(1)));
    }
}
