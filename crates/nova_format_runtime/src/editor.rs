//! What the backends agree on about editors: the platform's windowing API, the scale
//! rule, and the one sequence that opens an editor in a host's window.

use nova_plugin_api::{
    GuiApi, GuiConfig, GuiSize, HostWindow, PluginError, PluginGuiExtension,
    PluginGuiQueryExtension, PluginResult,
};

/// The windowing API a plugin editor embeds through on this platform. iOS parents a
/// `UIView` the way macOS parents an `NSView`, so both answer Cocoa.
pub const PLATFORM_GUI_API: GuiApi = if cfg!(any(target_os = "macos", target_os = "ios")) {
    GuiApi::Cocoa
} else if cfg!(target_os = "windows") {
    GuiApi::Win32
} else {
    GuiApi::X11
};

/// **Hosts built on a cross-format plugin layer send a content scale on macOS**, where
/// editor sizes are logical points and AppKit gives each view its backing scale: applying
/// a factor of 2 to point sizes would halve the editor. Every backend refuses a host's
/// scale call when this answers true, without passing it to the plugin.
///
/// Source: CLAP's `gui.h` ("set_scale ... not used on macOS"); the VST3 SDK's
/// `IPlugViewContentScaleSupport` documentation limits the call to Windows and Linux.
/// Stays: on Cocoa the scale is the window's business in every host. Tests: the scale
/// tests at each backend's call site.
pub const fn host_scale_is_refused() -> bool {
    cfg!(target_os = "macos")
}

/// Creates the plugin's editor for an embedded view on this platform, not yet parented.
/// `format` names the backend in the log ("vst3"). `[main-thread]`
///
/// A backend records that the editor exists only when this succeeds, and destroys only
/// an editor it recorded.
///
/// # Errors
///
/// When the plugin has no editor for [`PLATFORM_GUI_API`] (not logged: the backend
/// offers its host no editor then), or the editor could not be built (logged).
pub fn create_editor(format: &str, gui: &dyn PluginGuiExtension) -> PluginResult<()> {
    if !gui.api_support().is_api_supported(PLATFORM_GUI_API, false) {
        return Err(PluginError::Message(
            "the plugin has no editor for this platform".into(),
        ));
    }
    gui.main_thread()
        .create(GuiConfig {
            api: PLATFORM_GUI_API,
            is_floating: false,
        })
        .inspect_err(|error| log::warn!("{format}: creating the editor failed: {error}"))
}

/// Puts a created editor in the host's `window`: parents it, sizes it, shows it.
/// `[main-thread]`
///
/// `size` picks the size to open at once the editor has its parent (the parent's window
/// can change the scale sizes are counted in). It is asked only of an editor that can
/// resize; any other keeps its own size, as does one `size` answers `None` for.
///
/// An editor that refuses the size or the show is still attached: the host has its view
/// and the editor is in it, so both are only logged.
///
/// # Errors
///
/// When the editor could not be parented (logged). It is then in no window; the backend
/// fails its host's call and leaves the editor created or destroys it, as its format's
/// lifecycle has it.
pub fn attach_editor(
    format: &str,
    gui: &dyn PluginGuiExtension,
    window: HostWindow,
    size: impl FnOnce(&dyn PluginGuiQueryExtension) -> Option<GuiSize>,
) -> PluginResult<()> {
    let main_thread = gui.main_thread();
    main_thread
        .set_parent(window)
        .inspect_err(|error| log::warn!("{format}: parenting the editor failed: {error}"))?;
    let query = gui.query();
    if query.can_resize()
        && let Some(size) = size(query)
        && let Err(error) = main_thread.set_size(size)
    {
        log::warn!(
            "{format}: the editor refused {}x{}: {error}",
            size.width,
            size.height
        );
    }
    if let Err(error) = main_thread.show() {
        log::warn!("{format}: showing the editor failed: {error}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::testing::{EditorCall, FakeEditor};

    const OPEN_AT: GuiSize = GuiSize {
        width: 800,
        height: 600,
    };

    fn window() -> HostWindow {
        HostWindow::x11(1).expect("a non-zero window ID")
    }

    #[test]
    fn an_editor_is_parented_sized_and_shown_in_that_order() {
        let editor = FakeEditor::default();
        editor.resizable.store(true, Ordering::Relaxed);
        assert!(create_editor("test", &editor).is_ok());
        assert!(attach_editor("test", &editor, window(), |_| Some(OPEN_AT)).is_ok());
        assert_eq!(
            editor.calls(),
            [
                EditorCall::Create,
                EditorCall::SetParent,
                EditorCall::SetSize(OPEN_AT),
                EditorCall::Show,
            ]
        );
    }

    #[test]
    fn an_editor_of_a_fixed_size_is_not_sized() {
        let editor = FakeEditor::default();
        let mut asked = false;
        let attached = attach_editor("test", &editor, window(), |_| {
            asked = true;
            Some(OPEN_AT)
        });
        assert!(attached.is_ok());
        assert!(!asked);
        assert_eq!(editor.calls(), [EditorCall::SetParent, EditorCall::Show]);
    }

    #[test]
    fn an_editor_that_cannot_be_parented_is_not_sized_or_shown() {
        let editor = FakeEditor::default();
        editor.resizable.store(true, Ordering::Relaxed);
        editor.fail_set_parent.store(true, Ordering::Relaxed);
        assert!(attach_editor("test", &editor, window(), |_| Some(OPEN_AT)).is_err());
        assert_eq!(editor.calls(), [EditorCall::SetParent]);
    }

    #[test]
    fn a_refused_size_or_show_leaves_the_editor_attached() {
        let editor = FakeEditor::default();
        editor.resizable.store(true, Ordering::Relaxed);
        editor.fail_set_size.store(true, Ordering::Relaxed);
        editor.fail_show.store(true, Ordering::Relaxed);
        assert!(attach_editor("test", &editor, window(), |_| Some(OPEN_AT)).is_ok());
        assert_eq!(
            editor.calls(),
            [
                EditorCall::SetParent,
                EditorCall::SetSize(OPEN_AT),
                EditorCall::Show,
            ]
        );
    }

    #[test]
    fn no_editor_is_created_for_a_platform_the_plugin_has_none_for() {
        let editor = FakeEditor::default();
        editor.unsupported.store(true, Ordering::Relaxed);
        assert!(create_editor("test", &editor).is_err());
        assert_eq!(editor.calls(), []);
    }

    #[test]
    fn a_failed_create_is_an_error() {
        let editor = FakeEditor::default();
        editor.fail_create.store(true, Ordering::Relaxed);
        assert!(create_editor("test", &editor).is_err());
        assert_eq!(editor.calls(), [EditorCall::Create]);
    }
}
