//! Files dragged between the editor and other apps. `nova.fileDrop.accept` turns drops on (with
//! the file extensions the page takes) or off, and each drop's paths are pushed to the page
//! as `{ type: "fileDrop", paths }`, for its own `drop` event; dropped files count as files the
//! user chose, as in a dialog. `nova.dragFiles` drags files out to other apps.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use nova_webview_editor::WebViewSession;
use serde_json::json;
use wxp::WxpCommandHandler;

use super::commands::{EditorSession, optional_arg};

/// The extensions the page takes (lowercase, no dot; empty: any file), or `None` while
/// drops are off.
#[derive(Default)]
pub(super) struct FileDrops(RefCell<Option<Vec<String>>>);

impl FileDrops {
    /// The dropped `paths` the page takes, told to it and remembered as chosen; nothing
    /// while drops are off.
    pub(super) fn dropped(&self, session: &EditorSession, paths: Vec<PathBuf>) {
        let Some(taken) = self.taken(&paths) else {
            return;
        };
        let taken: Vec<String> = taken
            .into_iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        for path in &taken {
            session.remember_chosen(path);
        }
        // Empty too: the page's own drop event then knows nothing came of it.
        if let Some(channel) = session.params_channel.borrow().as_ref() {
            let _ = channel.send(json!({ "type": "fileDrop", "paths": taken }));
        }
    }

    /// The files among `paths` the page takes, or `None` while drops are off.
    fn taken(&self, paths: &[PathBuf]) -> Option<Vec<PathBuf>> {
        let accept = self.0.borrow();
        let extensions = accept.as_ref()?;
        let takes = |path: &Path| {
            path.is_file()
                && (extensions.is_empty()
                    || path.extension().is_some_and(|extension| {
                        let extension = extension.to_string_lossy().to_lowercase();
                        extensions.contains(&extension)
                    }))
        };
        Some(paths.iter().filter(|path| takes(path)).cloned().collect())
    }
}

pub(super) fn register(
    handler: &Rc<WxpCommandHandler>,
    session: &Rc<EditorSession>,
    drops: &Rc<FileDrops>,
    webview: Weak<RefCell<WebViewSession>>,
) {
    {
        let session = session.clone();
        let webview = webview.clone();
        handler.register_sync("nova.dragFiles", move |ctx| {
            let paths = ctx.arg::<Vec<String>>("paths").map_err(|e| e.to_string())?;
            // Only paths the page may show: ones the user chose or dropped, or the plugin's
            // own (a sample it rendered into its data folder).
            let paths: Vec<PathBuf> = paths
                .iter()
                .map(|path| {
                    session
                        .revealable(Path::new(path))
                        .ok_or_else(|| format!("can't drag {path}"))
                })
                .collect::<Result<_, _>>()?;
            let webview = webview.upgrade().ok_or("the editor is closed")?;
            let started = webview.borrow().start_file_drag(&paths);
            started.map_err(|error| error.to_string())?;
            Ok::<_, String>(json!({ "ok": true }))
        });
    }
    let drops = drops.clone();
    handler.register_sync("nova.fileDrop.accept", move |ctx| {
        let extensions = optional_arg::<Vec<String>>(&ctx, "extensions")?;
        let on = extensions.is_some();
        *drops.0.borrow_mut() = extensions.map(|extensions| {
            extensions
                .into_iter()
                .map(|extension| extension.trim_start_matches('.').to_lowercase())
                .collect()
        });
        if let Some(webview) = webview.upgrade() {
            webview
                .borrow_mut()
                .set_file_drops(on)
                .map_err(|error| error.to_string())?;
        }
        Ok::<_, String>(json!({ "ok": true }))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_files_with_a_taken_extension_are_taken_and_none_while_drops_are_off() {
        let folder = std::env::temp_dir().join(format!("nova-drops-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let kick = folder.join("Kick.WAV");
        let notes = folder.join("notes.txt");
        std::fs::write(&kick, b"").unwrap();
        std::fs::write(&notes, b"").unwrap();
        let drops = FileDrops::default();
        let paths = vec![kick.clone(), notes.clone(), folder.clone()];
        assert_eq!(drops.taken(&paths), None, "off");
        *drops.0.borrow_mut() = Some(vec!["wav".into()]);
        assert_eq!(
            drops.taken(&paths),
            Some(vec![kick.clone()]),
            "any case; no folders"
        );
        *drops.0.borrow_mut() = Some(Vec::new());
        assert_eq!(drops.taken(&paths), Some(vec![kick, notes]), "any file");
        let _ = std::fs::remove_dir_all(&folder);
    }
}
