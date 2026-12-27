//! Why the WebView editor shows a native notice instead of its page, and what the notice
//! says. The notice itself is [`nova_gui_host::notice`].

use nova_webview::{AUDIO_UNAFFECTED, WEBKITGTK_PACKAGES, WEBVIEW2_DOWNLOAD};

pub(crate) use nova_gui_host::notice::{NativeNotices, Notice, NoticeFactory};

/// Why the editor shows a notice instead of its page, and the text for it. Every text says
/// what happened, what to do, and that the audio is unaffected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EditorProblem {
    /// The WebView couldn't be created (WebView2, or the Linux editor helper).
    CreationFailed { detail: String },
    /// The WebView wasn't created after [`crate::session::CREATION_TIMEOUT`] (WebView2, or
    /// the Linux editor helper).
    CreationTimedOut,
    /// The browser process (WebView2), the editor helper (Linux) or the page's content
    /// process kept dying.
    KeepsStopping,
    /// macOS: the WebContent process ended before the page ever loaded, every time: what a
    /// sandboxed host without the network client entitlement does to WebKit.
    ContentProcessCantStart { host: String },
}

/// What to try when the WebView itself fails: repair WebView2 on Windows, reinstall
/// WebKitGTK on Linux. macOS's WebKit is part of the system, with nothing to repair, so
/// the steps there are the ones that clear a host's or a bundle's bad state.
fn repair_steps() -> String {
    if cfg!(target_os = "linux") {
        format!(
            "Reinstall WebKitGTK 4.1 with your distribution's package manager ({WEBKITGTK_PACKAGES})."
        )
    } else if cfg!(target_os = "macos") {
        "Restart the host. If the editor still doesn't start, reinstall the plug-in.".to_owned()
    } else {
        format!(
            "Repair the Microsoft Edge WebView2 Runtime: Settings > Apps > Installed apps > Microsoft Edge WebView2 Runtime > Modify > Repair (or reinstall it from {WEBVIEW2_DOWNLOAD}; use the Evergreen Standalone Installer on a computer without internet access)."
        )
    }
}

impl EditorProblem {
    pub(crate) fn message(&self, product: &str) -> String {
        let repair_steps = repair_steps();
        match self {
            Self::CreationFailed { detail } => format!(
                "{product} couldn't start its editor ({detail}).\n\n{repair_steps} Then click Reload Editor.\n\n{AUDIO_UNAFFECTED}"
            ),
            Self::CreationTimedOut => format!(
                "{product}'s editor didn't start within {} seconds.\n\n{} {repair_steps} Then click Reload Editor.\n\n{AUDIO_UNAFFECTED}",
                crate::session::CREATION_TIMEOUT.as_secs(),
                if cfg!(target_os = "linux") {
                    "The editor's helper process may be blocked, or WebKitGTK damaged."
                } else if cfg!(target_os = "macos") {
                    "The host may be busy, or blocking the editor."
                } else {
                    "The Microsoft Edge WebView2 Runtime may be blocked by a security tool or by a policy on this computer, or damaged."
                }
            ),
            Self::KeepsStopping => format!(
                "{product}'s editor stopped several times in a row, so it's paused here.\n\nClick Reload Editor to start it again. If this keeps happening, restart the host and update its graphics drivers{}.\n\n{AUDIO_UNAFFECTED}",
                if cfg!(windows) {
                    ", or repair the Microsoft Edge WebView2 Runtime (Settings > Apps > Installed apps > Microsoft Edge WebView2 Runtime > Modify > Repair)"
                } else {
                    ""
                }
            ),
            Self::ContentProcessCantStart { host } => format!(
                "{product}'s editor can't start inside {host}.\n\nmacOS stopped the web content process that draws it before the editor could load. Hosts that run plug-ins in an App Sandbox block it unless they allow outgoing network connections (com.apple.security.network.client), even for an editor that never goes online. Check for an update of {host}, or open {product} in another host.\n\n{AUDIO_UNAFFECTED}"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_message_says_what_to_do_and_that_audio_is_fine() {
        let problems = [
            EditorProblem::CreationFailed {
                detail: "WebView2 controller creation failed: 0x80004005".into(),
            },
            EditorProblem::CreationTimedOut,
            EditorProblem::KeepsStopping,
            EditorProblem::ContentProcessCantStart {
                host: "GarageBand".into(),
            },
        ];
        for problem in problems {
            let message = problem.message("Nova Gain");
            assert!(message.starts_with("Nova Gain"), "{message}");
            assert!(message.contains(AUDIO_UNAFFECTED), "{message}");
        }
        let failed = EditorProblem::CreationFailed {
            detail: "0x80004005".into(),
        }
        .message("Nova Gain");
        let timed_out = EditorProblem::CreationTimedOut.message("Nova Gain");
        assert!(failed.contains("(0x80004005)"));
        assert!(timed_out.contains("within 10 seconds"));
        if cfg!(target_os = "linux") {
            assert!(failed.contains("libwebkit2gtk-4.1-0") && timed_out.contains("helper"));
        } else if cfg!(target_os = "macos") {
            // No runtime to repair: nothing may send a Mac user after WebView2.
            assert!(
                failed.contains("Restart the host") && failed.contains("reinstall the plug-in")
            );
            for message in [&failed, &timed_out] {
                assert!(!message.contains("WebView2") && !message.contains("WebKitGTK"));
            }
        } else {
            assert!(failed.contains("Modify > Repair") && timed_out.contains("policy"));
        }
        let sandboxed = EditorProblem::ContentProcessCantStart {
            host: "GarageBand".into(),
        }
        .message("Nova Gain");
        assert!(sandboxed.contains("inside GarageBand"));
        assert!(sandboxed.contains("com.apple.security.network.client"));
    }
}
