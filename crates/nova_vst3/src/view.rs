//! The editor's `IPlugView`, hosting the plugin's GUI (the WebView or its own native view,
//! through `nova_gui_host`) in the host's window.
//!
//! The GUI is created on the first size query or `attached` and destroyed in `removed`,
//! before the host takes the parent away; a host that attaches the view again gets a new
//! one at the size the last had. `attached` fails when the editor can't be created or
//! parented, so the host shows no window for it. A view attached before `getSize` opens at
//! the plugin's size (`quirks::size_at_attach`), hosts that don't call `onSize` after the
//! plugin's own `resizeView` get the new size applied anyway (`quirks::HostSizing`), and
//! `IParameterFinder` answers from the controls the page reported.

use std::ffi::{c_char, c_void};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Arc, Weak};

use nova_format_runtime::{PLATFORM_GUI_API, attach_editor, create_editor, host_scale_is_refused};
use nova_plugin_api::{GuiApi, GuiSize, HostWindow, PluginGuiExtension};
use parking_lot::Mutex;
use vst3::Steinberg::Vst::{IParameterFinder, IParameterFinderTrait, ParamID};
use vst3::Steinberg::{
    IPlugFrame, IPlugFrameTrait, IPlugView, IPlugViewContentScaleSupport,
    IPlugViewContentScaleSupport_::ScaleFactor, IPlugViewContentScaleSupportTrait, IPlugViewTrait,
    TBool, ViewRect, char16, int16, kInvalidArgument, kResultFalse, kResultOk, tresult,
};
use vst3::{Class, ComPtr, ComRef, ComWrapper};

use crate::guard;
use crate::instance::Instance;
use crate::quirks::HostSizing;
use crate::text::read_c;

struct ViewState {
    frame: Option<ComPtr<IPlugFrame>>,
    rect: ViewRect,
    /// The editor exists: `create` succeeded and `destroy` hasn't run since.
    created: bool,
    attached: bool,
    /// The host has called `removed` since the last `attached`.
    removed: bool,
    sizing: HostSizing,
}

pub(crate) struct ViewShared {
    instance: Weak<Instance>,
    gui: Arc<dyn PluginGuiExtension>,
    state: Mutex<ViewState>,
    /// This view's own `IPlugView`, for `resizeView` and context menus.
    plug_view: AtomicPtr<IPlugView>,
}

pub(crate) struct View(Arc<ViewShared>);

impl Class for View {
    type Interfaces = (IPlugView, IPlugViewContentScaleSupport, IParameterFinder);
}

/// A rectangle with no size at the origin.
const EMPTY_RECT: ViewRect = ViewRect {
    left: 0,
    top: 0,
    right: 0,
    bottom: 0,
};

fn rect_size(rect: &ViewRect) -> GuiSize {
    GuiSize {
        width: rect.right.saturating_sub(rect.left).max(0) as u32,
        height: rect.bottom.saturating_sub(rect.top).max(0) as u32,
    }
}

fn set_rect_size(rect: &mut ViewRect, size: GuiSize) {
    rect.right = rect.left.saturating_add_unsigned(size.width);
    rect.bottom = rect.top.saturating_add_unsigned(size.height);
}

/// The editor for `instance`, or `None` without one or while one is open.
pub(crate) fn create(instance: &Arc<Instance>) -> Option<*mut IPlugView> {
    let gui = instance.caps.gui.clone()?;
    if instance.view().is_some() {
        log::info!("vst3: the editor is already open; a second view is refused");
        return None;
    }
    let shared = Arc::new(ViewShared {
        instance: Arc::downgrade(instance),
        gui,
        state: Mutex::new(ViewState {
            frame: None,
            rect: EMPTY_RECT,
            created: false,
            attached: false,
            removed: false,
            sizing: HostSizing::default(),
        }),
        plug_view: AtomicPtr::new(std::ptr::null_mut()),
    });
    let view = ComWrapper::new(View(shared.clone()));
    let pointer = view.to_com_ptr::<IPlugView>()?.into_raw();
    shared.plug_view.store(pointer, Ordering::Release);
    instance.ui.lock().view = Some(Arc::downgrade(&shared));
    Some(pointer)
}

impl ViewShared {
    pub(crate) fn plug_view(&self) -> *mut IPlugView {
        self.plug_view.load(Ordering::Acquire)
    }

    /// Creates the editor unless it exists. False when the plugin has none for this
    /// platform or couldn't create it; the size queries then answer from the plugin's
    /// defaults, and `attached` fails.
    fn ensure_created(&self) -> bool {
        if self.state.lock().created {
            return true;
        }
        if create_editor("vst3", self.gui.as_ref()).is_err() {
            return false;
        }
        self.state.lock().created = true;
        true
    }

