use std::{cell::Cell, rc::Rc};

/// How far the current page has loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageLoadState {
    /// No content has started loading. Native WebView creation may still be running, because some
    /// backends continue it asynchronously after the builder has returned, or it may have failed.
    /// A navigation that fails before committing also leaves this state unchanged on macOS.
    NotStarted,
    Started,
    /// Navigation has ended. Windows and Linux report this for failed navigations too, while macOS
    /// reports it only on success, so a failed navigation stays in the previous state there.
    Finished,
}

/// Handle for reading [`PageLoadState`] on the thread that owns the WebView.
///
/// It can outlive the WebView, so a watchdog can hold it without extending the WebView's lifetime.
#[derive(Clone)]
pub struct PageLoadMonitor {
    state: Rc<Cell<PageLoadState>>,
}

impl PageLoadMonitor {
    /// [Freqlab Nova] Public so other WebView backends (and their tests) can report progress
    /// through [`Self::set`].
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self {
            state: Rc::new(Cell::new(PageLoadState::NotStarted)),
        }
    }

    /// Returns the latest page load state.
    pub fn state(&self) -> PageLoadState {
        self.state.get()
    }

    /// [Freqlab Nova] Sets the state directly, for backends other than wry's.
    pub fn set(&self, state: PageLoadState) {
        self.state.set(state);
    }

    #[cfg(feature = "webview")]
    pub(crate) fn record(&self, event: wry::PageLoadEvent) {
        let state = match event {
            wry::PageLoadEvent::Started => PageLoadState::Started,
            wry::PageLoadEvent::Finished => PageLoadState::Finished,
        };
        log::info!("WebView page load state: {state:?}");
        self.state.set(state);
    }
}
