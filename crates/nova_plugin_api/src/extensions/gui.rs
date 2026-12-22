use crate::{GuiApi, GuiConfig, GuiResizeHints, GuiSize, HostWindow, PluginError, PluginResult};

/// Which window systems the editor can embed in.
///
/// AU hosts reach this while answering `GetPropertyInfo(kAudioUnitProperty_CocoaUI)`, from
/// any thread. Keep implementations independent of GUI runtime state: do not allocate,
/// lock, or touch thread-affine UI objects here.
pub trait PluginGuiApiSupportExtension: Send + Sync + 'static {
    /// `[realtime-safe & thread-safe]`
    fn is_api_supported(&self, api: GuiApi, is_floating: bool) -> bool;
}

/// The editor's size and resizing, answered without the GUI thread.
pub trait PluginGuiQueryExtension: Send + Sync + 'static {
    /// `[non-realtime & thread-safe]`
    fn preferred_api(&self) -> Option<GuiConfig>;

    /// The size to open at, or the current size. `[non-realtime & thread-safe]`
    ///
    /// # Errors
    ///
    /// When the editor has no size to give. CLAP `get_size` returns false; VST3 and AU
    /// keep the size they have.
    fn get_size(&self) -> PluginResult<GuiSize>;

    /// `[non-realtime & thread-safe]`
    fn can_resize(&self) -> bool;

    /// `[non-realtime & thread-safe]`
    fn resize_hints(&self) -> Option<GuiResizeHints>;

    /// The nearest size the editor allows (VST3 `checkSizeConstraint`, AU `setFrameSize:`).
    /// `[non-realtime & thread-safe]`
    ///
    /// # Errors
    ///
    /// When no allowed size is near `size`. CLAP `adjust_size` returns false; VST3 and AU
    /// leave the host's size as it is.
    fn adjust_size(&self, size: GuiSize) -> PluginResult<GuiSize>;
}

/// The editor's lifecycle on the GUI thread. A backend opens it with `create`,
/// `set_parent`, `set_size` and `show` (VST3 `attached`, AU's Cocoa view factory) and
/// closes it with `hide` and `destroy`.
pub trait PluginGuiMainThreadExtension: 'static {
    /// Builds the editor for `configuration`, not yet parented or shown.
    /// `[main-thread]`
    ///
    /// # Errors
    ///
    /// When the API or the floating mode isn't supported, or the editor can't be built.
    /// The backend logs it; CLAP `gui.create` returns false.
    fn create(&self, configuration: GuiConfig) -> PluginResult<()>;

    /// Also called when the plugin is destroyed with the editor open. `[main-thread]`
    fn destroy(&self);

    /// The window's scale factor (CLAP `set_scale`, VST3 `setContentScaleFactor`). Not on
    /// macOS, where the backend refuses the call because Cocoa sizes are logical.
    /// `[main-thread]`
    ///
    /// # Errors
    ///
    /// When the editor doesn't take a scale from the host (it follows the system's). CLAP
    /// `set_scale` returns false and VST3 `setContentScaleFactor` `kResultFalse`, so the
    /// host doesn't count on it.
    fn set_scale(&self, scale: f64) -> PluginResult<()>;

    /// Resizes the editor to `size`, in the host's size unit.
    /// `[main-thread]`
    ///
    /// # Errors
    ///
    /// When the editor can't take the size. CLAP `set_size` returns false; VST3 logs it
    /// and AU ignores it.
    fn set_size(&self, size: GuiSize) -> PluginResult<()>;

    /// Embeds the editor in the host's `window`.
    /// `[main-thread]`
    ///
    /// # Errors
    ///
    /// When `window` isn't of the API given to `create`, or embedding fails. The backend
    /// logs it; CLAP `set_parent` returns false.
    fn set_parent(&self, window: HostWindow) -> PluginResult<()>;

    /// Makes the editor visible.
    /// `[main-thread]`
    ///
    /// # Errors
    ///
    /// When there is no editor to show or the window system refuses. The backend logs
    /// it; CLAP `show` returns false.
    fn show(&self) -> PluginResult<()>;

    /// Hides the editor without destroying it.
    /// `[main-thread]`
    ///
    /// # Errors
    ///
    /// When there is no editor to hide or the window system refuses. CLAP `hide` returns
    /// false.
    fn hide(&self) -> PluginResult<()>;

    /// A floating editor's window stays above `window` (CLAP `set_transient`). Embedded
    /// editors, and editors that can't float, refuse it. `[main-thread]`
    ///
    /// # Errors
    ///
    /// [`PluginError::InvalidState`] by default; a floating editor errs when it can't
    /// follow `window`. CLAP `set_transient` returns false.
    fn set_transient(&self, _window: HostWindow) -> PluginResult<()> {
        Err(PluginError::InvalidState)
    }

    /// A title for a floating editor's window (CLAP `suggest_title`). `[main-thread]`
    fn suggest_title(&self, _title: &str) {}
}

/// The editor.
///
/// Split so the thread-safe host queries can be implemented apart from the main-thread UI.
pub trait PluginGuiExtension: Send + Sync + 'static {
    /// `[realtime-safe & thread-safe]`
    fn api_support(&self) -> &(dyn PluginGuiApiSupportExtension + Send + Sync);

    /// `[non-realtime]`
    fn query(&self) -> &(dyn PluginGuiQueryExtension + Send + Sync);

    /// `[non-realtime]`
    fn main_thread(&self) -> &dyn PluginGuiMainThreadExtension;
}