    /// Creates the editor for a size query, unless the host removed the view
    /// (`quirks::size_query_creates_editor`).
    fn ensure_created_for_size(&self) {
        let removed = self.state.lock().removed;
        if crate::quirks::size_query_creates_editor(removed) {
            self.ensure_created();
        }
    }

    /// Destroys the editor, if there is one, and ends the attachment.
    fn close(&self) {
        let created = {
            let mut state = self.state.lock();
            state.attached = false;
            std::mem::replace(&mut state.created, false)
        };
        if created {
            self.gui.main_thread().destroy();
        }
    }

    /// The plugin asks the host for a new size. `[main-thread]`
    pub(crate) fn request_resize(&self, width: u32, height: u32) -> bool {
        let (frame, mut rect) = {
            let mut state = self.state.lock();
            let Some(frame) = state.frame.clone() else {
                return false;
            };
            state.sizing.resize_begins();
            (frame, state.rect)
        };
        let size = GuiSize { width, height };
        set_rect_size(&mut rect, size);
        // SAFETY: the host's frame is alive while the view holds its reference, the view
        // pointer is this live view's own, and the caller is on the UI thread.
        let resized = unsafe { frame.resizeView(self.plug_view(), &mut rect) } == kResultOk;
        if resized {
            let mut state = self.state.lock();
            if state.sizing.view_applies_the_size() {
                state.rect = rect;
                let attached = state.attached;
                drop(state);
                if attached {
                    self.set_gui_size(size);
                }
            }
        }
        resized
    }

    /// Sizes the editor. A refusal is logged, not answered: the host has already been
    /// told, or has itself set, the size.
    fn set_gui_size(&self, size: GuiSize) {
        if let Err(error) = self.gui.main_thread().set_size(size) {
            log::warn!(
                "vst3: the editor refused {}x{}: {error}",
                size.width,
                size.height
            );
        }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        let shared = &self.0;
        shared.close();
        if let Some(instance) = shared.instance.upgrade() {
            let mut ui = instance.ui.lock();
            if ui
                .view
                .as_ref()
                .is_some_and(|view| std::ptr::eq(view.as_ptr(), Arc::as_ptr(shared)))
            {
                ui.view = None;
            }
            drop(ui);
            #[cfg(target_os = "linux")]
            crate::idle::detach_run_loop(&instance);
        }
    }
}

impl IPlugViewTrait for View {
    unsafe fn isPlatformTypeSupported(&self, platform: *const c_char) -> tresult {
        guard(
            "vst3 IPlugView::isPlatformTypeSupported",
            kResultFalse,
            || {
                // SAFETY: the host's NUL-terminated type name.
                let api = match unsafe { read_c(platform) } {
                    Some("NSView") => GuiApi::Cocoa,
                    Some("HWND") => GuiApi::Win32,
                    Some("X11EmbedWindowID") => GuiApi::X11,
                    _ => return kResultFalse,
                };
                if self.0.gui.api_support().is_api_supported(api, false) {
                    kResultOk
                } else {
                    kResultFalse
                }
            },
        )
    }

    unsafe fn attached(&self, parent: *mut c_void, _platform: *const c_char) -> tresult {
        guard("vst3 IPlugView::attached", kResultFalse, || {
            let shared = &self.0;
            let window = match PLATFORM_GUI_API {
                GuiApi::Cocoa => HostWindow::cocoa(parent),
                GuiApi::Win32 => HostWindow::win32(parent),
                GuiApi::X11 => HostWindow::x11(parent as u64),
                // VST3 views are always embedded; the platform API is never Wayland.
                GuiApi::Wayland => None,
            };
            let Some(window) = window else {
                return kInvalidArgument;
            };
            shared.state.lock().removed = false;
            if !shared.ensure_created() {
                return kResultFalse;
            }
            let attached = attach_editor("vst3", shared.gui.as_ref(), window, |query| {
                let known = rect_size(&shared.state.lock().rect);
                let size = crate::quirks::size_at_attach(known, || query.get_size().ok());
                let size = query.adjust_size(size).unwrap_or(size);
                set_rect_size(&mut shared.state.lock().rect, size);
                Some(size)
            });
            if attached.is_err() {
                return kResultFalse;
            }
            shared.state.lock().attached = true;
            kResultOk
        })
    }

    unsafe fn removed(&self) -> tresult {
        guard("vst3 IPlugView::removed", kResultFalse, || {
            // The host's parent goes after this call: the editor leaves it first.
            self.0.close();
            self.0.state.lock().removed = true;
            kResultOk
        })
    }

    unsafe fn onWheel(&self, _distance: f32) -> tresult {
        guard("vst3 IPlugView::onWheel", kResultFalse, || kResultFalse)
    }

