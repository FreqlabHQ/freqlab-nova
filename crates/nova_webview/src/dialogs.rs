//! File dialogs a backend shows for the page from the WebView's own process (`nova.dialog.*`
//! on Linux, where the plugin's process links no toolkit and the helper shows GTK's).

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use serde::{Deserialize, Serialize};

/// What the page asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDialogRequest {
    /// The dialog's title; `None` for the toolkit's default.
    pub title: Option<String>,
    /// File type filters; empty shows every file.
    pub filters: Vec<FileDialogFilter>,
    /// Several files (or folders) may be picked.
    pub multiple: bool,
    /// Pick folders instead of files.
    pub directory: bool,
    /// A save dialog (one file); otherwise an open dialog.
    pub save: bool,
    /// Save dialogs: the suggested file name.
    pub file_name: Option<String>,
    /// The folder the dialog opens in; `None` for the toolkit's default.
    pub start_dir: Option<String>,
}

/// One entry in a dialog's file type list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDialogFilter {
    /// What the user sees (`Audio files`).
    pub name: String,
    /// Without dots: `["wav", "aif"]`.
    pub extensions: Vec<String>,
}

/// Shows file dialogs on the page's behalf. `[main-thread]`
pub trait FileDialogs {
    /// Shows a dialog; the returned future resolves to the chosen paths (empty: cancelled).
    fn show(&self, request: FileDialogRequest) -> PendingFileDialog;
}

/// The paths a dialog returns: empty when the user cancelled, or when the dialog's process
/// went away first. A future for the main thread (not `Send`).
#[derive(Debug)]
pub struct PendingFileDialog {
    state: Rc<RefCell<DialogState>>,
}

/// Settles a [`PendingFileDialog`]. Dropping it unanswered settles it as cancelled.
#[derive(Debug)]
pub struct DialogAnswer {
    state: Rc<RefCell<DialogState>>,
}

#[derive(Debug, Default)]
struct DialogState {
    paths: Option<Vec<String>>,
    waker: Option<Waker>,
}

impl PendingFileDialog {
    /// A dialog to settle later through the [`DialogAnswer`].
    pub fn new() -> (Self, DialogAnswer) {
        let state = Rc::new(RefCell::new(DialogState::default()));
        (
            Self {
                state: state.clone(),
            },
            DialogAnswer { state },
        )
    }

    /// A dialog that is already cancelled (nothing can show it).
    pub fn cancelled() -> Self {
        let (pending, answer) = Self::new();
        answer.answer(Vec::new());
        pending
    }
}

impl DialogAnswer {
    /// Settles the dialog with `paths` (empty: cancelled), waking whoever awaits it.
    pub fn answer(self, paths: Vec<String>) {
        settle(&self.state, paths);
    }
}

impl Drop for DialogAnswer {
    fn drop(&mut self) {
        if self.state.borrow().paths.is_none() {
            settle(&self.state, Vec::new());
        }
    }
}

fn settle(state: &RefCell<DialogState>, paths: Vec<String>) {
    let waker = {
        let mut state = state.borrow_mut();
        state.paths = Some(paths);
        state.waker.take()
    };
    if let Some(waker) = waker {
        waker.wake();
    }
}

impl Future for PendingFileDialog {
    type Output = Vec<String>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut state = self.state.borrow_mut();
        match state.paths.take() {
            Some(paths) => Poll::Ready(paths),
            None => {
                state.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::pin;

    fn poll(dialog: &mut PendingFileDialog) -> Poll<Vec<String>> {
        pin!(dialog).poll(&mut Context::from_waker(Waker::noop()))
    }

    #[test]
    fn a_dialog_resolves_to_its_answer() {
        let (mut pending, answer) = PendingFileDialog::new();
        assert!(poll(&mut pending).is_pending());
        answer.answer(vec!["/home/user/kick.wav".into()]);
        assert_eq!(
            poll(&mut pending),
            Poll::Ready(vec!["/home/user/kick.wav".into()])
        );
    }

    #[test]
    fn an_unanswered_dialog_is_cancelled() {
        let (mut pending, answer) = PendingFileDialog::new();
        drop(answer);
        assert_eq!(poll(&mut pending), Poll::Ready(Vec::new()));
        assert_eq!(
            poll(&mut PendingFileDialog::cancelled()),
            Poll::Ready(Vec::new())
        );
    }
}
