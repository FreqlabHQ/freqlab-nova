//! The plugin's editor, as plugin.toml's `[ui] option` picks it: none (the host's generic
//! controls), the WebView (`dom`, `r3f-hybrid`, `r3f-full`; the `editor` feature) or the
//! plugin's own native view (`native`; the `native-editor` feature).
//!
//! Both editors run inside `nova_gui_host`'s controller, which every format backend drives
//! through `PluginGuiExtension`; only what draws the editor differs.

use std::sync::Arc;

use nova_plugin_api::{PluginDescriptor, PluginGuiExtension, PluginInstanceContext};

use crate::editor::UiSource;
use crate::info::UiOption;
use crate::plugin_dsp::Dsp;
use crate::shared::Shared;

/// How often an open editor's idle work runs (about 30 Hz): the web editor pushes
/// parameter changes to its page, a visible native editor's `EditorWindow::idle` runs.
#[cfg(any(feature = "editor", feature = "native-editor"))]
pub(crate) const EDITOR_TICK: std::time::Duration = std::time::Duration::from_millis(33);

/// The editor for a new instance; `None` when the host shows its generic controls.
#[cfg_attr(
    not(feature = "native-editor"),
    expect(
        clippy::extra_unused_type_parameters,
        reason = "only a build with native editors asks the DSP for one (`D::editor`)"
    )
)]
pub(crate) fn create<D: Dsp>(
    shared: Arc<Shared>,
    descriptor: PluginDescriptor,
    context: &PluginInstanceContext,
    ui: UiSource,
    editor_helper: &'static [u8],
) -> Option<Arc<dyn PluginGuiExtension>> {
    match shared.info.ui.option {
        UiOption::None => None,
        #[cfg(feature = "native-editor")]
        UiOption::Native => native::<D>(shared, context),
        #[cfg(not(feature = "native-editor"))]
        UiOption::Native => native_unavailable(&shared),
        UiOption::Dom | UiOption::R3fHybrid | UiOption::R3fFull => {
            crate::editor::create_controller(shared, descriptor, context, ui, editor_helper)
        }
    }
}

#[cfg(feature = "native-editor")]
fn native<D: Dsp>(
    shared: Arc<Shared>,
    context: &PluginInstanceContext,
) -> Option<Arc<dyn PluginGuiExtension>> {
    let Some(editor) = D::editor() else {
        log::warn!(
            "{}: plugin.toml asks for a native editor ([ui] option = \"native\"), but Dsp::editor returned None; the host shows generic controls",
            shared.info.name
        );
        return None;
    };
    Some(crate::native_editor::create_controller(
        shared, context, editor,
    ))
}

#[cfg(not(feature = "native-editor"))]
fn native_unavailable(shared: &Shared) -> Option<Arc<dyn PluginGuiExtension>> {
    log::warn!(
        "{}: plugin.toml asks for a native editor ([ui] option = \"native\"), but nova_plugin was built without its `native-editor` feature; the host shows generic controls",
        shared.info.name
    );
    None
}

#[cfg(any(feature = "editor", feature = "native-editor"))]
mod host {
    use std::sync::Arc;

    use nova_gui_host::{GuiController, GuiFactory, GuiResizeHandle, GuiSizeLimits};
    use nova_plugin_api::{GuiSize, GuiSizeUnit, PluginGuiExtension, PluginInstanceContext};

    use crate::shared::Shared;

    /// The editor's resize handle, kept in [`Shared`] for the session's window size.
    pub(crate) type ResizeHandle = GuiResizeHandle;

    fn gui_size((width, height): (u32, u32)) -> GuiSize {
        GuiSize { width, height }
    }

    /// The editor's size policy from plugin.toml's `[ui]`, at the session's zoom, kept in
    /// `shared` for saving and restoring the window size.
    pub(crate) fn resize_handle(shared: &Shared) -> GuiResizeHandle {
        let ui = &shared.info.ui;
        let resize = GuiResizeHandle::new(
            gui_size(ui.size),
            GuiSizeLimits {
                min: gui_size(ui.min_size),
                max: gui_size(ui.max_size),
            },
            ui.resizable,
            ui.keep_aspect_ratio,
        );
        resize.set_user_scale(shared.user_scale());
        let _ = shared.editor.resize.set(resize.clone());
        resize
    }

    /// How many of the host's units one logical pixel of the editor is, for positions
    /// handed to the host (a parameter menu, the controls' boxes), where `scale` is the
    /// physical pixels per logical pixel: `scale` for a host that counts physical pixels,
    /// 1 for one that counts points.
    pub(crate) fn host_units_per_logical_pixel(resize: &GuiResizeHandle, scale: f64) -> f64 {
        units_per_logical_pixel(resize.host_size_unit(), scale)
    }

    fn units_per_logical_pixel(unit: GuiSizeUnit, scale: f64) -> f64 {
        match unit {
            GuiSizeUnit::PhysicalPixels => scale,
            GuiSizeUnit::LogicalPoints => 1.0,
        }
    }

    /// The controller the format backends drive, running the editors `factory` makes.
    pub(crate) fn controller(
        factory: impl GuiFactory,
        resize: GuiResizeHandle,
        context: &PluginInstanceContext,
    ) -> Arc<dyn PluginGuiExtension> {
        Arc::new(GuiController::new_with_resize_handle(
            factory,
            resize,
            context.host_context.clone(),
            context.host_gui.clone(),
        ))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn positions_follow_the_hosts_unit_not_the_platform() {
            assert_eq!(
                units_per_logical_pixel(GuiSizeUnit::PhysicalPixels, 1.5),
                1.5
            );
            assert_eq!(
                units_per_logical_pixel(GuiSizeUnit::LogicalPoints, 1.5),
                1.0
            );
        }
    }
}

#[cfg(any(feature = "editor", feature = "native-editor"))]
pub(crate) use host::{ResizeHandle, controller, host_units_per_logical_pixel, resize_handle};

/// Never made: no editor in this build to resize.
#[cfg(not(any(feature = "editor", feature = "native-editor")))]
pub(crate) enum ResizeHandle {}

#[cfg(not(any(feature = "editor", feature = "native-editor")))]
impl ResizeHandle {
    pub(crate) fn current_size(&self) -> nova_plugin_api::GuiSize {
        match *self {}
    }

    pub(crate) fn restore_size(&self, _size: nova_plugin_api::GuiSize) {
        match *self {}
    }

    pub(crate) fn set_user_scale(&self, _user_scale: f64) {
        match *self {}
    }
}