    unsafe fn onKeyDown(&self, _key: char16, _code: int16, _modifiers: int16) -> tresult {
        guard("vst3 IPlugView::onKeyDown", kResultFalse, || {
            // Keys reach the WebView through the window; unhandled ones stay the host's.
            kResultFalse
        })
    }

    unsafe fn onKeyUp(&self, _key: char16, _code: int16, _modifiers: int16) -> tresult {
        guard("vst3 IPlugView::onKeyUp", kResultFalse, || kResultFalse)
    }

    unsafe fn getSize(&self, size: *mut ViewRect) -> tresult {
        guard("vst3 IPlugView::getSize", kResultFalse, || {
            let shared = &self.0;
            shared.ensure_created_for_size();
            // SAFETY: the host's rectangle for the call.
            let Some(size) = (unsafe { size.as_mut() }) else {
                return kInvalidArgument;
            };
            match shared.gui.query().get_size() {
                Ok(gui) => {
                    // The whole rectangle: the host's may hold anything.
                    *size = EMPTY_RECT;
                    set_rect_size(size, gui);
                    shared.state.lock().rect = *size;
                    kResultOk
                }
                Err(_) => kResultFalse,
            }
        })
    }

    unsafe fn onSize(&self, new_size: *mut ViewRect) -> tresult {
        guard("vst3 IPlugView::onSize", kResultFalse, || {
            let shared = &self.0;
            // SAFETY: the host's rectangle for the call.
            let Some(new_size) = (unsafe { new_size.as_ref() }) else {
                return kResultFalse;
            };
            let (created, attached) = {
                let mut state = shared.state.lock();
                state.rect = *new_size;
                state.sizing.host_sized();
                (state.created, state.attached)
            };
            if !(created && attached) {
                return kResultOk;
            }
            let query = shared.gui.query();
            if !query.can_resize() {
                return kResultFalse;
            }
            let mut size = rect_size(new_size);
            if let Ok(adjusted) = query.adjust_size(size) {
                size = adjusted;
                set_rect_size(&mut shared.state.lock().rect, size);
            }
            shared.set_gui_size(size);
            kResultOk
        })
    }

    unsafe fn onFocus(&self, _state: TBool) -> tresult {
        guard("vst3 IPlugView::onFocus", kResultFalse, || kResultOk)
    }

    unsafe fn setFrame(&self, frame: *mut IPlugFrame) -> tresult {
        guard("vst3 IPlugView::setFrame", kResultFalse, || {
            // SAFETY: the host's frame, or null as the view goes.
            let frame = unsafe { ComRef::from_raw(frame) }.map(|frame| frame.to_com_ptr());
            #[cfg(target_os = "linux")]
            if let Some(instance) = self.0.instance.upgrade() {
                match frame
                    .as_ref()
                    .and_then(|frame| frame.cast::<vst3::Steinberg::Linux::IRunLoop>())
                {
                    Some(run_loop) => crate::idle::attach_run_loop(&instance, run_loop),
                    None => crate::idle::detach_run_loop(&instance),
                }
            }
            self.0.state.lock().frame = frame;
            kResultOk
        })
    }

    unsafe fn canResize(&self) -> tresult {
        guard("vst3 IPlugView::canResize", kResultFalse, || {
            self.0.ensure_created_for_size();
            if self.0.gui.query().can_resize() {
                kResultOk
            } else {
                kResultFalse
            }
        })
    }

    unsafe fn checkSizeConstraint(&self, rect: *mut ViewRect) -> tresult {
        guard("vst3 IPlugView::checkSizeConstraint", kResultFalse, || {
            self.0.ensure_created_for_size();
            // SAFETY: the host's rectangle for the call.
            let Some(rect) = (unsafe { rect.as_mut() }) else {
                return kInvalidArgument;
            };
            match self.0.gui.query().adjust_size(rect_size(rect)) {
                Ok(size) => {
                    set_rect_size(rect, size);
                    kResultOk
                }
                Err(_) => kResultFalse,
            }
        })
    }
}

impl IPlugViewContentScaleSupportTrait for View {
    unsafe fn setContentScaleFactor(&self, factor: ScaleFactor) -> tresult {
        guard(
            "vst3 IPlugViewContentScaleSupport::setContentScaleFactor",
            kResultFalse,
            || {
                if host_scale_is_refused() {
                    return kResultFalse;
                }
                self.0.ensure_created();
                match self.0.gui.main_thread().set_scale(f64::from(factor)) {
                    Ok(()) => kResultOk,
                    Err(_) => kResultFalse,
                }
            },
        )
    }
}

