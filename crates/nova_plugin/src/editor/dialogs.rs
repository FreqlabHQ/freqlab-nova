//! Native file dialogs and opening links for the editor (`nova.dialog.*`, `nova.openUrl`).
//! The page gets paths back; the DSP side loads them (`Dsp::prepare_data` on the worker),
//! so a chosen file is part of the plugin data and recalls with the session.
//!
//! macOS and Windows show the dialogs from the plugin (rfd), modal on the main thread. On
//! Linux the plugin links no toolkit: the editor helper shows GTK's and the command waits
//! for its answer without blocking the host.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use nova_webview_editor::WebViewSession;
use serde::Deserialize;
use serde_json::json;
use wxp::WxpCommandHandler;

use super::commands::{EditorSession, optional_arg};

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct DialogOptions {
    pub(crate) title: Option<String>,
    /// `[{ name: "Audio", extensions: ["wav", "aif"] }]`
    pub(crate) filters: Vec<DialogFilter>,
    pub(crate) multiple: bool,
    /// Pick a folder instead of files.
    pub(crate) directory: bool,
    /// Save dialog: the suggested file name.
    pub(crate) file_name: Option<String>,
    pub(crate) start_dir: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct DialogFilter {
    pub(crate) name: String,
    pub(crate) extensions: Vec<String>,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn dialog(options: &DialogOptions) -> rfd::FileDialog {
    let mut dialog = rfd::FileDialog::new();
    if let Some(title) = &options.title {
        dialog = dialog.set_title(title);
    }
    for filter in &options.filters {
        dialog = dialog.add_filter(&filter.name, &filter.extensions);
    }
    if let Some(dir) = &options.start_dir {
        dialog = dialog.set_directory(dir);
    }
    if let Some(name) = &options.file_name {
        dialog = dialog.set_file_name(name);
    }
    dialog
}

/// Registers `nova.dialog.open` and `nova.dialog.save`. Paths the user picks are
/// remembered in `session`: preset commands write only to those.
pub(crate) fn register(
    handler: &WxpCommandHandler,
    session: &Rc<EditorSession>,
    webview: Weak<RefCell<WebViewSession>>,
) {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let _ = webview;
        {
            let session = session.clone();
            handler.register_sync("nova.dialog.open", move |ctx| {
                let options = optional_arg::<DialogOptions>(&ctx, "options")?.unwrap_or_default();
                let paths = open(&options);
                for path in &paths {
                    session.remember_chosen(path);
                }
                Ok::<_, String>(json!({ "paths": paths }))
            });
        }
        let session = session.clone();
        handler.register_sync("nova.dialog.save", move |ctx| {
            let options = optional_arg::<DialogOptions>(&ctx, "options")?.unwrap_or_default();
            let path = save(&options);
            if let Some(path) = &path {
                session.remember_chosen(path);
            }
            Ok::<_, String>(json!({ "path": path }))
        });
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    for (command, save) in [("nova.dialog.open", false), ("nova.dialog.save", true)] {
        let session = session.clone();
        let webview = webview.clone();
        handler.register_async(command, move |ctx| {
            let options = optional_arg::<DialogOptions>(&ctx, "options");
            // The WebView's process (the helper) shows it; none when the editor has none.
            let dialogs = webview
                .upgrade()
                .and_then(|webview| webview.borrow().file_dialogs());
            let session = session.clone();
            async move {
                let request = options?.unwrap_or_default().into_request(save);
                let paths = match dialogs {
                    Some(dialogs) => dialogs.show(request).await,
                    None => Vec::new(),
                };
                for path in &paths {
                    session.remember_chosen(path);
                }
                Ok::<_, String>(if save {
                    json!({ "path": paths.into_iter().next() })
                } else {
                    json!({ "paths": paths })
                })
            }
        });
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
impl DialogOptions {
    fn into_request(self, save: bool) -> nova_webview_editor::nova_webview::FileDialogRequest {
        use nova_webview_editor::nova_webview::{FileDialogFilter, FileDialogRequest};
        FileDialogRequest {
            title: self.title,
            filters: self
                .filters
                .into_iter()
                .map(|filter| FileDialogFilter {
                    name: filter.name,
                    extensions: filter.extensions,
                })
                .collect(),
            multiple: self.multiple && !save,
            directory: self.directory && !save,
            save,
            file_name: self.file_name,
            start_dir: self.start_dir,
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn path_text(path: std::path::PathBuf) -> String {
    path.to_string_lossy().into_owned()
}

/// `[main-thread]` Shows an open (or folder) dialog; an empty list when cancelled.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn open(options: &DialogOptions) -> Vec<String> {
    let dialog = dialog(options);
    let picked = if options.directory {
        if options.multiple {
            dialog.pick_folders()
        } else {
            dialog.pick_folder().map(|path| vec![path])
        }
    } else if options.multiple {
        dialog.pick_files()
    } else {
        dialog.pick_file().map(|path| vec![path])
    };
    picked
        .unwrap_or_default()
        .into_iter()
        .map(path_text)
        .collect()
}

/// `[main-thread]` Shows a save dialog; `None` when cancelled.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn save(options: &DialogOptions) -> Option<String> {
    dialog(options).save_file().map(path_text)
}

/// Only web and mail links open; anything else (file:, javascript:, custom schemes) is
/// refused so a page can't launch local programs.
pub(crate) fn is_openable(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:"))
        && !url.chars().any(|c| c.is_control())
}

/// `[main-thread]` Opens a link in the default browser or mail app.
pub(crate) fn open_url(url: &str) -> Result<(), String> {
    if !is_openable(url) {
        return Err("only http(s) and mailto links can be opened".to_string());
    }
    #[cfg(target_os = "macos")]
    {
        let mut command = std::process::Command::new("/usr/bin/open");
        command.arg(url);
        run_and_reap(command)
    }
    #[cfg(target_os = "windows")]
    {
        // By full path, so a program of that name beside the host can't run instead. No
        // shell: the URL is a single argument to the protocol handler.
        let system = std::env::var_os("SystemRoot").ok_or("no SystemRoot to find rundll32 in")?;
        let mut command = std::process::Command::new(
            std::path::Path::new(&system)
                .join("System32")
                .join("rundll32.exe"),
        );
        command.args(["url.dll,FileProtocolHandler", url]);
        run_and_reap(command)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    run_detached("xdg-open", url)
}

/// Starts `command` and waits for it on a short-lived thread: a child nobody waits for
/// stays in the host's process table as a zombie until the host quits. For programs that
/// return at once (`open`, `rundll32`): the library can't be unloaded while the thread
/// waits.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn run_and_reap(mut command: std::process::Command) -> Result<(), String> {
    let mut child = command.spawn().map_err(|error| error.to_string())?;
    let live = crate::data::LIVE_THREADS.enter();
    let reaper = std::thread::Builder::new()
        .name("nova-open-url".into())
        .spawn(move || {
            let _live = live;
            let _ = child.wait();
        });
    if let Err(error) = reaper {
        // The link opened; only the wait is missing.
        log::warn!("could not wait for the opened link's process: {error}");
    }
    Ok(())
}

/// Starts `program` with `argument` in the background of a shell that exits at once, and
/// waits for the shell only. `xdg-open` can stay for as long as the browser it started
/// runs (its generic fallback runs the browser in the foreground), so nothing of this
/// library waits for it: once the shell is gone it belongs to init, which reaps it.
#[cfg(any(all(test, unix), not(any(target_os = "macos", target_os = "windows"))))]
fn run_detached(program: &str, argument: &str) -> Result<(), String> {
    // The program and its argument are the script's parameters, never part of its text.
    const SCRIPT: &str = r#"command -v "$1" >/dev/null || exit 127; "$1" "$2" >/dev/null 2>&1 &"#;
    let status = std::process::Command::new("/bin/sh")
        .args(["-c", SCRIPT, "sh", program, argument])
        .status()
        .map_err(|error| error.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{program} isn't installed"))
    }
}

#[cfg(test)]
mod tests {
    use super::is_openable;

    #[cfg(unix)]
    #[test]
    fn a_detached_program_is_not_waited_for_and_a_missing_one_is_an_error() {
        let started = std::time::Instant::now();
        assert_eq!(super::run_detached("sleep", "30"), Ok(()));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(15),
            "returned while the program still runs"
        );
        assert_eq!(
            super::run_detached("nova-no-such-program", "x"),
            Err("nova-no-such-program isn't installed".into())
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_started_program_is_waited_for_and_a_missing_one_is_an_error() {
        assert_eq!(
            super::run_and_reap(std::process::Command::new("true")),
            Ok(())
        );
        assert!(super::run_and_reap(std::process::Command::new("/nonexistent/nova-open")).is_err());
    }

    #[test]
    fn only_web_and_mail_links_open() {
        assert!(is_openable("https://freqlab.example/manual"));
        assert!(is_openable("mailto:support@example.com"));
        for url in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "smb://host/share",
            "https://x\n.com",
            "/Applications/Calculator.app",
        ] {
            assert!(!is_openable(url), "{url}");
        }
    }
}
