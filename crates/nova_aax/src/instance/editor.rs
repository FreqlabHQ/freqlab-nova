//! The plug-in's editor, as the GUI drives it.

use std::sync::Arc;

use nova_format_runtime::create_editor;
use nova_plugin_api::PluginGuiExtension;

use super::Instance;
use crate::gui::ViewShared;

/// Kept on the instance, so destroying the core destroys the editor first, whatever order
/// the host tears its objects down in.
#[derive(Default)]
pub(super) struct EditorSlot {
    /// The editor exists: created, and not destroyed since.
    created: bool,
    /// The view container the editor is attached to.
    view: Option<Arc<ViewShared>>,
}

impl Instance {
    /// The plug-in's editor, while the core lives.
    pub(crate) fn editor(&self) -> Option<Arc<dyn PluginGuiExtension>> {
        let alive = self
            .core
            .lock()
            .try_borrow()
            // Borrowed further up this thread's stack: in use, so alive.
            .map_or(true, |core| core.is_some());
        self.caps.gui.clone().filter(|_| alive)
    }

    /// Creates the editor unless it exists. False when the plug-in couldn't create it:
    /// nothing may then be asked of it. `[main-thread]`
    pub(crate) fn ensure_editor(&self, gui: &dyn PluginGuiExtension) -> bool {
        if self.editor.lock().created {
            return true;
        }
        if create_editor("aax", gui).is_err() {
            return false;
        }
        self.editor.lock().created = true;
        true
    }

    /// The editor was attached to `view`. `[main-thread]`
    pub(crate) fn attach_view(&self, view: Arc<ViewShared>) {
        self.editor.lock().view = Some(view);
    }

    pub(crate) fn gui_view(&self) -> Option<Arc<ViewShared>> {
        self.editor.lock().view.clone()
    }

    /// Detaches from the view container and destroys the editor, if either is there.
    /// `[main-thread]`
    pub(crate) fn close_editor(&self) {
        let (view, created) = {
            let mut editor = self.editor.lock();
            (editor.view.take(), std::mem::take(&mut editor.created))
        };
        drop(view);
        if created && let Some(gui) = &self.caps.gui {
            gui.main_thread().destroy();
        }
    }
}
