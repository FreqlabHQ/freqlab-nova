//! The rack's editor is the child's: created, embedded in the window the rack's host
//! gives, sized and shown through `nova_plugin_host`, as the host would itself. With no
//! child (or a child without an editor) it opens empty at
//! [`EMPTY_EDITOR`](crate::rack::EMPTY_EDITOR), which the host may enlarge, and a child
//! loaded while it is open is embedded in it.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova::hosting::HostError;
use nova::plugin_api::{
    GuiApi, GuiConfig, GuiResizeHints, GuiSize, HostWindow, PluginError,
    PluginGuiApiSupportExtension, PluginGuiExtension, PluginGuiMainThreadExtension,
    PluginGuiQueryExtension, PluginResult,
};

use crate::rack::{MainSide, Shared, empty_editor_size, raw_window};

/// The windowing API of this platform (embedded editors only: the rack has no window of
/// its own to float).
const NATIVE: GuiApi = if cfg!(target_os = "macos") {
    GuiApi::Cocoa
} else if cfg!(windows) {
    GuiApi::Win32
} else {
    GuiApi::X11
};

pub(crate) struct RackGui(pub(crate) Arc<Shared>);

fn failed(call: &'static str, error: HostError) -> PluginError {
    log::warn!("nova rack: the child's {call} failed: {error}");
    PluginError::Message(format!("the hosted plugin's {call} failed: {error}").into())
}

impl RackGui {
    /// Runs `f` on the main-thread side, where the child is.
    fn on_main<R>(
        &self,
        f: impl FnOnce(&mut MainSide, &Shared) -> PluginResult<R>,
    ) -> PluginResult<R> {
        self.0.with_main(f).unwrap_or(Err(PluginError::Message(
            "the rack's editor is main-thread only".into(),
        )))
    }
}

impl PluginGuiExtension for RackGui {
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

impl PluginGuiApiSupportExtension for RackGui {
    fn is_api_supported(&self, api: GuiApi, is_floating: bool) -> bool {
        // With or without a child editor: the rack's opens empty without one.
        api == NATIVE && !is_floating
    }
}

impl PluginGuiQueryExtension for RackGui {
    fn preferred_api(&self) -> Option<GuiConfig> {
        Some(GuiConfig {
            api: NATIVE,
            is_floating: false,
        })
    }

    fn get_size(&self) -> PluginResult<GuiSize> {
        let size = self.0.gui_size.load(Ordering::Acquire);
        let (width, height) = ((size >> 32) as u32, size as u32);
        if width == 0 || height == 0 {
            return Err(PluginError::Message("no editor open".into()));
        }
        Ok(GuiSize { width, height })
    }

    fn can_resize(&self) -> bool {
        self.0.gui_resizable.load(Ordering::Acquire)
    }

    fn resize_hints(&self) -> Option<GuiResizeHints> {
        None
    }

    fn adjust_size(&self, size: GuiSize) -> PluginResult<GuiSize> {
        // Whether the child's editor is in it is known on the main thread; elsewhere the
        // current size is the safe answer (no change).
        self.0
            .with_main(|main, _| match main.embedded_child() {
                Some(child) => child
                    .adjust_gui_size(size.width, size.height)
                    .map(|(width, height)| GuiSize { width, height }),
                None => Some(empty_editor_size(size)),
            })
            .flatten()
            .map_or_else(|| self.get_size(), Ok)
    }
}

impl PluginGuiMainThreadExtension for RackGui {
    fn create(&self, configuration: GuiConfig) -> PluginResult<()> {
        if configuration.api != NATIVE || configuration.is_floating {
            return Err(PluginError::Message("embedded native editors only".into()));
        }
        self.on_main(|main, shared| {
            main.open_editor(shared);
            Ok(())
        })
    }

    fn destroy(&self) {
        self.0.close_editor();
    }

    fn set_scale(&self, scale: f64) -> PluginResult<()> {
        self.on_main(|main, _| {
            // The empty editor draws nothing to scale.
            if main
                .embedded_child()
                .is_none_or(|child| child.set_gui_scale(scale))
            {
                Ok(())
            } else {
                Err(PluginError::Message(
                    "the hosted plugin refused the scale".into(),
                ))
            }
        })
    }

    fn set_size(&self, size: GuiSize) -> PluginResult<()> {
        self.on_main(|main, shared| {
            match main.embedded_child() {
                Some(child) => child
                    .set_gui_size(size.width, size.height)
                    .map_err(|error| failed("gui.set_size", error))?,
                None if size == empty_editor_size(size) => {
                    if let Some(editor) = main.editor.as_mut() {
                        editor.empty_size = size;
                    }
                }
                None => {
                    return Err(PluginError::Message(
                        "the empty rack's editor is smaller than it can be".into(),
                    ));
                }
            }
            main.editor_changed(shared);
            Ok(())
        })
    }

    fn set_parent(&self, window: HostWindow) -> PluginResult<()> {
        self.on_main(|main, shared| {
            // The child's editor goes straight into the host's view: the rack draws
            // nothing of its own around it.
            if let Some(child) = main.embedded_child() {
                child
                    .set_gui_parent(raw_window(window))
                    .map_err(|error| failed("gui.set_parent", error))?;
            }
            if let Some(editor) = main.editor.as_mut() {
                editor.parent = Some(window);
            }
            main.editor_changed(shared);
            Ok(())
        })
    }

    fn show(&self) -> PluginResult<()> {
        self.on_main(|main, _| {
            if let Some(child) = main.embedded_child() {
                child
                    .show_gui()
                    .map_err(|error| failed("gui.show", error))?;
            }
            if let Some(editor) = main.editor.as_mut() {
                editor.shown = true;
            }
            Ok(())
        })
    }

    fn hide(&self) -> PluginResult<()> {
        self.on_main(|main, _| {
            if let Some(child) = main.embedded_child() {
                child
                    .hide_gui()
                    .map_err(|error| failed("gui.hide", error))?;
            }
            if let Some(editor) = main.editor.as_mut() {
                editor.shown = false;
            }
            Ok(())
        })
    }
}
