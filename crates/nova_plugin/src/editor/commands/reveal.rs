//! `nova.revealPath`: shows a path in the system's file manager, for the paths a page may
//! know of: ones the user chose in a dialog, and the plugin's own folders.

use std::path::Path;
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
        if !session.may_reveal(path) {
            return Err(refused());
        }
        crate::paths::reveal(path).map_err(|error| {
            log::warn!("nova.revealPath: {error}");
            refused()
        })?;
        Ok::<_, String>(json!({ "ok": true }))
    });
}

impl EditorSession {
    /// Whether the page may show `path`: one the user chose in a dialog or a preset in the
    /// user preset folder (`may_use`), or inside the plugin's own folders (its data, its
    /// user presets, the log folder).
    fn may_reveal(&self, path: &Path) -> bool {
        if self.may_use(path) {
            return true;
        }
        let Ok(path) = path.canonicalize() else {
            return false;
        };
        let info = self.shared.info;
        [
            crate::paths::plugin_data(info),
            crate::paths::user_presets(info),
            crate::paths::log_dir(),
        ]
        .into_iter()
        .flatten()
        .filter_map(|folder| folder.canonicalize().ok())
        .any(|folder| path.starts_with(folder))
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
        assert!(!session.may_reveal(&chosen));
        session.remember_chosen(&chosen.to_string_lossy());
        assert!(
            session.may_reveal(&chosen),
            "one the user chose in a dialog"
        );
        let elsewhere = std::env::temp_dir();
        assert!(
            !session.may_reveal(&elsewhere),
            "a folder that isn't the plugin's"
        );
        if let Some(logs) = crate::paths::log_dir().filter(|logs| logs.is_dir()) {
            assert!(session.may_reveal(&logs), "the log folder");
        }
    }
}
