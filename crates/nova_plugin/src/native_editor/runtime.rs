//! The native editor inside `nova_gui_host`'s controller: the factory that opens the
//! plugin's [`Editor`] once the host has given a parent, and the runtime that forwards the
//! host's sizes and visibility to its [`EditorWindow`] and drives its idle timer, which also
//! makes the calls the editor's handles queued for the GUI thread.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use nova_gui_host::{
    DpiConverter, GuiFactory, GuiResizeHandle, GuiRuntime, GuiRuntimeRequest, GuiWindow,
};
use nova_plugin_api::{
    GuiSize, HostGui, PluginError, PluginGuiExtension, PluginInstanceContext, PluginResult,
};
use novonotes_run_loop::RunLoopLocal;
use run_loop_timer::Timer;

use super::{Editor, EditorContext, EditorWindow, LogicalSize, WindowHost};
use crate::shared::Shared;

/// How often an open, visible editor's [`EditorWindow::idle`] runs (the web editor's
/// parameter push rate).
const IDLE_INTERVAL: Duration = Duration::from_millis(33);

pub(crate) fn create_controller(
    shared: Arc<Shared>,
    context: &PluginInstanceContext,
    editor: Box<dyn Editor>,
) -> Arc<dyn PluginGuiExtension> {
    let resize = crate::gui::resize_handle(&shared);
    crate::gui::controller(
        NativeFactory {
            editor: Arc::from(editor),
            shared,
            resize: resize.clone(),
            host_gui: context.host_gui.clone(),
        },
        resize,
        context,
    )
}

struct NativeFactory {
    editor: Arc<dyn Editor>,
    shared: Arc<Shared>,
    resize: GuiResizeHandle,
    host_gui: Arc<dyn HostGui>,
}

impl GuiFactory for NativeFactory {
    fn create_gui_runtime(
        &self,
        run_loop: &RunLoopLocal,
        request: GuiRuntimeRequest,
    ) -> PluginResult<Box<dyn GuiRuntime>> {
        let GuiWindow::Embedded(parent) = request.window else {
            return Err(PluginError::Message(
                "native editors embed in the host's window; floating ones are not supported".into(),
            ));
        };
        let dpi = DpiConverter::with_host_size_unit(request.scale, self.resize.host_size_unit());
        let slot = Rc::new(WindowSlot::default());
        let host = Rc::new(Host {
            resize: self.resize.clone(),
            host_gui: self.host_gui.clone(),
            slot: Rc::downgrade(&slot),
        });
        let context = EditorContext::new(self.shared.clone(), host);
        let window = self
            .editor
            .open(
                parent,
                dpi.gui_size_to_logical(request.size),
                dpi.scale(),
                context.clone(),
            )
            .map_err(|error| {
                log::error!(
                    "{}: the native editor didn't open: {error}",
                    self.shared.info.name
                );
                PluginError::Message(format!("the editor didn't open: {error}").into())
            })?;
        *slot.window.borrow_mut() = Some(window);
        let idle = Timer::new(IDLE_INTERVAL, {
            let slot = slot.clone();
            let context = context.clone();
            move || {
                slot.idle();
                context.run_gui_requests();
            }
        });
        idle.start(run_loop);
        Ok(Box::new(NativeRuntime {
            slot,
            context,
            idle,
            dpi,
            size: request.size,
        }))
    }
}

/// The open window, shared between the runtime (host calls), the idle timer and the
/// context (resizes the host accepts without calling back).
#[derive(Default)]
struct WindowSlot {
    window: RefCell<Option<Box<dyn EditorWindow>>>,
    /// A size that arrived while the window was busy (the host resizing it from inside the
    /// window's own resize request), delivered as soon as it returns.
    pending: Cell<Option<(LogicalSize<f64>, f64)>>,
}

impl WindowSlot {
    fn resized(&self, size: LogicalSize<f64>, scale: f64) {
        match self.window.try_borrow_mut() {
            Ok(mut window) => {
                if let Some(window) = window.as_mut() {
                    window.resized(size, scale);
                }
            }
            Err(_) => self.pending.set(Some((size, scale))),
        }
    }

    fn with_window(&self, f: impl FnOnce(&mut dyn EditorWindow)) {
        let Ok(mut window) = self.window.try_borrow_mut() else {
            return;
        };
        if let Some(window) = window.as_mut() {
            f(window.as_mut());
            if let Some((size, scale)) = self.pending.take() {
                window.resized(size, scale);
            }
        }
    }

    fn idle(&self) {
        self.with_window(|window| window.idle());
    }
}

struct Host {
    resize: GuiResizeHandle,
    host_gui: Arc<dyn HostGui>,
    slot: Weak<WindowSlot>,
}

impl WindowHost for Host {
    fn request_resize(&self, size: LogicalSize<f64>) -> Option<LogicalSize<f64>> {
        let scale = self.scale();
        self.resize
            .request_resize(size, self.host_gui.as_ref(), |accepted| {
                // The host took the size without resizing the editor itself.
                if let Some(slot) = self.slot.upgrade() {
                    slot.resized(accepted, scale);
                }
                Ok(())
            })
            .inspect_err(|error| log::debug!("native editor: resize refused: {error}"))
            .ok()
    }

    fn host_units_per_logical_pixel(&self) -> f64 {
        crate::gui::host_units_per_logical_pixel(&self.resize, self.scale())
    }
}

impl Host {
    /// Physical pixels per logical pixel, as the host reports them.
    fn scale(&self) -> f64 {
        self.resize.dpi_converter().scale()
    }
}

struct NativeRuntime {
    slot: Rc<WindowSlot>,
    /// The context the editor was opened with, for what its handles queue.
    context: EditorContext,
    idle: Timer,
    dpi: DpiConverter,
    /// The size the host last set, in its own units.
    size: GuiSize,
}

impl NativeRuntime {
    fn deliver_size(&self) {
        self.slot
            .resized(self.dpi.gui_size_to_logical(self.size), self.dpi.scale());
    }
}

impl GuiRuntime for NativeRuntime {
    fn set_scale(&mut self, scale: f64) -> PluginResult<()> {
        if scale != self.dpi.scale() {
            self.dpi.set_scale(scale);
            self.deliver_size();
        }
        Ok(())
    }

    fn set_size(&mut self, size: GuiSize) -> PluginResult<()> {
        self.size = size;
        self.deliver_size();
        Ok(())
    }

    fn show(&mut self, run_loop: &RunLoopLocal) -> PluginResult<()> {
        self.context.set_visible(true);
        self.slot.with_window(|window| window.shown());
        self.idle.start(run_loop);
        Ok(())
    }

    fn hide(&mut self) -> PluginResult<()> {
        self.idle.stop();
        self.context.set_visible(false);
        self.slot.with_window(|window| window.hidden());
        Ok(())
    }
}

impl Drop for NativeRuntime {
    fn drop(&mut self) {
        self.idle.stop();
        // Closes the editor's view, on the GUI thread, before the parent goes away.
        drop(self.slot.window.borrow_mut().take());
    }
}
