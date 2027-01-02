//! A remote plugin's editor: in a window the helper owns (macOS, where another process's
//! view can't be embedded, and Windows, where embedding one would tie the two processes'
//! input together), which the host keeps over its own or leaves where the user puts it;
//! or, on Linux, embedded in the host's X11 window, which the helper's plugin takes as its
//! parent.
//!
//! Window positions are screen coordinates of the window's top-left corner: AppKit's
//! points on macOS (y up from the bottom of the main screen), physical pixels on Windows
//! (y down).

use super::protocol::{Reply, Request};
use super::{Inner, RemotePlugin};
use crate::{GuiResizeHints, HostError};

/// An editor embedded in the host's window: its size and how it resizes, as the helper
/// last said.
#[derive(Debug, Clone, Copy)]
pub(super) struct Embedded {
    size: (u32, u32),
    hints: Option<GuiResizeHints>,
}

impl RemotePlugin {
    /// Opens the plugin's editor in a window the helper owns, titled `title`; returns its
    /// size. The user closing it is reported as [`HostRequest::GuiClosed`](crate::HostRequest::GuiClosed).
    ///
    /// # Errors
    ///
    /// [`HostError::TimedOut`] if the helper doesn't answer within
    /// [`RemoteOptions::call_timeout`](crate::RemoteOptions::call_timeout), [`HostError::Crashed`] if it is down or dies, and
    /// [`HostError::Remote`] for the helper's own error.
    pub fn open_editor(&mut self, title: &str) -> Result<(u32, u32), HostError> {
        self.inner.get_mut().open_editor(title)
    }

    /// Closes the editor's window, if open.
    ///
    /// # Errors
    ///
    /// [`HostError::TimedOut`] if the helper doesn't answer within
    /// [`RemoteOptions::call_timeout`](crate::RemoteOptions::call_timeout), [`HostError::Crashed`] if it is down or dies, and
    /// [`HostError::Remote`] for the helper's own error.
    pub fn close_editor(&mut self) -> Result<(), HostError> {
        let inner = self.inner.get_mut();
        inner.embedded = None;
        inner.own_window = false;
        inner.call(Request::CloseEditor, &[]).map(drop)
    }

    /// Embeds the editor in the host's window `parent` (an X11 window on Linux, an HWND
    /// on Windows: either can be the parent of another process's window); returns its size.
    /// On Windows the helper's window in the host's takes the keyboard when clicked, and
    /// the two processes' input is handled together (see the module). An editor already
    /// open is closed first.
    ///
    /// # Errors
    ///
    /// The helper's refusal ([`HostError::Remote`]: no editor, one that can't be embedded,
    /// another platform), [`HostError::TimedOut`] or [`HostError::Crashed`].
    pub fn embed_editor(&mut self, parent: u64) -> Result<(u32, u32), HostError> {
        let inner = self.inner.get_mut();
        inner.embedded = None;
        inner.own_window = false;
        let timeout = inner.options.load_timeout;
        match inner.call_with(Request::EmbedEditor { parent }, &[], &[], timeout)? {
            (
                Reply::Embedded {
                    width,
                    height,
                    hints,
                },
                _,
            ) => {
                inner.embedded = Some(Embedded {
                    size: (width, height),
                    hints,
                });
                Ok((width, height))
            }
            (Reply::OwnWindow, _) => {
                inner.own_window = true;
                Ok((0, 0))
            }
            _ => Err(HostError::Remote(
                "unexpected answer to embed_editor".into(),
            )),
        }
    }

    /// Whether the open editor is in a window it made itself (then [`open_editor`] and
    /// [`embed_editor`] return a size of 0 × 0: nothing of the host's holds it).
    ///
    /// [`open_editor`]: Self::open_editor
    /// [`embed_editor`]: Self::embed_editor
    pub fn editor_has_own_window(&self) -> bool {
        self.inner.borrow().own_window
    }

    /// The embedded editor's size, as the helper last said; `None` without one.
    pub fn embedded_editor_size(&self) -> Option<(u32, u32)> {
        self.inner.borrow().embedded.map(|embedded| embedded.size)
    }

    /// How the embedded editor resizes; `None` when it has one size or none is open.
    pub fn embedded_editor_hints(&self) -> Option<GuiResizeHints> {
        self.inner
            .borrow()
            .embedded
            .and_then(|embedded| embedded.hints)
    }

    /// Sizes the embedded editor; returns the size it took.
    ///
    /// # Errors
    ///
    /// The plugin's refusal ([`HostError::Remote`]), [`HostError::TimedOut`] or
    /// [`HostError::Crashed`].
    pub fn set_embedded_editor_size(
        &mut self,
        width: u32,
        height: u32,
    ) -> Result<(u32, u32), HostError> {
        let inner = self.inner.get_mut();
        match inner.call(Request::SetEditorSize { width, height }, &[])? {
            (Reply::Editor { width, height }, _) => {
                if let Some(embedded) = &mut inner.embedded {
                    embedded.size = (width, height);
                }
                Ok((width, height))
            }
            _ => Err(HostError::Remote(
                "unexpected answer to set_editor_size".into(),
            )),
        }
    }

