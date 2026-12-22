//! The resize drag measured on the desktop: `quirks::size_from_desktop_drag`.

use std::cell::RefCell;

use wxp::dpi::LogicalSize;

use crate::pointer::global_pointer_position;
use crate::quirks::size_from_desktop_drag;

#[derive(Debug, Clone, Copy)]
struct DragStart {
    drag_id: u64,
    pointer: (f64, f64),
    size: (f64, f64),
}

/// The resize drag in progress, if any: turns the size the page asks for into the one the
/// desktop pointer says, in the page's logical pixels.
#[derive(Debug, Default)]
pub(crate) struct NativeResizeDrag {
    current: RefCell<Option<DragStart>>,
}

impl NativeResizeDrag {
    /// Starts drag `drag_id` from an editor of `size`. False where the desktop pointer
    /// can't be read, and the page's own sizes are used.
    pub(crate) fn begin(&self, drag_id: u64, size: LogicalSize<f64>) -> bool {
        let Some(pointer) = global_pointer_position() else {
            return false;
        };
        *self.current.borrow_mut() = Some(DragStart {
            drag_id,
            pointer: (pointer.x, pointer.y),
            size: (size.width, size.height),
        });
        true
    }

    pub(crate) fn end(&self, drag_id: u64) {
        let mut current = self.current.borrow_mut();
        // A stale end must not clear a newer drag that has already started.
        if current.as_ref().is_some_and(|drag| drag.drag_id == drag_id) {
            *current = None;
        }
    }

    /// The size drag `drag_id` asks for now, or `fallback` (the page's own) when that
    /// drag isn't the one in progress.
    pub(crate) fn resolve_size(
        &self,
        drag_id: Option<u64>,
        fallback: LogicalSize<f64>,
    ) -> LogicalSize<f64> {
        let current = self.current.borrow();
        let Some(drag) = current
            .as_ref()
            .filter(|drag| Some(drag.drag_id) == drag_id)
        else {
            return fallback;
        };
        let Some(pointer) = global_pointer_position() else {
            return fallback;
        };
        // Still logical pixels: `GuiResizeHandle::request_resize` makes the only
        // logical-to-physical conversion, at the host boundary.
        let (width, height) =
            size_from_desktop_drag(drag.size, drag.pointer, (pointer.x, pointer.y));
        LogicalSize::new(width, height)
    }
}
