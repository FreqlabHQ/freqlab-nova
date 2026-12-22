use super::async_command::AsyncCommandFn;
use super::command::SyncCommandFn;
use super::context::CommandContext;
use super::invoke::{InvokeRequest, InvokeResponse};
use super::unified::DynUnifiedCommand;
use crate::WebViewDispatch;
use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;

/// A handler that manages and executes commands accepting `invoke()` calls from JavaScript.
///
/// Register commands with [`register_sync`](Self::register_sync) / [`register_async`](Self::register_async),
/// then pass it to the builder with
/// [`WxpWebViewBuilder::with_command_handler`](crate::WxpWebViewBuilder::with_command_handler).
///
/// Can be shared across multiple locations as `Rc<WxpCommandHandler>`.
/// Internally holds a [`WebViewDispatch`] that does not extend the WebView lifetime.
///
/// Command closures are executed on the run loop thread.
pub struct WxpCommandHandler {
    commands: RefCell<HashMap<String, DynUnifiedCommand>>,
    // The handler is often kept next to application state. Holding only dispatch avoids turning the
    // command table into a hidden owner that keeps a closed WebView alive.
    webview: RefCell<Option<WebViewDispatch>>,
}

impl WxpCommandHandler {
    /// Creates a new `WxpCommandHandler`.
    pub fn new() -> Self {
        Self {
            commands: RefCell::new(HashMap::new()),
            webview: RefCell::new(None),
        }
    }

    /// Sets the WebView dispatch handle.
    ///
    /// [Freqlab Nova] Public for WebViews wxp doesn't build ([`WebViewDispatch::remote`]):
    /// commands answer the page, and channels push to it, through this handle. wxp's builder
    /// sets it for its own WebViews.
    pub fn set_webview(&self, webview: WebViewDispatch) {
        *self.webview.borrow_mut() = Some(webview);
    }

    /// Registers a synchronous command
    pub fn register_sync<F, R, E>(&self, name: &str, handler: F) -> &Self
    where
        F: Fn(CommandContext<'_>) -> Result<R, E> + 'static,
        R: serde::Serialize + 'static,
        E: serde::Serialize + 'static,
    {
        let command = SyncCommandFn::new(name, handler);
        let mut commands = self.commands.borrow_mut();
        commands.insert(command.name().to_string(), std::rc::Rc::new(command));
        self
    }

    /// Registers an async command from a closure
    pub fn register_async<F, Fut, R, E>(&self, name: &str, handler: F) -> &Self
    where
        F: Fn(CommandContext<'_>) -> Fut + 'static,
        Fut: Future<Output = Result<R, E>> + 'static,
        R: serde::Serialize + 'static,
        E: serde::Serialize + 'static,
    {
        let command = AsyncCommandFn::new(name, handler);
        let mut commands = self.commands.borrow_mut();
        commands.insert(command.name().to_string(), std::rc::Rc::new(command));
        self
    }

    /// Processes an invoke request
    async fn invoke(&self, request: InvokeRequest) -> InvokeResponse {
        let command = self.commands.borrow().get(&request.cmd).cloned();
        let webview = match self.webview.borrow().as_ref().cloned() {
            Some(webview) => webview,
            None => return InvokeResponse::error("WebView no longer exists".to_string()),
        };

        // A queued IPC can outlive the WebView that sent it. Do not run user commands after the
        // owner is gone, even if the command does not touch the WebView itself.
        if !webview.is_alive() {
            return InvokeResponse::error("WebView no longer exists".to_string());
        }

        match command {
            Some(command) => {
                let ctx = CommandContext::new(&request.cmd, &request.inner.args, webview);

                // [Freqlab Nova] A panicking command rejects its promise instead of unwinding
                // into the run loop's native callback, which would abort the host.
                match CatchPanic(command.execute(ctx)).await {
                    Ok(Ok(value)) => InvokeResponse::success(value),
                    Ok(Err(error)) => InvokeResponse::error(error),
                    Err(()) => {
                        log::error!("command {} panicked", request.cmd);
                        InvokeResponse::error(format!("Command panicked: {}", request.cmd))
                    }
                }
            }
            None => InvokeResponse::error(format!("Command not found: {}", request.cmd)),
        }
    }

    /// Processes an IPC message and executes JavaScript
    pub(crate) async fn handle_ipc(&self, body: &str) {
        if let Ok(request) = serde_json::from_str::<InvokeRequest>(body) {
            let callback_id = request.callback;
            let error_id = request.error;
            let response = self.invoke(request).await;

            // The WebView may have been destroyed while an async command was running. In that
            // case there is no page left to receive the response, so dropping it is the only
            // meaningful behavior.
            if let Some(webview) = self.webview.borrow().as_ref().cloned() {
                let js = match (response.value, response.error) {
                    (Some(value), None) => format!(
                        "window.__WXP_INTERNALS__.invoke[{}]({})",
                        callback_id,
                        serde_json::to_string(&value).unwrap_or_else(|_| "null".to_string())
                    ),
                    (None, Some(error)) => format!(
                        "window.__WXP_INTERNALS__.invoke[{}](new Error({}))",
                        error_id,
                        serde_json::to_string(&error)
                            .unwrap_or_else(|_| "\"Unknown error\"".to_string())
                    ),
                    _ => return,
                };
                // A response is best-effort: the command already ran, and a closed page has no
                // receiver left. post_eval_script reports immediate closure, but there is nothing
                // useful to propagate back to JavaScript at this layer.
                let _ = webview.post_eval_script(js);
            }
        }
    }
}

/// [Freqlab Nova] Polls a future under `catch_unwind`, resolving to `Err(())` if it panics.
struct CatchPanic<F>(F);

impl<F: Future> Future for CatchPanic<F> {
    type Output = Result<F::Output, ()>;

    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        // SAFETY: the inner future is never moved out of `self`; this is structural pinning.
        let inner = unsafe { self.map_unchecked_mut(|this| &mut this.0) };
        // A command that panicked is dropped and never polled again, so state it left
        // half-updated isn't observed through this future.
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| inner.poll(cx))) {
            Ok(poll) => poll.map(Ok),
            Err(_) => std::task::Poll::Ready(Err(())),
        }
    }
}

impl Default for WxpCommandHandler {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::CatchPanic;
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    fn poll_once<F: Future>(future: F) -> Poll<F::Output> {
        let mut future = pin!(future);
        future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
    }

    #[test]
    fn a_panicking_command_resolves_to_an_error() {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let panicked = poll_once(CatchPanic(async { panic!("command bug") }));
        std::panic::set_hook(previous);
        assert!(matches!(panicked, Poll::Ready(Err(()))));
        assert!(matches!(
            poll_once(CatchPanic(async { 7 })),
            Poll::Ready(Ok(7))
        ));
    }
}