    /// The size nearest to `width` × `height` the embedded editor takes; the size asked
    /// for when the helper doesn't say.
    pub fn adjust_embedded_editor_size(&self, width: u32, height: u32) -> (u32, u32) {
        self.ask(
            Request::AdjustEditorSize { width, height },
            |reply| match reply {
                Reply::Editor { width, height } => Some((width, height)),
                _ => None,
            },
        )
        .unwrap_or((width, height))
    }

    /// Passes the host's display scale to the editor in the helper, as
    /// [`InProcessPlugin::set_editor_scale`](crate::InProcessPlugin::set_editor_scale)
    /// does in process; kept for a restarted helper. False when the editor doesn't take
    /// one or the helper doesn't answer.
    pub fn set_editor_scale(&mut self, scale: f64) -> bool {
        if !(scale.is_finite() && scale > 0.0) {
            return false;
        }
        self.inner.get_mut().editor_scale = Some(scale);
        self.ask(Request::SetEditorScale(scale), |reply| match reply {
            Reply::Flag(taken) => Some(taken),
            _ => None,
        })
        .unwrap_or(false)
    }

    /// Moves the editor's window (see [`open_editor`](Self::open_editor)) so its top-left
    /// corner is at `x`, `y` (screen coordinates; see the module), bringing it to the front when
    /// `focus`: a host keeps it over its own window this way, since another process's
    /// window can't be a child of its own.
    ///
    /// # Errors
    ///
    /// [`HostError::TimedOut`] if the helper doesn't answer within
    /// [`RemoteOptions::call_timeout`](crate::RemoteOptions::call_timeout), [`HostError::Crashed`] if it is down or dies, and
    /// [`HostError::Remote`] for the helper's own error.
    pub fn place_editor(&mut self, x: f64, y: f64, focus: bool) -> Result<(), HostError> {
        let inner = self.inner.get_mut();
        if focus {
            inner.let_helper_come_forward();
        }
        inner
            .call(Request::PlaceEditor { x, y, focus }, &[])
            .map(drop)
    }

    /// Moves the editor's window as [`place_editor`](Self::place_editor) does without
    /// bringing it to the front, and without waiting for the helper: for a window kept over
    /// the host's as it moves.
    ///
    /// # Errors
    ///
    /// [`HostError::Crashed`] if the helper is down, or [`HostError::TimedOut`] if it has
    /// stopped reading.
    pub fn move_editor(&mut self, x: f64, y: f64) -> Result<(), HostError> {
        self.inner.get_mut().tell(Request::MoveEditor { x, y })
    }

    /// Where the editor's window is: its top-left corner in screen coordinates, as
    /// [`place_editor`](Self::place_editor) takes it. `None` without an editor open.
    ///
    /// # Errors
    ///
    /// As [`place_editor`](Self::place_editor).
    pub fn editor_position(&mut self) -> Result<Option<(f64, f64)>, HostError> {
        match self.inner.get_mut().call(Request::EditorPosition, &[])? {
            (Reply::Position(at), _) => Ok(at),
            _ => Ok(None),
        }
    }
}

impl Inner {
    pub(super) fn open_editor(&mut self, title: &str) -> Result<(u32, u32), HostError> {
        self.let_helper_come_forward();
        match self.call(
            Request::OpenEditor {
                title: title.into(),
            },
            &[],
        )? {
            (Reply::Editor { width, height }, _) => {
                self.own_window = false;
                Ok((width, height))
            }
            (Reply::OwnWindow, _) => {
                self.own_window = true;
                Ok((0, 0))
            }
            _ => Err(HostError::Remote("unexpected answer to open_editor".into())),
        }
    }

    /// Windows keeps a process in the background from bringing its windows to the front;
    /// the host, in front while the user works in it, lets its helper do so for the editor.
    fn let_helper_come_forward(&self) {
        #[cfg(windows)]
        if let Some(process) = &self.process {
            // SAFETY: a process id; refused harmlessly when this process may not grant it.
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(
                    process.child.id(),
                )
            };
        }
    }
}

/// The plugin's context menus, in the helper (see [`HostedPlugin`]'s menu methods).
///
/// [`HostedPlugin`]: crate::HostedPlugin
impl RemotePlugin {
    /// Sets the host's items, kept for a restarted helper too.
    pub(super) fn set_menu_items(&mut self, items: &[crate::MenuItem]) {
        let inner = self.inner.get_mut();
        inner.menu = items.to_vec();
        if let Err(error) = inner.call(Request::SetMenuItems(inner.menu.clone()), &[]) {
            log::warn!(target: "nova_plugin_host::remote", "{}: menu items: {error}", inner.name);
        }
    }

    pub(super) fn menu(&mut self, target: crate::ContextMenuTarget) -> Option<crate::PopupMenu> {
        match self.inner.get_mut().call(Request::PopupMenu(target), &[]) {
            Ok((Reply::Menu(menu), _)) => menu,
            Ok(_) => None,
            Err(error) => {
                log::warn!(target: "nova_plugin_host::remote", "popup menu: {error}");
                None
            }
        }
    }

    pub(super) fn choose(
        &mut self,
        target: crate::ContextMenuTarget,
        choice: crate::MenuChoice,
    ) -> Result<(), HostError> {
        self.inner
            .get_mut()
            .call(Request::ChooseMenuItem(target, choice), &[])
            .map(drop)
    }
}
