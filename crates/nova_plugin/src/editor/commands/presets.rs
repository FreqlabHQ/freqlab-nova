//! Presets and state from the editor: `nova.presets.load` (factory presets),
//! `nova.presets.user.*` (the user preset folder and files), `nova.state.export` and
//! `nova.state.import`.

use std::rc::Rc;

use serde_json::{Value, json};
use wxp::WxpCommandHandler;

use super::{EditorSession, optional_arg};

pub(super) fn register(handler: &Rc<WxpCommandHandler>, session: &Rc<EditorSession>) {
    {
        let session = session.clone();
        handler.register_sync("nova.presets.load", move |ctx| {
            let key = ctx.arg::<String>("key").map_err(|e| e.to_string())?;
            session.shared.load_preset_from_editor(&key)?;
            Ok::<_, String>(json!({ "ok": true }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.presets.user.list", move |_| {
            let presets: Vec<Value> = crate::user_presets::list(session.shared.info)
                .into_iter()
                .map(|preset| json!({ "name": preset.name, "category": preset.category, "path": preset.path }))
                .collect();
            let folder = crate::user_presets::dir(session.shared.info);
            Ok::<_, String>(json!({ "presets": presets, "folder": folder }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.presets.user.save", move |ctx| {
            let name = ctx.arg::<String>("name").map_err(|e| e.to_string())?;
            let category = optional_arg::<String>(&ctx, "category")?.unwrap_or_default();
            let path = optional_arg::<String>(&ctx, "path")?.map(std::path::PathBuf::from);
            if let Some(path) = &path {
                // Only where the user chose to save, and only as a preset file.
                if !session.chosen_paths.borrow().contains(path) {
                    return Err("save to a path from client.saveFile, or omit it to use the user preset folder".to_string());
                }
                if path
                    .extension()
                    .is_none_or(|extension| extension != crate::user_presets::EXTENSION)
                {
                    return Err(format!(
                        "preset files end in .{}",
                        crate::user_presets::EXTENSION
                    ));
                }
            }
            let path = session.shared.save_user_preset(&name, &category, path)?;
            Ok::<_, String>(json!({ "path": path }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.presets.user.load", move |ctx| {
            let path =
                std::path::PathBuf::from(ctx.arg::<String>("path").map_err(|e| e.to_string())?);
            if !session.may_use(&path) {
                return Err(
                    "load a preset from the user preset folder or a path from client.openFile"
                        .to_string(),
                );
            }
            let name = session.shared.load_user_preset(&path)?;
            Ok::<_, String>(json!({ "name": name }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.presets.user.delete", move |ctx| {
            let path = ctx.arg::<String>("path").map_err(|e| e.to_string())?;
            crate::user_presets::delete(session.shared.info, std::path::Path::new(&path))?;
            session.shared.host.state.presets_changed();
            Ok::<_, String>(json!({ "ok": true }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.state.export", move |_| {
            let bytes = session
                .shared
                .save_state_bytes()
                .map_err(|e| e.to_string())?;
            let state: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
            Ok::<_, String>(json!({ "state": state }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.state.import", move |ctx| {
            let state = ctx.arg::<Value>("state").map_err(|e| e.to_string())?;
            let bytes = serde_json::to_vec(&state).map_err(|e| e.to_string())?;
            session
                .shared
                .restore_state_bytes(&bytes, crate::shared::Restore::Preset)?;
            Ok::<_, String>(json!({ "ok": true }))
        });
    }
}
