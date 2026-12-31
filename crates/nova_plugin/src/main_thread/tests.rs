//! The editor's calls to the main-thread side, and the events it sends back.

use std::sync::Arc;

use serde_json::json;

use super::{MainContext, MainThread};
use crate::shared::Shared;

struct NoHost;
impl nova_plugin_api::HostParams for NoHost {
    fn request_flush(&self) {}
}
impl nova_plugin_api::HostState for NoHost {
    fn mark_dirty(&self) {}
}
impl nova_plugin_api::HostLifecycle for NoHost {
    fn request_restart(&self) {}
    fn request_process(&self) {}
    fn request_callback(&self) {}
}

/// Accepts the key "ABC" at once and announces it, as a licence check that finished would.
struct Licence;

impl MainThread for Licence {
    fn call(
        &mut self,
        name: &str,
        args: &serde_json::Value,
        context: &mut MainContext<'_>,
    ) -> Result<serde_json::Value, String> {
        match name {
            "activate" => {
                let accepted = args["key"] == "ABC";
                context.emit("licence", json!({ "licensed": accepted }));
                Ok(json!({ "accepted": accepted }))
            }
            _ => Err(format!("no call {name}")),
        }
    }
}

fn plugin(main: Option<Box<dyn MainThread>>) -> Arc<Shared> {
    let shared = Shared::bare(
        &crate::offline::tests::INFO,
        Arc::new(NoHost),
        Arc::new(NoHost),
        Arc::new(NoHost),
    );
    *shared.main_thread.plugin.lock() = main;
    shared
}

#[test]
fn the_editor_calls_the_main_thread_side_and_hears_its_events() {
    let shared = plugin(Some(Box::new(Licence)));
    assert_eq!(
        shared.call_main("activate", &json!({ "key": "ABC" })),
        Ok(json!({ "accepted": true }))
    );
    let events: Vec<_> = shared.editor.main_events.lock().drain(..).collect();
    assert_eq!(
        events,
        [("licence".to_string(), json!({ "licensed": true }))]
    );
    assert_eq!(
        shared.call_main("refund", &json!(null)),
        Err("no call refund".to_string()),
        "the plugin's own error"
    );
}

#[test]
fn a_call_without_a_main_thread_side_fails_with_a_reason() {
    let shared = plugin(None);
    let error = shared.call_main("activate", &json!(null)).unwrap_err();
    assert!(error.contains("no main-thread side"), "{error}");
}

#[test]
fn events_wait_for_the_editor_up_to_a_limit() {
    let shared = plugin(None);
    shared.with_main_context(|context| {
        for index in 0..super::MAIN_TO_EDITOR_CAPACITY {
            assert!(context.emit("tick", json!(index)));
        }
        assert!(!context.emit("tick", json!("one too many")));
    });
}
