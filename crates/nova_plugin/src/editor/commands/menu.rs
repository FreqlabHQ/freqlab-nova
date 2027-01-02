//! Parameter controls and the host: the host's parameter menu, or Nova's own where it has
//! none (`nova.param.contextMenu`, `nova.param.menu`, `nova.param.menuAction`); where each control is
//! (`nova.param.layout`); clicks the host may take (`nova.param.controlClick`).

use std::rc::Rc;

use serde_json::json;
use wxp::WxpCommandHandler;

use super::{EditorSession, index_arg};
use crate::param_menu;

pub(super) fn register(handler: &Rc<WxpCommandHandler>, session: &Rc<EditorSession>) {
    {
        let session = session.clone();
        handler.register_sync("nova.param.contextMenu", move |ctx| {
            let index = index_arg(&session, &ctx)?;
            let x = ctx.arg::<f64>("x").map_err(|e| e.to_string())?;
            let y = ctx.arg::<f64>("y").map_err(|e| e.to_string())?;
            let scale = session.host_units_per_css_pixel(ctx.arg::<f64>("scale").ok());
            let id = session.shared.info.params[index].id;
            let shown = session.shared.host.gui.as_ref().is_some_and(|gui| {
                gui.popup_param_menu(id, (x * scale).round() as i32, (y * scale).round() as i32)
            });
            if shown {
                return Ok::<_, String>(json!({ "shown": true }));
            }
            // No host menu (AU, LV2, the standalone, a host that refused): the page draws
            // Nova's own.
            let items = param_menu::items(&session.shared, index);
            Ok(json!({ "shown": false, "items": param_menu::to_json(&items) }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.param.menu", move |ctx| {
            let index = index_arg(&session, &ctx)?;
            let items = param_menu::items(&session.shared, index);
            Ok::<_, String>(json!({ "items": param_menu::to_json(&items) }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.param.menuAction", move |ctx| {
            let index = index_arg(&session, &ctx)?;
            let action = ctx.arg::<u32>("action").map_err(|e| e.to_string())?;
            Ok::<_, String>(json!({ "ok": param_menu::perform(&session.shared, index, action) }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.param.layout", move |ctx| {
            let controls = ctx
                .arg::<Vec<(u32, f64, f64, f64, f64)>>("controls")
                .map_err(|e| e.to_string())?;
            let scale = session.host_units_per_css_pixel(ctx.arg::<f64>("scale").ok());
            let params = &session.shared.params;
            let controls = controls
                .into_iter()
                .filter(|(id, ..)| params.index_of(*id).is_some())
                .map(|(id, x, y, width, height)| crate::shared::ControlRect {
                    id,
                    x,
                    y,
                    width,
                    height,
                })
                .collect();
            session.shared.editor.controls.set(scale, controls);
            Ok::<_, String>(json!({ "ok": true }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.param.controlClick", move |ctx| {
            let id = ctx.arg::<u32>("id").map_err(|e| e.to_string())?;
            let secondary = ctx.arg::<bool>("secondary").unwrap_or(false);
            if session.shared.params.index_of(id).is_none() {
                return Err(format!("unknown parameter id {id}"));
            }
            let handled = session
                .shared
                .host
                .gui
                .as_ref()
                .is_some_and(|gui| gui.param_control_click(id, secondary));
            Ok::<_, String>(json!({ "handled": handled }))
        });
    }
}
