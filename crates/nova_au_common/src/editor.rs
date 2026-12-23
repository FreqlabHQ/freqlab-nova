//! What both backends' editor views share: sizes between a view's points and the plugin's,
//! the resize a plugin asks for off the main thread, and closing an editor as its unit
//! closes.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use nova_plugin_api::{GuiSize, PluginError, PluginGuiExtension, PluginResult};

use crate::main_thread::{MAIN_THREAD_WAIT, MainHop, is_main_thread, run_on_main_within};

/// The longest side an editor may ask for: a pending size keeps each side in 16 bits.
const MAX_SIDE: u32 = 0xffff;

/// Refuses a size no view takes: a side of zero, or longer than [`MAX_SIDE`].
fn check_size(size: GuiSize) -> PluginResult<()> {
    let sides = 1..=MAX_SIDE;
    if sides.contains(&size.width) && sides.contains(&size.height) {
        Ok(())
    } else {
        Err(PluginError::InvalidParameter)
    }
}

/// A view's size in points as the plugin's. AU editors get no scale.
pub fn gui_size(width: f64, height: f64) -> GuiSize {
    GuiSize {
        width: width.round().max(0.0) as u32,
        height: height.round().max(0.0) as u32,
    }
}

/// An editor size waiting for the main thread's tick: the latest one asked for.
#[derive(Debug, Default)]
pub struct PendingResize(AtomicU32);

impl PendingResize {
    /// Leaves `size` for the tick, unless a side is zero or longer than a view gets.
    /// `[realtime-safe]`
    ///
    /// # Errors
    ///
    /// [`PluginError::InvalidParameter`] when a side is zero or longer than 65535.
    pub fn set(&self, size: GuiSize) -> PluginResult<()> {
        check_size(size)?;
        self.0
            .store((size.width << 16) | size.height, Ordering::Release);
        Ok(())
    }

    /// The size waiting, taken. `[main-thread]`
    pub fn take(&self) -> Option<GuiSize> {
        let packed = self.0.swap(0, Ordering::AcqRel);
        (packed != 0).then_some(GuiSize {
            width: packed >> 16,
            height: packed & MAX_SIDE,
        })
    }
}

/// The plugin asks for a new editor size: `resize_now` applies it at once on the main
/// thread (false when there is no view to resize), else it waits in `pending` for the
/// next tick. A size no view takes is refused on either thread, before anything else.
///
/// # Errors
///
/// - [`PluginError::InvalidParameter`] when a side is zero or longer than 65535.
/// - [`PluginError::InvalidState`] when no editor is open, or on the main thread when
///   `resize_now` returns false.
pub fn request_resize(
    pending: &PendingResize,
    editor_open: &AtomicBool,
    size: GuiSize,
    resize_now: impl FnOnce(GuiSize) -> bool,
) -> PluginResult<()> {
    request_resize_from(is_main_thread(), pending, editor_open, size, resize_now)
}

/// [`request_resize`], with the thread it is called on given.
fn request_resize_from(
    on_main_thread: bool,
    pending: &PendingResize,
    editor_open: &AtomicBool,
    size: GuiSize,
    resize_now: impl FnOnce(GuiSize) -> bool,
) -> PluginResult<()> {
    check_size(size)?;
    if !editor_open.load(Ordering::Acquire) {
        return Err(PluginError::InvalidState);
    }
    if !on_main_thread {
        return pending.set(size);
    }
    if resize_now(size) {
        Ok(())
    } else {
        Err(PluginError::InvalidState)
    }
}

/// Destroys the plugin's editor if it is open. `[front end's host lock]`
pub fn destroy_if_open(editor_open: &AtomicBool, gui: Option<&Arc<dyn PluginGuiExtension>>) {
    if editor_open.swap(false, Ordering::AcqRel)
        && let Some(gui) = gui
    {
        gui.main_thread().destroy();
    }
}

