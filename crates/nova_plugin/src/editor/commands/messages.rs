//! Messages between the editor and the DSP: `nova.message.send` (8 floats),
//! `nova.message.sendBytes` (binary messages and requests) and `nova.cpuLoad.get`; and
//! calls to the main-thread side, `nova.main.call`.

use std::rc::Rc;
use std::sync::atomic::Ordering;

use serde_json::json;
use wxp::WxpCommandHandler;

use super::{EditorSession, optional_arg};

pub(super) fn register(handler: &Rc<WxpCommandHandler>, session: &Rc<EditorSession>) {
    {
        let session = session.clone();
        handler.register_sync("nova.message.send", move |ctx| {
            let tag = ctx.arg::<u32>("tag").map_err(|e| e.to_string())?;
            let values = optional_arg::<Vec<f32>>(&ctx, "values")?.unwrap_or_default();
            if values.len() > 8 {
                return Err("a message carries at most 8 numbers".to_string());
            }
            if !session
                .shared
                .send_to_dsp_from_editor(crate::Message::new(tag, &values))
            {
                return Err("message queue is full".to_string());
            }
            Ok::<_, String>(json!({ "ok": true }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.message.sendBytes", move |ctx| {
            use base64::Engine as _;
            let tag = ctx.arg::<u32>("tag").map_err(|e| e.to_string())?;
            let id = optional_arg::<u32>(&ctx, "id")?.unwrap_or(0);
            let encoded = optional_arg::<String>(&ctx, "bytes")?.unwrap_or_default();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(encoded.as_bytes())
                .map_err(|e| format!("bytes aren't base64: {e}"))?;
            if bytes.len() > crate::MAX_PAYLOAD_BYTES {
                return Err(format!(
                    "a binary message carries at most {} bytes",
                    crate::MAX_PAYLOAD_BYTES
                ));
            }
            session.shared.editor.to_dsp_bytes.ensure();
            if !session.shared.editor.to_dsp_bytes.push(tag, id, &bytes) {
                return Err("binary message queue is full".to_string());
            }
            session.shared.host.lifecycle.request_process();
            Ok::<_, String>(json!({ "ok": true }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.main.call", move |ctx| {
            let name = ctx.arg::<String>("name").map_err(|e| e.to_string())?;
            let args = optional_arg::<serde_json::Value>(&ctx, "args")?.unwrap_or_default();
            let result = session.shared.call_main(&name, &args)?;
            Ok::<_, String>(json!({ "result": result }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.cpuLoad.get", move |_| {
            let shared = &session.shared;
            Ok::<_, String>(json!({
                "load": shared.active.load.load(),
                "overruns": shared.active.load.overruns(),
                "active": shared.active.sample_rate.load(Ordering::Acquire) != 0,
            }))
        });
    }
}
