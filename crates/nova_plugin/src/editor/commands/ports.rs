//! Bus sets from the editor: `nova.busConfig.request` asks for one of plugin.toml's
//! `[audio] bus_configs`, as `MainContext::request_bus_config` does. The selected set is in
//! `nova.hello` (`busConfig`) and pushed as `{ type: "busConfig" }` when it changes.

use std::rc::Rc;
use std::sync::atomic::Ordering;

use serde_json::{Value, json};
use wxp::WxpCommandHandler;

use super::EditorSession;
use crate::shared::Shared;

/// `{ index, names }`: the selected bus set and every set's name (none without
/// `[audio] bus_configs`).
pub(super) fn bus_config_json(shared: &Shared) -> Value {
    let names: Vec<&str> = shared.info.bus_configs.iter().map(|set| set.name).collect();
    json!({
        "index": shared.ports.bus_config.load(Ordering::Acquire),
        "names": names,
    })
}

impl EditorSession {
    /// `[main-thread]` The bus set when it changed since the page last heard of it.
    pub(super) fn bus_config_to_push(&self) -> Option<Value> {
        let index = self.shared.ports.bus_config.load(Ordering::Acquire);
        (index != self.bus_config_seen.replace(index)).then(|| bus_config_json(&self.shared))
    }

    /// `[main-thread]` Asks for bus set `index`: false when it is out of range.
    pub(super) fn request_bus_config(&self, index: usize) -> bool {
        let asked = self
            .shared
            .with_main_context(|context| context.request_bus_config(index));
        if asked {
            // The request is applied in the next main-thread callback.
            self.shared.host.lifecycle.request_callback();
        }
        asked
    }
}

pub(super) fn register(handler: &Rc<WxpCommandHandler>, session: &Rc<EditorSession>) {
    let session = session.clone();
    handler.register_sync("nova.busConfig.request", move |ctx| {
        let index = ctx.arg::<usize>("index").map_err(|e| e.to_string())?;
        Ok::<_, String>(json!({ "ok": session.request_bus_config(index) }))
    });
}
