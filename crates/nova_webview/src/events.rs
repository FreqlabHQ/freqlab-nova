//! What a backend reports to the editor host after creation, from callbacks that must not act
//! themselves (WebView2 never completes a WebView built from inside its own event).

use std::cell::RefCell;
use std::rc::Rc;

/// Something the editor host must act on, collected until it polls.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WebViewEvent {
    /// The page's content process kept ending (more than three times a minute); the backend
    /// stopped reloading it. On macOS this is also how a WebContent process that can't start
    /// at all shows up (a sandboxed host without the network client entitlement), so the
    /// host must show a native message: a page can't render without that process.
    ContentProcessGaveUp,
    /// The process the WebView lives in ended: WebView2's browser process on Windows
    /// (crashed, killed, or ended by a runtime update or repair), the editor helper on
    /// Linux. The WebView is closed for good and must be built again.
    BrowserProcessExited,
    /// Windows: WebView2 couldn't create the WebView after the backend returned it, even
    /// after retrying on a fresh environment. Nothing will appear in its place.
    CreationFailed(String),
    /// Linux: the editor helper found the WebView runtime or the display unusable after the
    /// backend returned (the helper checks when it starts).
    RuntimeUnavailable(crate::RuntimeProblem),
    /// The user closed a floating editor's window (the WebView lives on, hidden, until the
    /// host closes the editor).
    WindowClosed,
    /// Files from another app were dropped on the page, while drops are on
    /// ([`WebView::set_file_drops`](crate::WebView::set_file_drops)): their paths. The page
    /// has its own `drop` event for the same drop.
    FilesDropped(Vec<std::path::PathBuf>),
}

/// A UI-thread queue of [`WebViewEvent`]s shared by a backend and the editor host. Clones
/// share one queue.
#[derive(Debug, Clone, Default)]
pub struct WebViewEvents(Rc<RefCell<Vec<WebViewEvent>>>);

impl WebViewEvents {
    /// Queues `event`, unless an equal one is already waiting.
    pub fn report(&self, event: WebViewEvent) {
        let mut events = self.0.borrow_mut();
        // A browser process exit reaches every WebView on it, and an unresponsive renderer
        // repeats; one of each until the host polls is enough.
        if !events.contains(&event) {
            events.push(event);
        }
    }

    /// The events reported since the last call, oldest first.
    pub fn take(&self) -> Vec<WebViewEvent> {
        std::mem::take(&mut self.0.borrow_mut())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_are_collected_once_until_taken() {
        let events = WebViewEvents::default();
        let backend = events.clone();
        backend.report(WebViewEvent::BrowserProcessExited);
        backend.report(WebViewEvent::BrowserProcessExited);
        backend.report(WebViewEvent::CreationFailed("E_FAIL".into()));
        assert_eq!(
            events.take(),
            vec![
                WebViewEvent::BrowserProcessExited,
                WebViewEvent::CreationFailed("E_FAIL".into())
            ]
        );
        assert!(events.take().is_empty());
    }
}
