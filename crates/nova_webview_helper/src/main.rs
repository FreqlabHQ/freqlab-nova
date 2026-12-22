//! `nova-webview-helper`: the process a Nova plugin's WebView editor runs in on Linux.
//!
//! The plugin starts it (`nova_gui_host::helper`) with its end of a socket on descriptor 3
//! and sends one `nova_webview::remote::protocol::ToHelper::Open`: which
//! X11 window to embed in (or a floating window), the page, its scripts and policies. The
//! helper builds a WebKitGTK WebView in a GtkPlug (XEmbed) inside that window, runs GTK's
//! main loop, and relays the page's messages to the plugin until the socket closes. The
//! plugin links no GTK or WebKit, so a host without them (or with GTK 2) still loads it,
//! and a WebKit crash ends this process, not the host.

#![allow(
    clippy::print_stderr,
    reason = "a program: before the plugin's socket is up, standard error is its only voice"
)]

#[cfg(target_os = "linux")]
mod dialogs;
#[cfg(target_os = "linux")]
mod editor;
#[cfg(target_os = "linux")]
mod keyboard;
#[cfg(target_os = "linux")]
mod link;
#[cfg(target_os = "linux")]
mod x11;

#[cfg(target_os = "linux")]
fn main() {
    std::process::exit(linux::run());
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!(
        "nova-webview-helper runs on Linux only: elsewhere the editor's WebView is in the plugin"
    );
    std::process::exit(2);
}

#[cfg(target_os = "linux")]
mod linux {
    use nova_webview::remote::protocol::{PROTOCOL_ARG, PROTOCOL_VERSION, ToHelper, exit};

    use crate::{editor, link};

    /// Runs the editor until the plugin closes it; the exit code.
    pub(super) fn run() -> i32 {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.first().map(String::as_str) != Some(PROTOCOL_ARG)
            || args.get(1) != Some(&PROTOCOL_VERSION.to_string())
        {
            eprintln!(
                "nova-webview-helper: expected `{PROTOCOL_ARG} {PROTOCOL_VERSION}`, got {args:?}"
            );
            return exit::PROTOCOL_MISMATCH;
        }
        let Some(mut inbound) = link::connect() else {
            eprintln!("nova-webview-helper: no plugin socket");
            return exit::BAD_OPEN;
        };
        link::install_logger();
        let (open, archive) = match inbound.open() {
            Ok(ToHelper::Open(open)) => (open, inbound.archive()),
            Ok(other) => {
                log::error!("the first message wasn't Open: {other:?}");
                return exit::BAD_OPEN;
            }
            Err(error) => {
                log::error!("no Open message: {error}");
                return exit::BAD_OPEN;
            }
        };
        if let Err(error) = gtk::init() {
            log::error!("GTK couldn't open the display: {error}");
            return exit::NO_DISPLAY;
        }
        if let Err(error) = editor::open(*open, archive) {
            log::error!("the editor couldn't be built: {error}");
            return exit::BAD_OPEN;
        }
        if let Err(error) = inbound.start() {
            log::error!("no thread for the plugin's messages: {error}");
            return exit::BAD_OPEN;
        }
        gtk::main();
        0
    }
}
