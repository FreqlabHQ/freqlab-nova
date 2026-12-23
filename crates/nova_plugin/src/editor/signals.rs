//! Per-editor signal bridge: the editor's nova_signal session and transport.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use nova_signal::transport::FETCH_SCHEME;
use nova_signal::{
    DEFAULT_BUDGET_BYTES, DEFAULT_ENCODING, FetchStore, ScriptSink, SignalEncoding, SignalSession,
    SignalSources, SignalSpec, SignalTransport, make_transport,
};
use nova_webview_editor::nova_webview::{AssetResponse, SchemeHandler, scheme_origin};
use wxp::WebViewDispatch;

/// Environment override for comparing transports in a host without rebuilding.
pub(crate) const ENCODING_ENV: &str = "NOVA_SIGNAL_ENCODING";

struct DispatchSink(WebViewDispatch);

impl ScriptSink for DispatchSink {
    fn eval(&self, script: String) -> Result<(), nova_signal::ScriptError> {
        self.0
            .post_eval_script(script)
            .map_err(|e| e.to_string().into())
    }
}

pub(crate) struct SignalBridge {
    session: RefCell<Option<SignalSession>>,
    transport: RefCell<Option<Box<dyn SignalTransport>>>,
    dispatch: RefCell<Option<WebViewDispatch>>,
    encoding: SignalEncoding,
    fetch_store: Option<FetchStore>,
    batch: RefCell<Vec<u8>>,
    send_errors: Cell<u64>,
}

impl SignalBridge {
    pub(crate) fn new(
        sources: Arc<SignalSources>,
        specs: Vec<SignalSpec>,
    ) -> std::io::Result<Self> {
        let encoding = std::env::var(ENCODING_ENV)
            .ok()
            .and_then(|value| SignalEncoding::parse(&value))
            .unwrap_or(DEFAULT_ENCODING);
        let fetch_store = (encoding == SignalEncoding::Fetch)
            .then(|| FetchStore::new(format!("{}/", scheme_origin(FETCH_SCHEME)), 8));
        Ok(Self {
            session: RefCell::new(Some(SignalSession::spawn(sources, specs)?)),
            transport: RefCell::new(None),
            dispatch: RefCell::new(None),
            encoding,
            fetch_store,
            batch: RefCell::new(Vec::with_capacity(DEFAULT_BUDGET_BYTES)),
            send_errors: Cell::new(0),
        })
    }

    pub(crate) fn encoding(&self) -> SignalEncoding {
        self.encoding
    }

    /// The `nova-signal://` scheme for the fetch transport, when it's in use.
    pub(crate) fn fetch_scheme(&self) -> Option<(String, SchemeHandler)> {
        let store = self.fetch_store.clone()?;
        let handler: SchemeHandler = Arc::new(move |method: &str, path: &str| {
            // The page origin is nova-plugin://, so the batch is a cross-origin read.
            let cors = ("Access-Control-Allow-Origin", "*".to_string());
            if method == "OPTIONS" {
                return AssetResponse {
                    status: 204,
                    headers: vec![cors, ("Access-Control-Allow-Headers", "*".to_string())],
                    body: Default::default(),
                };
            }
            match store.take_path(path) {
                Some(bytes) => AssetResponse {
                    status: 200,
                    headers: vec![
                        ("Content-Type", "application/octet-stream".to_string()),
                        ("Cache-Control", "no-store".to_string()),
                        cors,
                    ],
                    body: bytes.into(),
                },
                None => AssetResponse {
                    status: 404,
                    headers: vec![cors],
                    body: Default::default(),
                },
            }
        });
        Some((FETCH_SCHEME.to_string(), handler))
    }

    pub(crate) fn subscribe(&self, dispatch: WebViewDispatch, keys: &[String]) -> Vec<SignalSpec> {
        let session = self.session.borrow();
        let Some(session) = session.as_ref() else {
            return Vec::new();
        };
        if self.transport.borrow().is_none() {
            let transport = make_transport(
                self.encoding,
                DispatchSink(dispatch.clone()),
                self.fetch_store.clone(),
            );
            match transport {
                Ok(transport) => *self.transport.borrow_mut() = Some(transport),
                Err(error) => {
                    log::error!("signals: {error}");
                    return Vec::new();
                }
            }
            *self.dispatch.borrow_mut() = Some(dispatch);
        }
        let matched: Vec<SignalSpec> = session
            .specs()
            .iter()
            .filter(|spec| keys.contains(&spec.key))
            .cloned()
            .collect();
        let ids: Vec<u32> = matched.iter().map(|spec| spec.id).collect();
        session.set_subscriptions(&ids);
        matched
    }

    pub(crate) fn unsubscribe(&self) {
        if let Some(session) = self.session.borrow().as_ref() {
            session.set_subscriptions(&[]);
        }
    }

    /// Pauses or resumes analysis and tells the page, because hosts differ in whether hiding
    /// the editor view fires `visibilitychange`.
    pub(crate) fn set_visible(&self, visible: bool) {
        if let Some(session) = self.session.borrow().as_ref() {
            session.set_visible(visible);
        }
        if let Some(dispatch) = self.dispatch.borrow().as_ref() {
            let _ = dispatch.post_eval_script(format!(
                "window.__novaEditorVisibility&&window.__novaEditorVisibility({visible})"
            ));
        }
    }

    /// `[main-thread]` Sends one batch of changed frames.
    pub(crate) fn tick(&self) {
        let session = self.session.borrow();
        let transport = self.transport.borrow();
        let (Some(session), Some(transport)) = (session.as_ref(), transport.as_ref()) else {
            return;
        };
        let mut batch = self.batch.borrow_mut();
        if session.collect(DEFAULT_BUDGET_BYTES, &mut batch).is_some()
            && transport.send(&batch).is_err()
        {
            self.send_errors.set(self.send_errors.get() + 1);
        }
    }

    pub(crate) fn stats(&self) -> serde_json::Value {
        let stats = self
            .session
            .borrow()
            .as_ref()
            .map(SignalSession::stats)
            .unwrap_or_default();
        serde_json::json!({
            "encoding": self.encoding.as_str(),
            "stats": stats,
            "sendErrors": self.send_errors.get(),
        })
    }

    /// Stops analysis and joins the worker. Idempotent.
    pub(crate) fn shutdown(&self) {
        self.transport.borrow_mut().take();
        self.dispatch.borrow_mut().take();
        drop(self.session.borrow_mut().take());
    }
}