/// The unit closes with its editor open. `close_now` runs on the main thread, waited for
/// only until [`MAIN_THREAD_WAIT`] passes without the main thread taking it up. A host that
/// disposes of a unit on a worker while its main thread waits for that worker never takes
/// it up, so the editor is then closed from the calling thread. The editor host tolerates
/// that: it closes to every later call at once and drops its native objects on the main
/// thread when that runs again. A close that panicked on the main thread is not run a
/// second time.
pub fn close_with_unit<U: Send + Sync + 'static>(
    label: &str,
    unit: &Arc<U>,
    close_now: fn(&U),
) -> MainHop<()> {
    let on_main = unit.clone();
    let closed = run_on_main_within(MAIN_THREAD_WAIT, move || close_now(&on_main));
    match closed {
        MainHop::Ran(()) => {}
        MainHop::NotTakenUp => {
            log::warn!(
                "{label}: the main thread didn't close the editor within {} ms; closing it \
                 from the thread that closes the unit",
                MAIN_THREAD_WAIT.as_millis()
            );
            close_now(unit);
        }
        MainHop::Panicked => {
            log::warn!("{label}: closing the editor panicked on the main thread");
        }
    }
    closed
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: GuiSize = GuiSize {
        width: 800,
        height: 600,
    };

    #[test]
    fn a_view_size_rounds_to_whole_points_and_never_goes_negative() {
        let size = gui_size(799.6, -3.0);
        assert_eq!((size.width, size.height), (800, 0));
    }

    #[test]
    fn a_pending_size_is_taken_once_and_the_latest_wins() {
        let pending = PendingResize::default();
        assert!(pending.take().is_none());
        assert!(pending.set(SIZE).is_ok());
        let widest = GuiSize {
            width: 0xffff,
            height: 1,
        };
        assert!(pending.set(widest).is_ok());
        let taken = pending.take().expect("a size was left");
        assert_eq!((taken.width, taken.height), (0xffff, 1));
        assert!(pending.take().is_none());
    }

    /// libtest runs tests off the main thread: a valid request waits for the tick.
    #[test]
    fn a_resize_off_the_main_thread_waits_for_the_tick_if_the_editor_is_open() {
        let pending = PendingResize::default();
        let open = AtomicBool::new(false);
        let never = |_| panic!("not the main thread");
        assert!(matches!(
            request_resize(&pending, &open, SIZE, never),
            Err(PluginError::InvalidState)
        ));
        open.store(true, Ordering::Release);
        for (width, height) in [(0, 600), (800, 0), (0x1_0000, 600), (800, 0x1_0000)] {
            let size = GuiSize { width, height };
            assert!(matches!(
                request_resize(&pending, &open, size, never),
                Err(PluginError::InvalidParameter)
            ));
        }
        assert!(pending.take().is_none());
        assert!(request_resize(&pending, &open, SIZE, never).is_ok());
        let taken = pending.take().expect("the request");
        assert_eq!((taken.width, taken.height), (800, 600));
    }

    #[test]
    fn a_resize_on_the_main_thread_is_applied_at_once_unless_no_view_takes_the_size() {
        let pending = PendingResize::default();
        let open = AtomicBool::new(true);
        let applied = std::cell::Cell::new(None);
        let apply = |size: GuiSize| {
            applied.set(Some((size.width, size.height)));
            true
        };
        for (width, height) in [(0, 0), (0, 600), (800, 0), (0x1_0000, 600)] {
            let size = GuiSize { width, height };
            assert!(matches!(
                request_resize_from(true, &pending, &open, size, apply),
                Err(PluginError::InvalidParameter)
            ));
        }
        assert_eq!(applied.get(), None, "the view was never given a bad size");
        assert!(request_resize_from(true, &pending, &open, SIZE, apply).is_ok());
        assert_eq!(applied.get(), Some((800, 600)));
        assert!(pending.take().is_none(), "nothing left for the tick");
        // No view to resize.
        assert!(matches!(
            request_resize_from(true, &pending, &open, SIZE, |_| false),
            Err(PluginError::InvalidState)
        ));
    }
}
