//! An LV2 instance's user interface, from the main thread: opening and closing it, and
//! at each poll what it and the plugin sent each other.

use std::sync::atomic::Ordering;

use super::{Lv2Instance, MESSAGE_BYTES, MESSAGES};
use crate::error::HostError;
use crate::host::HostRequest;
use crate::lv2::ui;
use crate::lv2::world::{Direction, PortKind};

impl Lv2Instance {
    /// Has the node queue what the plugin sends while the host reads it.
    pub(super) fn listen(&self) {
        let listening = self.editor.is_some() || !self.patch.is_empty();
        self.shared.listening.store(listening, Ordering::Release);
    }

    /// What the plugin sent since the last poll (at most what the queue holds): values of
    /// patch parameters, as changes, and whatever its editor is to be sent.
    pub(super) fn read_messages(&mut self, requests: &mut Vec<HostRequest>) {
        let mut body = Vec::with_capacity(MESSAGE_BYTES);
        for _ in 0..MESSAGES {
            body.clear();
            let Some(frame) = self.shared.from_plugin.pop_into(&mut body) else {
                break;
            };
            if !frame.copied {
                continue;
            }
            let (port, kind) = frame.header;
            for (id, value) in self.patch.heard(port, kind, &body) {
                requests.push(HostRequest::ParamChanged { id, value });
            }
            if let Some((editor, _)) = &mut self.editor {
                editor.deliver(port, kind, &body);
            }
        }
    }

    fn values(&self) -> Vec<f32> {
        self.shared
            .values
            .iter()
            .map(|value| f32::from_bits(value.load(Ordering::Acquire)))
            .collect()
    }

    pub(super) fn poll_editor(&mut self, requests: &mut Vec<HostRequest>) {
        let values = self.values();
        let Some((editor, reported)) = &mut self.editor else {
            return;
        };
        editor.send(&values);
        let out = editor.idle();
        let size = editor.size();
        if size != *reported
            && let Some((width, height)) = size
        {
            *reported = size;
            requests.push(HostRequest::GuiResize { width, height });
        }
        for (port, value) in out.writes {
            if self.parameter(port).is_some() && self.set_param(port, f64::from(value)).is_ok() {
                requests.push(HostRequest::ParamChanged {
                    id: port,
                    value: f64::from(value),
                });
            }
        }
        for (port, begin) in out.gestures {
            if self.parameter(port).is_some() {
                requests.push(HostRequest::ParamGesture { id: port, begin });
            }
        }
        for (port, kind, body) in out.messages {
            // Only to the plugin's atom inputs; what the queue can't take is dropped.
            if self.is_atom_input(port) {
                self.shared.to_plugin.push((port, kind), &body);
            }
        }
        if out.closed {
            self.close_editor();
            requests.push(HostRequest::GuiClosed { destroyed: true });
        }
    }

    fn is_atom_input(&self, port: u32) -> bool {
        self.plugin.ports.iter().any(|found| {
            found.index == port
                && found.direction == Direction::Input
                && matches!(found.kind, PortKind::Atom { .. })
        })
    }

    /// Whether the plugin has a user interface this host can show, in this process or
    /// out of it.
    pub fn has_gui(&self) -> bool {
        ui::any(&self.plugin)
    }

    /// Whether its user interface opens in a window of its own rather than the host's.
    pub fn editor_has_own_window(&self) -> bool {
        self.editor.as_ref().map_or_else(
            || ui::has_own_window(&self.plugin),
            |(editor, _)| editor.has_own_window(),
        )
    }

    /// The display scale for the user interface: given when it opens, and to an open one
    /// that takes options later (`opts:interface`). False for a bad scale, or one an open
    /// UI refused.
    pub fn set_editor_scale(&mut self, scale: f64) -> bool {
        if !(scale.is_finite() && scale > 0.0) {
            return false;
        }
        self.editor_scale = scale as f32;
        self.editor
            .as_ref()
            .is_none_or(|(editor, _)| editor.set_scale(scale as f32))
    }

    /// Whether the user interface is given the plugin instance when it opens
    /// (`instance-access` and `data-access`). On by default; off, the host is one that runs
    /// user interfaces apart from their plugin, which a UI's other way to its plugin is
    /// tested with.
    pub fn set_editor_instance_access(&mut self, given: bool) {
        self.editor_instance_access = given;
    }

    /// Opens the user interface in `parent`; returns its size (the one it asked for, else
    /// a default). One already open is closed first.
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] without one; as the UI's own opening otherwise.
    pub fn open_editor(
        &mut self,
        parent: raw_window_handle::RawWindowHandle,
    ) -> Result<(u32, u32), HostError> {
        /// What a UI that doesn't say gets.
        const DEFAULT: (u32, u32) = (400, 300);
        self.close_editor();
        let mut editor = ui::Editor::open(
            &self.plugin,
            ui::Opening {
                parent,
                instance: if self.editor_instance_access {
                    self.handle
                } else {
                    std::ptr::null_mut()
                },
                // SAFETY: static data of the plugin's library, which the instance keeps.
                plugin_data: unsafe { (*self.descriptor).extension_data }
                    .filter(|_| self.editor_instance_access),
                scale: self.editor_scale,
                sample_rate: self.made_for.0 as f32,
                title: &self.plugin.name,
                log: self.log.feature(),
            },
        )?;
        // It shows the values as they are from the start, and hears what the plugin sends
        // from now on (what it sent before is read first).
        editor.send(&self.values());
        let mut earlier = Vec::new();
        self.read_messages(&mut earlier);
        self.pending.extend(earlier);
        let size = editor.size();
        self.editor = Some((editor, size));
        self.editor_parent = Some(parent);
        self.listen();
        Ok(size.unwrap_or(DEFAULT))
    }

    /// The open UI's size, as it asked for last.
    pub fn editor_size(&self) -> Option<(u32, u32)> {
        self.editor.as_ref().and_then(|(editor, _)| editor.size())
    }

    /// How the open UI resizes; `None` when it has one size or none is open.
    pub fn editor_resize_hints(&self) -> Option<crate::GuiResizeHints> {
        self.editor
            .as_ref()
            .and_then(|(editor, _)| editor.resize_hints())
    }

    /// The size nearest to `width` × `height` the open UI takes: that size when it
    /// resizes, its own otherwise; `None` when none is open.
    pub fn adjust_editor_size(&self, width: u32, height: u32) -> Option<(u32, u32)> {
        let (editor, _) = self.editor.as_ref()?;
        if editor.resize_hints().is_some() {
            Some((width, height))
        } else {
            editor.size()
        }
    }

    /// Gives the open UI a size.
    ///
    /// # Errors
    ///
    /// [`HostError::Refused`] when it doesn't take one; [`HostError::InvalidArgument`]
    /// when none is open.
    pub fn set_editor_size(&mut self, width: u32, height: u32) -> Result<(), HostError> {
        let (editor, reported) = self
            .editor
            .as_mut()
            .ok_or_else(|| HostError::InvalidArgument("no LV2 UI is open".into()))?;
        if editor.set_size(width, height) {
            *reported = Some((width, height));
            Ok(())
        } else {
            Err(HostError::Refused("ui:resize"))
        }
    }

    /// Closes the UI, if open.
    pub fn close_editor(&mut self) {
        if let Some((editor, _)) = self.editor.take() {
            for (port, kind, body) in editor.close().messages {
                if self.is_atom_input(port) {
                    self.shared.to_plugin.push((port, kind), &body);
                }
            }
        }
        self.editor_parent = None;
        self.listen();
    }
}
