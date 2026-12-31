//! `nova.revealPath`: shows a path in the system's file manager, for the paths a page may
//! know of: ones the user chose in a dialog, and the plugin's own folders.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use serde_json::json;
use wxp::WxpCommandHandler;

use super::EditorSession;

pub(super) fn register(handler: &Rc<WxpCommandHandler>, session: &Rc<EditorSession>) {
    let session = session.clone();
    handler.register_sync("nova.revealPath", move |ctx| {
        let path = ctx.arg::<String>("path").map_err(|e| e.to_string())?;
        let path = Path::new(&path);
        // One answer for a path that isn't there and one the page may not show, so the
        // page can't learn which files exist.
        let refused = || format!("can't show {}", path.display());
        // The resolved path is the one checked and the one shown.
        let Some(resolved) = session.revealable(path) else {
            return Err(refused());
        };
        crate::paths::reveal(&resolved).map_err(|error| {
            log::warn!("nova.revealPath: {error}");
            refused()
        })?;
        Ok::<_, String>(json!({ "ok": true }))
    });
}

impl EditorSession {
    /// `path` resolved, if the page may show it (or drag it out): one the user chose in a
    /// dialog, or dropped on the editor, or a preset
    /// in the user preset folder (`may_use`), or inside the plugin's own folders (its data,
    /// its user presets, the log folder). Only an absolute, local path is looked at.
    pub(in crate::editor) fn revealable(&self, path: &Path) -> Option<PathBuf> {
        if !crate::paths::is_local_absolute(path) {
            return None;
        }
        let chosen = self.may_use(path);
        let resolved = path.canonicalize().ok()?;
        if chosen {
            return Some(resolved);
        }
        let info = self.shared.info;
        [
            crate::paths::plugin_data(info),
            crate::paths::user_presets(info),
            crate::paths::log_dir(),
        ]
        .into_iter()
        .flatten()
        .filter_map(|folder| folder.canonicalize().ok())
        .any(|folder| resolved.starts_with(folder))
        .then_some(resolved)
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use std::sync::Arc;

    use crate::editor::signals::SignalBridge;

    use super::EditorSession;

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

    #[test]
    fn the_page_may_show_what_the_user_chose_and_the_plugins_own_folders_only() {
        let shared = crate::shared::Shared::bare(
            &crate::offline::tests::INFO,
            Arc::new(NoHost),
            Arc::new(NoHost),
            Arc::new(NoHost),
        );
        let signals = Rc::new(
            SignalBridge::new(
                shared.sources.clone(),
                crate::editor::signal_specs(crate::offline::tests::INFO.signals, &shared.sources),
            )
            .unwrap(),
        );
        let session = EditorSession::new(shared, signals);
        let chosen = std::env::temp_dir().join("nova-reveal-chosen.wav");
        std::fs::write(&chosen, b"").unwrap();
        assert!(session.revealable(&chosen).is_none());
        session.remember_chosen(&chosen.to_string_lossy());
        assert_eq!(
            session.revealable(&chosen),
            Some(chosen.canonicalize().unwrap()),
            "one the user chose in a dialog, resolved"
        );
        let elsewhere = std::env::temp_dir();
        assert!(
            session.revealable(&elsewhere).is_none(),
            "a folder that isn't the plugin's"
        );
        assert!(
            session
                .revealable(std::path::Path::new("relative"))
                .is_none()
        );
        if let Some(logs) = crate::paths::log_dir().filter(|logs| logs.is_dir()) {
            assert!(session.revealable(&logs).is_some(), "the log folder");
        }
        let _ = std::fs::remove_file(&chosen);
    }
}
