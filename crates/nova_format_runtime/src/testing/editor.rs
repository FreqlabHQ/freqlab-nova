//! An editor that records what a backend asks of it and refuses on demand.

use std::sync::atomic::{AtomicBool, Ordering};

use nova_plugin_api::{
    GuiApi, GuiConfig, GuiResizeHints, GuiSize, HostWindow, PluginError,
    PluginGuiApiSupportExtension, PluginGuiExtension, PluginGuiMainThreadExtension,
    PluginGuiQueryExtension, PluginResult,
};
use parking_lot::Mutex;

/// A lifecycle call a backend made on a [`FakeEditor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorCall {
    /// `create`, whether or not it was refused.
    Create,
    /// `destroy`.
    Destroy,
    /// `set_parent`, whether or not it was refused.
    SetParent,
    /// `set_size` with this size, whether or not it was refused.
    SetSize(GuiSize),
    /// `show`, whether or not it was refused.
    Show,
}

/// An editor of [`FakeEditor::SIZE`] that keeps every lifecycle call in order and fails
/// the ones a test asks it to, for each backend's tests of what it answers its host.
#[derive(Debug, Default)]
pub struct FakeEditor {
    calls: Mutex<Vec<EditorCall>>,
    /// The plugin has no editor for this platform.
    pub unsupported: AtomicBool,
    /// `create` answers [`PluginError::InvalidState`].
    pub fail_create: AtomicBool,
    /// `set_parent` answers [`PluginError::InvalidState`].
    pub fail_set_parent: AtomicBool,
    /// `set_size` answers [`PluginError::InvalidState`].
    pub fail_set_size: AtomicBool,
    /// `show` answers [`PluginError::InvalidState`].
    pub fail_show: AtomicBool,
    /// `can_resize` answers true.
    pub resizable: AtomicBool,
}

impl FakeEditor {
    /// The size the editor reports.
    pub const SIZE: GuiSize = GuiSize {
        width: 640,
        height: 400,
    };

    /// The lifecycle calls so far, oldest first.
    pub fn calls(&self) -> Vec<EditorCall> {
        self.calls.lock().clone()
    }

    fn call(&self, call: EditorCall, fails: &AtomicBool) -> PluginResult<()> {
        self.calls.lock().push(call);
        if fails.load(Ordering::Relaxed) {
            Err(PluginError::InvalidState)
        } else {
            Ok(())
        }
    }
}

impl PluginGuiApiSupportExtension for FakeEditor {
    fn is_api_supported(&self, _api: GuiApi, is_floating: bool) -> bool {
        !is_floating && !self.unsupported.load(Ordering::Relaxed)
    }
}

impl PluginGuiQueryExtension for FakeEditor {
    fn preferred_api(&self) -> Option<GuiConfig> {
        None
    }

    fn get_size(&self) -> PluginResult<GuiSize> {
        Ok(Self::SIZE)
    }

    fn can_resize(&self) -> bool {
        self.resizable.load(Ordering::Relaxed)
    }

    fn resize_hints(&self) -> Option<GuiResizeHints> {
        None
    }

    fn adjust_size(&self, size: GuiSize) -> PluginResult<GuiSize> {
        Ok(size)
    }
}

impl PluginGuiMainThreadExtension for FakeEditor {
    fn create(&self, _configuration: GuiConfig) -> PluginResult<()> {
        self.call(EditorCall::Create, &self.fail_create)
    }

    fn destroy(&self) {
        self.calls.lock().push(EditorCall::Destroy);
    }

    fn set_scale(&self, _scale: f64) -> PluginResult<()> {
        Ok(())
    }

    fn set_size(&self, size: GuiSize) -> PluginResult<()> {
        self.call(EditorCall::SetSize(size), &self.fail_set_size)
    }

    fn set_parent(&self, _window: HostWindow) -> PluginResult<()> {
        self.call(EditorCall::SetParent, &self.fail_set_parent)
    }

    fn show(&self) -> PluginResult<()> {
        self.call(EditorCall::Show, &self.fail_show)
    }

    fn hide(&self) -> PluginResult<()> {
        Ok(())
    }
}

impl PluginGuiExtension for FakeEditor {
    fn api_support(&self) -> &(dyn PluginGuiApiSupportExtension + Send + Sync) {
        self
    }

    fn query(&self) -> &(dyn PluginGuiQueryExtension + Send + Sync) {
        self
    }

    fn main_thread(&self) -> &dyn PluginGuiMainThreadExtension {
        self
    }
}
