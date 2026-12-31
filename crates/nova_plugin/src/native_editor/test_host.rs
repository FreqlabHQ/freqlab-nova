//! [`EditorTestHost`]: an [`EditorContext`] without a host or a window, for unit tests of a
//! native editor's logic.

use std::borrow::Cow;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nova_plugin_api::{HostLifecycle, HostParams, HostState};

use super::c_abi::NovaEditorHost;
use super::c_abi::host::HostHandle;
use super::{EditorContext, LogicalSize, WindowHost};
use crate::PluginInfo;
use crate::shared::{HostHandles, PluginConstants, Shared};

/// A plugin's editor side with no host or window behind it, for unit tests of a native
/// editor's logic (its panel): the parameters at their defaults, a processor the test stops
/// and restarts, and a count of the restarts the editor asked for. The DSP's own hooks
/// don't run: `custom_text` parameters show Nova's text, not `Dsp::format_param`'s.
///
/// ```ignore
/// let host = EditorTestHost::new(&nova_generated::PLUGIN);
/// let panel = Panel::new(host.context());
/// host.stop_processor(Some("index out of bounds"));
/// assert!(panel.idle());
/// panel.press(reload_x, reload_y);
/// assert_eq!(host.restarts_requested(), 1);
/// ```
pub struct EditorTestHost {
    shared: Arc<Shared>,
    host: Arc<TestHost>,
}

impl EditorTestHost {
    /// The editor side of the plugin `info` describes (`&nova_generated::PLUGIN`).
    pub fn new(info: &'static PluginInfo) -> Self {
        let host = Arc::new(TestHost::default());
        let handles = HostHandles {
            params: host.clone(),
            state: host.clone(),
            lifecycle: host.clone(),
            gui: None,
            audio_ports: None,
            note_ports: None,
            fault: Arc::default(),
        };
        let shared = Shared::new(info, handles, PluginConstants::inert());
        Self { shared, host }
    }

    /// A context as [`Editor::open`](super::Editor::open) gets one. Its size requests are
    /// refused, and its parameter menus go nowhere.
    pub fn context(&self) -> EditorContext {
        EditorContext::new(self.shared.clone(), Rc::new(NoWindow))
    }

    /// Runs `f` with the `nova_editor_host` a C or C++ editor gets, over a new
    /// [`context`](Self::context). The table lives until `f` returns.
    pub fn with_c_host<R>(&self, f: impl FnOnce(*const NovaEditorHost) -> R) -> R {
        let handle = HostHandle::new(self.context());
        f(handle.as_ptr())
    }

    /// The processor panics: the backend outputs silence and the editor sees the fault,
    /// with `message` as the panic's text (debug builds only, as in a plugin).
    pub fn stop_processor(&self, message: Option<&'static str>) {
        self.shared.host.fault.trip(message.map(Cow::Borrowed));
    }

    /// The restart the editor asked for has run: a new processor, and no fault.
    pub fn restart_processor(&self) {
        self.shared.host.fault.clear();
    }

    /// How many restarts the editor asked the host for.
    pub fn restarts_requested(&self) -> usize {
        self.host.restarts.load(Ordering::Acquire)
    }
}

impl std::fmt::Debug for EditorTestHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EditorTestHost")
            .field("plugin", &self.shared.info.id)
            .field("faulted", &self.shared.host.fault.is_tripped())
            .field("restarts_requested", &self.restarts_requested())
            .finish()
    }
}

/// The host's side: counts restarts and ignores everything else.
#[derive(Default)]
struct TestHost {
    restarts: AtomicUsize,
}

impl HostParams for TestHost {
    fn request_flush(&self) {}
}

impl HostState for TestHost {
    fn mark_dirty(&self) {}
}

impl HostLifecycle for TestHost {
    fn request_restart(&self) {
        self.restarts.fetch_add(1, Ordering::AcqRel);
    }
    fn request_process(&self) {}
    fn request_callback(&self) {}
}

/// No window: the editor keeps the size it was opened at.
struct NoWindow;

impl WindowHost for NoWindow {
    fn request_resize(&self, _size: LogicalSize<f64>) -> Option<LogicalSize<f64>> {
        None
    }

    fn host_units_per_logical_pixel(&self) -> f64 {
        1.0
    }
}
