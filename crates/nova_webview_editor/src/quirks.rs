//! Host behaviours the WebView editor works around, one entry each in the shape of
//! `nova_gui_host`'s quirks module (which holds the ones every editor shares).

use nova_plugin_api::{HostContext, HostFamily, LoadedFormat};

/// **Logic Pro and GarageBand load Audio Units in a hosting process of Apple's**
/// (`AUHostingServiceXPC_arrow` on Apple silicon, other `AUHostingService…` names
/// elsewhere), so the executable the editor runs in is one the user has never heard of.
/// A message that names the host ("the editor can't start in …") names those apps
/// instead. Returns the apps for such a process's executable name.
///
/// This matches the process name on purpose: the editor's messages have no host context
/// (they must work before any plugin instance reports one), no behaviour depends on the
/// answer, and the hosting process serves several apps, so the instance's own host would
/// be no more exact.
///
/// Source: the process path `nova_host_context`'s tests record for Logic Pro and
/// GarageBand. Remove if the message stops naming the host. Test:
/// `quirks::tests::apples_au_hosting_process_is_named_after_its_apps`.
pub(crate) fn apps_behind_hosting_process(executable_stem: &str) -> Option<&'static str> {
    executable_stem
        .starts_with("AUHostingService")
        .then_some("Logic Pro or GarageBand")
}

/// **Cubase doesn't show the cursor a WebView's page asks for** (VST3 on macOS): the
/// pointer keeps the host's arrow over a control whose CSS says `grab` or `ew-resize`.
/// Where this returns true the page reports the CSS cursor under the pointer and the
/// editor sets the matching `NSCursor` itself: the frontend runtime's cursor bridge
/// (`installNativeCursorBridge`), which calls `apply_native_cursor`
/// ([`crate::register_native_cursor_bridge_commands`]). The page learns the answer from
/// the plugin (`get_frontend_runtime_context`), so the host is named here and nowhere in
/// the frontend.
///
/// Source: inherited, with no Cubase version or cause named; not checked again on a current
/// Cubase. Remove, with the bridge and its command, once Cubase shows a WebView's cursors.
/// Test:
/// `quirks::tests::only_cubase_vst3_on_macos_has_cursors_set_natively`.
pub fn sets_page_cursors_natively(host: &HostContext) -> bool {
    host.system.os == "macos"
        && host.plugin_format == LoadedFormat::Vst3
        && host.host().family == HostFamily::SteinbergCubase
}

/// **Some hosts move the editor's view while the user drags its resize grip**, so the
/// pointer positions the page reads, which are relative to the view, shift under the drag
/// and a size worked out from them drifts or jitters. The editor measures the drag on the
/// desktop instead. `start` and `now` are desktop pointer positions and `start_size` the
/// editor's size when the drag began, all in logical pixels.
///
/// Source: inherited with the resize commands, with no host or version named; not
/// reproduced in a named host since. The desktop pointer is only read on macOS, so
/// elsewhere the page's own size stands. Remove, with `resize_drag` and the drag ID in the
/// resize commands, once a drag sized from the page's coordinates is seen to track in every
/// tested host. Test:
/// `quirks::tests::a_resize_drag_is_sized_from_the_desktop_pointer`.
pub(crate) fn size_from_desktop_drag(
    start_size: (f64, f64),
    start: (f64, f64),
    now: (f64, f64),
) -> (f64, f64) {
    (
        start_size.0 + (now.0 - start.0),
        start_size.1 + (now.1 - start.1),
    )
}

#[cfg(test)]
mod tests {
    use nova_plugin_api::{DetectedHost, SystemContext};

    use super::*;

    fn context(os: &'static str, family: HostFamily, format: LoadedFormat) -> HostContext {
        let host = DetectedHost {
            display_name: "Host".to_string(),
            process_name: "host".to_string(),
            process_path: "/Applications/host".to_string(),
            family,
            version: None,
        };
        let system = SystemContext {
            os,
            ..SystemContext::detect()
        };
        HostContext::new(host, format, system).0
    }

    #[test]
    fn only_cubase_vst3_on_macos_has_cursors_set_natively() {
        use HostFamily::{AbletonLive, SteinbergCubase, SteinbergNuendo};
        use LoadedFormat::{Clap, Vst3};
        for (os, family, format, expected) in [
            ("macos", SteinbergCubase, Vst3, true),
            ("windows", SteinbergCubase, Vst3, false),
            ("macos", SteinbergCubase, Clap, false),
            ("macos", SteinbergNuendo, Vst3, false),
            ("macos", AbletonLive, Vst3, false),
        ] {
            assert_eq!(
                sets_page_cursors_natively(&context(os, family, format)),
                expected,
                "{family:?} as {format:?} on {os}"
            );
        }
    }

    #[test]
    fn a_resize_drag_is_sized_from_the_desktop_pointer() {
        // 40 right and 20 up from where the drag began, wherever the view is by now.
        assert_eq!(
            size_from_desktop_drag((400.0, 300.0), (1000.0, 500.0), (1040.0, 480.0)),
            (440.0, 280.0)
        );
        assert_eq!(
            size_from_desktop_drag((400.0, 300.0), (1000.0, 500.0), (1000.0, 500.0)),
            (400.0, 300.0)
        );
    }

    #[test]
    fn apples_au_hosting_process_is_named_after_its_apps() {
        for process in [
            "AUHostingServiceXPC_arrow",
            "AUHostingServiceXPC",
            "AUHostingService",
        ] {
            assert_eq!(
                apps_behind_hosting_process(process),
                Some("Logic Pro or GarageBand"),
                "{process}"
            );
        }
        for process in ["Live", "Logic Pro X", "REAPER", ""] {
            assert_eq!(apps_behind_hosting_process(process), None, "{process}");
        }
    }
}