impl IParameterFinderTrait for View {
    unsafe fn findParameter(&self, x: i32, y: i32, result: *mut ParamID) -> tresult {
        guard("vst3 IParameterFinder::findParameter", kResultFalse, || {
            let shared = &self.0;
            if !shared.state.lock().attached || result.is_null() {
                return kResultFalse;
            }
            let Some(instance) = shared.instance.upgrade() else {
                return kResultFalse;
            };
            match instance.caps.params.param_at_point(x, y) {
                Some(id) => {
                    // SAFETY: the host's out-parameter.
                    unsafe { *result = id & nova_plugin_api::PARAM_ID_MASK };
                    kResultOk
                }
                None => kResultFalse,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering::Relaxed;

    use nova_format_runtime::testing::{EditorCall, FakeEditor};

    use super::*;

    #[test]
    fn a_rect_wider_than_an_i32_does_not_overflow() {
        let rect = ViewRect {
            left: i32::MIN,
            top: 10,
            right: i32::MAX,
            bottom: -10,
        };
        let size = rect_size(&rect);
        assert_eq!((size.width, size.height), (i32::MAX as u32, 0));
    }

    fn view(editor: &Arc<FakeEditor>) -> View {
        View(Arc::new(ViewShared {
            instance: Weak::new(),
            gui: editor.clone(),
            state: Mutex::new(ViewState {
                frame: None,
                rect: EMPTY_RECT,
                created: false,
                attached: false,
                removed: false,
                sizing: HostSizing::default(),
            }),
            plug_view: AtomicPtr::new(std::ptr::null_mut()),
        }))
    }

    /// Attaches to a parent the fake editor never dereferences.
    fn attach(view: &View) -> tresult {
        let parent = std::ptr::dangling_mut::<u64>().cast::<c_void>();
        // SAFETY: the view reads neither pointer: the parent is only passed on to the
        // editor, and the platform type is ignored.
        unsafe { view.attached(parent, std::ptr::null()) }
    }

    #[test]
    fn attached_fails_when_the_editor_cannot_be_created() {
        let editor = Arc::new(FakeEditor::default());
        editor.fail_create.store(true, Relaxed);
        let view = view(&editor);
        assert_eq!(attach(&view), kResultFalse);
        drop(view);
        assert_eq!(
            editor.calls(),
            [EditorCall::Create],
            "an editor that was never created is not parented or destroyed"
        );
    }

    #[test]
    fn attached_fails_when_the_editor_cannot_be_parented() {
        let editor = Arc::new(FakeEditor::default());
        editor.fail_set_parent.store(true, Relaxed);
        let view = view(&editor);
        assert_eq!(attach(&view), kResultFalse);
        assert!(!view.0.state.lock().attached);
        drop(view);
        assert_eq!(
            editor.calls(),
            [
                EditorCall::Create,
                EditorCall::SetParent,
                EditorCall::Destroy
            ]
        );
    }

    #[test]
    fn removed_destroys_the_editor_and_attaching_again_creates_a_new_one() {
        let editor = Arc::new(FakeEditor::default());
        let view = view(&editor);
        assert_eq!(attach(&view), kResultOk);
        // SAFETY: a live view.
        assert_eq!(unsafe { view.removed() }, kResultOk);
        assert_eq!(attach(&view), kResultOk);
        drop(view);
        let opened_and_closed = [
            EditorCall::Create,
            EditorCall::SetParent,
            EditorCall::Show,
            EditorCall::Destroy,
        ];
        assert_eq!(editor.calls(), opened_and_closed.repeat(2));
    }

    #[test]
    fn size_queries_after_removed_create_no_editor() {
        let editor = Arc::new(FakeEditor::default());
        let view = view(&editor);
        assert_eq!(attach(&view), kResultOk);
        let mut rect = EMPTY_RECT;
        // SAFETY: a live view and rectangle; Studio One's calls after `removed`.
        unsafe {
            assert_eq!(view.removed(), kResultOk);
            view.getSize(&mut rect);
            view.canResize();
            view.checkSizeConstraint(&mut rect);
        }
        assert_eq!(
            editor.calls(),
            [
                EditorCall::Create,
                EditorCall::SetParent,
                EditorCall::Show,
                EditorCall::Destroy
            ],
            "no editor after the one the host removed"
        );
        assert_eq!(attach(&view), kResultOk, "until the host attaches again");
        assert_eq!(editor.calls()[4], EditorCall::Create);
    }

    #[test]
    fn a_resizable_editor_attached_before_its_size_was_asked_opens_at_its_own_size() {
        let editor = Arc::new(FakeEditor::default());
        editor.resizable.store(true, Relaxed);
        let view = view(&editor);
        assert_eq!(attach(&view), kResultOk);
        assert_eq!(
            editor.calls(),
            [
                EditorCall::Create,
                EditorCall::SetParent,
                EditorCall::SetSize(FakeEditor::SIZE),
                EditorCall::Show
            ]
        );
        assert_eq!(rect_size(&view.0.state.lock().rect), FakeEditor::SIZE);
    }
}
