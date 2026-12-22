use super::handler::WxpCommandHandler;
use novonotes_run_loop::RunLoop;
use send_wrapper::SendWrapper;
use std::rc::Rc;

/// Wires the JS `invoke()` bridge into the WebView.
///
/// wry's IPC callback is synchronous and runs on the run loop thread, but
/// commands may be async. We therefore spawn the work onto the run loop and
/// return immediately: blocking here would stall the WebView and, in plugin
/// hosts, risk deadlocking the host's UI thread. The response is delivered
/// later by `handle_ipc` evaluating JS back into the page.
#[cfg(feature = "webview")]
pub(crate) fn setup_invoke_handler_internal(
    builder: wry::WebViewBuilder,
    handler: Rc<WxpCommandHandler>,
    // [Freqlab Nova] When set, IPC from pages on other origins is dropped.
    allowed_origins: Option<Vec<String>>,
) -> wry::WebViewBuilder {
    builder.with_ipc_handler(move |req: wry::http::Request<String>| {
        if let Some(allowed) = &allowed_origins {
            let origin = origin_of(&req.uri().to_string());
            if !allowed.contains(&origin) {
                log::warn!("dropped IPC from a page outside the editor bundle: {origin}");
                return;
            }
        }
        receive_ipc(&handler, req.body().clone());
    })
}

/// [Freqlab Nova] Runs one `invoke()` message from the page (the IPC body, as the page's
/// `window.ipc.postMessage` sent it) through `handler`, answering the page through the
/// handler's WebView. wxp's builder calls it for its own WebViews; a WebView in another
/// process ([`RemoteWebView`](crate::RemoteWebView)) calls it with the messages its page
/// sent there. Call it on the run loop thread; the command runs later, on the run loop.
pub fn receive_ipc(handler: &Rc<WxpCommandHandler>, body: String) {
    let handler = SendWrapper::new(handler.clone());
    let posted = RunLoop::post(move |run_loop| {
        let handle = run_loop.spawn(async move {
            let handler = handler.take();
            handler.handle_ipc(&body).await;
        });
        // Detach: the command resolves the JS promise itself, so nothing here
        // needs the result and awaiting it would defeat the purpose.
        drop(handle);
    });
    if posted.is_err() {
        log::warn!("dropped an IPC message: the run loop isn't running on this thread");
    }
}

/// [Freqlab Nova] `scheme://host[:port]` of a URL, lowercased; the input itself if it has
/// no authority.
#[cfg_attr(not(feature = "webview"), allow(dead_code))]
pub(crate) fn origin_of(url: &str) -> String {
    let lower = url.trim().to_ascii_lowercase();
    let Some((scheme, rest)) = lower.split_once("://") else {
        return lower;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    // Drop any userinfo.
    let host = authority.rsplit('@').next().unwrap_or(authority);
    format!("{scheme}://{host}")
}

#[cfg(test)]
mod origin_tests {
    use super::origin_of;

    #[test]
    fn extracts_origins() {
        assert_eq!(
            origin_of("nova-plugin://localhost/index.html"),
            "nova-plugin://localhost"
        );
        assert_eq!(
            origin_of("http://nova-plugin.localhost/a?b#c"),
            "http://nova-plugin.localhost"
        );
        assert_eq!(origin_of("http://127.0.0.1:5173/"), "http://127.0.0.1:5173");
        assert_eq!(
            origin_of("HTTPS://User@Evil.example.com/x"),
            "https://evil.example.com"
        );
        assert_eq!(origin_of("about:blank"), "about:blank");
    }
}
