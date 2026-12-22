//! The C++ panel (cpp/panel.cpp) over Nova's test host and its `nova_editor_host`: the
//! fault banner shows while the processor is stopped, and its Reload asks for the restart.

#![cfg(any(target_os = "macos", windows, target_os = "linux"))]

use std::ffi::{CStr, CString, c_char};

use nova::plugin::native_editor::c_abi::NovaEditorHost;
use nova::plugin::testing::EditorTestHost;
use nova_native_gain_cpp::nova_generated::PLUGIN;

/// The C++ `Panel`.
#[repr(C)]
struct Panel {
    _opaque: [u8; 0],
}

#[link(name = "nova_gain_cpp_panel_hooks", kind = "static")]
unsafe extern "C" {
    fn nova_gain_cpp_test_panel_new(host: *const NovaEditorHost) -> *mut Panel;
    fn nova_gain_cpp_test_panel_free(panel: *mut Panel);
    fn nova_gain_cpp_test_panel_idle(panel: *mut Panel) -> bool;
    fn nova_gain_cpp_test_panel_paint(
        panel: *mut Panel,
        width: f64,
        height: f64,
        text: *const c_char,
        rect: *mut [f64; 4],
        found: *mut bool,
    ) -> usize;
    fn nova_gain_cpp_test_stopped() -> *const c_char;
    fn nova_gain_cpp_test_panel_press(panel: *mut Panel, x: f64, y: f64);
    fn nova_gain_cpp_test_panel_drag_to(panel: *mut Panel, y: f64, height: f64) -> bool;
    fn nova_gain_cpp_test_panel_release(panel: *mut Panel);
}

const SIZE: (f64, f64) = (320.0, 220.0);

/// A C++ panel over the host's table, freed when dropped.
struct TestPanel(*mut Panel);

impl TestPanel {
    fn new(host: *const NovaEditorHost) -> Self {
        // SAFETY: the test host's table, alive for the closure that made this panel.
        Self(unsafe { nova_gain_cpp_test_panel_new(host) })
    }

    fn idle(&self) -> bool {
        // SAFETY: a live panel.
        unsafe { nova_gain_cpp_test_panel_idle(self.0) }
    }

    /// How many labels a paint drew, and the rectangle of the one reading `text`.
    fn paint(&self, text: &CStr) -> (usize, Option<[f64; 4]>) {
        let (mut rect, mut found) = ([0.0; 4], false);
        // SAFETY: a live panel, a NUL-terminated text and out-pointers to locals.
        let count = unsafe {
            nova_gain_cpp_test_panel_paint(
                self.0,
                SIZE.0,
                SIZE.1,
                text.as_ptr(),
                &mut rect,
                &mut found,
            )
        };
        (count, found.then_some(rect))
    }

    fn press(&self, x: f64, y: f64) {
        // SAFETY: a live panel.
        unsafe { nova_gain_cpp_test_panel_press(self.0, x, y) }
    }

    fn drag_to(&self, y: f64) -> bool {
        // SAFETY: a live panel.
        unsafe { nova_gain_cpp_test_panel_drag_to(self.0, y, SIZE.1) }
    }

    fn release(&self) {
        // SAFETY: a live panel.
        unsafe { nova_gain_cpp_test_panel_release(self.0) }
    }
}

impl Drop for TestPanel {
    fn drop(&mut self) {
        // SAFETY: made by `new`, freed once.
        unsafe { nova_gain_cpp_test_panel_free(self.0) }
    }
}

#[test]
fn a_stopped_processor_shows_the_banner_until_the_restart() {
    let host = EditorTestHost::new(&PLUGIN);
    host.with_c_host(|table| {
        let panel = TestPanel::new(table);
        // SAFETY: a static NUL-terminated string.
        let stopped = unsafe { CStr::from_ptr(nova_gain_cpp_test_stopped()) };
        assert_eq!(panel.paint(stopped), (0, None));

        host.stop_processor(Some("index out of bounds"));
        assert!(panel.idle(), "the fault redraws");
        assert!(panel.paint(stopped).1.is_some());
        let message = CString::new("index out of bounds").unwrap_or_default();
        assert_eq!(
            panel.paint(&message).1.is_some(),
            cfg!(debug_assertions),
            "the panic's text in debug builds only"
        );

        host.restart_processor();
        assert!(panel.idle());
        assert_eq!(panel.paint(stopped), (0, None));
    });
}

#[test]
fn reload_asks_for_the_restart_and_the_banner_takes_no_drag() {
    let host = EditorTestHost::new(&PLUGIN);
    host.with_c_host(|table| {
        let panel = TestPanel::new(table);
        host.stop_processor(None);
        panel.idle();
        let [x, y, ..] = panel.paint(c"Reload").1.expect("a Reload button");
        panel.press(x + 1.0, y + 1.0);
        panel.release();
        assert_eq!(host.restarts_requested(), 1);

        // Beside the button, still on the banner.
        panel.press(SIZE.0 - 1.0, y + 1.0);
        assert!(!panel.drag_to(0.0), "no gesture");
        panel.release();
        assert_eq!(host.restarts_requested(), 1);
    });
}
