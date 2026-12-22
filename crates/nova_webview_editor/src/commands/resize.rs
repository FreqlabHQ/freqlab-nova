use std::rc::Rc;
use std::sync::Arc;

use nova_plugin_api::{HostGui, PluginError};
use serde::Deserialize;
use serde_json::json;
use wxp::{WxpCommandHandler, dpi::LogicalSize};

use nova_gui_host::GuiResizeHandle;

use crate::bounds::webview_rect;
use crate::resize_drag::NativeResizeDrag;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RequestGuiResizeRequest {
    width: f64,
    height: f64,
    drag_id: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BeginGuiResizeDragRequest {
    drag_id: u64,
    width: f64,
    height: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EndGuiResizeDragRequest {
    drag_id: u64,
}

/// Registers the resize commands the frontend runtime's resize bridge calls.
///
/// Plugins should not define their own: the host resize path has host-specific threading and
/// re-entry behaviour (`nova_gui_host`'s quirks) that `GuiResizeHandle` handles.
pub fn register_resize_commands(
    command_handler: &Rc<WxpCommandHandler>,
    host_gui: Arc<dyn HostGui>,
    gui_resize_handle: GuiResizeHandle,
) {
    let native_resize_drag = Rc::new(NativeResizeDrag::default());

    {
        let native_resize_drag = native_resize_drag.clone();
        command_handler.register_sync("begin_gui_resize_drag", move |ctx| {
            let request = ctx
                .arg::<BeginGuiResizeDragRequest>("request")
                .map_err(|e| e.to_string())?;
            let ok = native_resize_drag.begin(
                request.drag_id,
                LogicalSize::new(request.width, request.height),
            );
            Ok::<_, String>(json!({ "ok": ok }))
        });
    }

    {
        let native_resize_drag = native_resize_drag.clone();
        command_handler.register_sync("end_gui_resize_drag", move |ctx| {
            let request = ctx
                .arg::<EndGuiResizeDragRequest>("request")
                .map_err(|e| e.to_string())?;
            native_resize_drag.end(request.drag_id);
            Ok::<_, String>(json!({ "ok": true }))
        });
    }

    {
        command_handler.register_sync("request_gui_resize", move |ctx| {
            let request = ctx
                .arg::<RequestGuiResizeRequest>("request")
                .map_err(|e| e.to_string())?;

            let requested = native_resize_drag.resolve_size(
                request.drag_id,
                LogicalSize::new(request.width, request.height),
            );
            let web_view = ctx.webview();
            let dpi = gui_resize_handle.dpi_converter();
            let size = gui_resize_handle
                .request_resize(requested, host_gui.as_ref(), |size| {
                    web_view
                        .post_set_bounds(webview_rect(&dpi, size))
                        .map_err(|error| {
                            PluginError::Message(
                                format!("failed to resize webview: {error}").into(),
                            )
                        })
                })
                .map_err(|e| e.to_string())?;
            Ok::<_, String>(json!({
                "ok": true,
                "width": size.width,
                "height": size.height,
            }))
        });
    }
}
