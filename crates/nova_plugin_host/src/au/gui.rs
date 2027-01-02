//! An Audio Unit's editor: a v2 unit's Cocoa view (`kAudioUnitProperty_CocoaUI`: the unit
//! names a view factory class in a bundle; the factory makes the NSView the host embeds),
//! or a v3 unit's view controller, whose view the host embeds.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use block2::RcBlock;
use objc2::msg_send;
use objc2::rc::{Retained, Weak};
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSAutoresizingMaskOptions, NSView};
use objc2_foundation::{NSBundle, NSSize, NSString};
use raw_window_handle::RawWindowHandle;

use super::ffi::*;
use super::unit::Unit;
use super::v3::{Completion, ObjcObject};
use super::{AuInstance, set};
use crate::error::HostError;
use crate::gui::GuiResizeHints;

/// An embedded Audio Unit editor; dropping it removes the view from its parent.
pub struct AuGui {
    view: Retained<NSView>,
    /// The size the host last saw or gave, shared with the instance's [`ViewWatch`].
    reported: Rc<Cell<(f64, f64)>>,
    /// A v3 unit's view controller, which owns the view.
    _controller: Option<ObjcObject>,
    /// The unit the view shows, kept until the view is gone (fields drop in order): a view
    /// takes its listeners off the unit as it goes, so the unit must still be there.
    _unit: Arc<Unit>,
}

impl AuGui {
    /// The editor's size in points.
    pub fn size(&self) -> (f64, f64) {
        let frame = self.view.frame();
        (frame.size.width, frame.size.height)
    }

    /// Resizes the view (an AU view resizes by its frame; most change it themselves from
    /// their own controls, which [`size`](Self::size) then shows, and the instance's
    /// `poll` reports).
    pub fn set_size(&self, width: f64, height: f64) {
        self.view
            .setFrameSize(objc2_foundation::NSSize::new(width, height));
        self.reported.set(self.size());
    }

    /// How the view resizes, from the way it asks to be resized with its parent
    /// (`autoresizingMask`, for a unit's Cocoa view and a v3 unit's view alike); `None`
    /// when it has one size.
    pub fn resize_hints(&self) -> Option<GuiResizeHints> {
        let mask = self.view.autoresizingMask();
        let horizontal = mask.contains(NSAutoresizingMaskOptions::ViewWidthSizable);
        let vertical = mask.contains(NSAutoresizingMaskOptions::ViewHeightSizable);
        (horizontal || vertical).then_some(GuiResizeHints {
            horizontal,
            vertical,
            aspect: None,
        })
    }

    /// The size nearest to `width` × `height` the view takes: the asked size along each
    /// way it resizes, its own size along the others.
    pub fn adjust_size(&self, width: u32, height: u32) -> (u32, u32) {
        let (own_width, own_height) = whole(self.size());
        let hints = self.resize_hints();
        (
            if hints.is_some_and(|hints| hints.horizontal) {
                width
            } else {
                own_width
            },
            if hints.is_some_and(|hints| hints.vertical) {
                height
            } else {
                own_height
            },
        )
    }
}

/// A size in whole points.
fn whole((width, height): (f64, f64)) -> (u32, u32) {
    (
        width.round().max(0.0) as u32,
        height.round().max(0.0) as u32,
    )
}

/// What the instance keeps of its open editor: the view, weakly (the editor owns it), and
/// the size the host last knew.
pub(super) struct ViewWatch {
    view: Weak<NSView>,
    reported: Rc<Cell<(f64, f64)>>,
}

impl AuInstance {
    /// The size the open editor's view took by itself since the host last knew it, as a
    /// resize request.
    pub(super) fn editor_resized(&self) -> Option<crate::HostRequest> {
        let watch = self.editor_watch.borrow();
        let watch = watch.as_ref()?;
        let frame = watch.view.load()?.frame().size;
        let (width, height) = (frame.width, frame.height);
        let (known_width, known_height) = watch.reported.get();
        if (width - known_width).abs() < 0.5 && (height - known_height).abs() < 0.5 {
            return None;
        }
        watch.reported.set((width, height));
        let (width, height) = whole((width, height));
        Some(crate::HostRequest::GuiResize { width, height })
    }

    /// The editor for `view`, embedded in `parent`, watched from now on.
    fn embed(
        &self,
        parent: &NSView,
        view: Retained<NSView>,
        controller: Option<ObjcObject>,
    ) -> AuGui {
        parent.addSubview(&view);
        let frame = view.frame().size;
        let reported = Rc::new(Cell::new((frame.width, frame.height)));
        *self.editor_watch.borrow_mut() = Some(ViewWatch {
            view: Weak::from_retained(&view),
            reported: reported.clone(),
        });
        AuGui {
            view,
            reported,
            _controller: controller,
            _unit: self.unit.clone(),
        }
    }
}

impl std::fmt::Debug for AuGui {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuGui")
            .field("size", &self.size())
            .field("view_controller", &self._controller.is_some())
            .finish_non_exhaustive()
    }
}

impl Drop for AuGui {
    fn drop(&mut self) {
        self.view.removeFromSuperview();
    }
}

impl AuInstance {
    /// Whether the unit has a Cocoa editor.
    pub fn has_gui(&self) -> bool {
        self.cocoa_view_info_size().is_some() || self.has_view_controller()
    }

    /// The size of the unit's `kAudioUnitProperty_CocoaUI` answer, if it has one that
    /// names a view factory.
    fn cocoa_view_info_size(&self) -> Option<u32> {
        let mut size = 0;
        let mut writable = 0;
        // SAFETY: valid out-pointers.
        let status = unsafe {
            AudioUnitGetPropertyInfo(
                self.raw(),
                kAudioUnitProperty_CocoaUI,
                kAudioUnitScope_Global,
                0,
                &mut size,
                &mut writable,
            )
        };
        (status == 0 && size as usize >= size_of::<AudioUnitCocoaViewInfo>()).then_some(size)
    }

    /// Creates the unit's Cocoa editor inside `parent` (an NSView). Main thread only.
    ///
    /// # Errors
    ///
    /// - [`HostError::InvalidArgument`] if `parent` isn't an NSView, or the view factory's
    ///   bundle or class can't be found.
    /// - [`HostError::Unsupported`] if the unit has neither a Cocoa view nor a view
    ///   controller.
    /// - [`HostError::WrongThread`] off the main thread (v3 view controllers).
    /// - [`HostError::Refused`] if the unit doesn't hand over its view or controller, or
    ///   a v3 unit doesn't answer within 10 seconds.
    pub fn create_gui(&self, parent: RawWindowHandle) -> Result<AuGui, HostError> {
        let RawWindowHandle::AppKit(handle) = parent else {
            return Err(HostError::InvalidArgument(
                "an Audio Unit editor needs an NSView".into(),
            ));
        };
        let Some(size) = self.cocoa_view_info_size() else {
            return self.create_view_controller_gui(handle.ns_view);
        };
        let unit = self.raw();
        // The URL then one class name per remaining pointer.
        let slots = size as usize / size_of::<*const c_void>();
        let mut storage = vec![ptr::null::<c_void>(); slots];
        let mut got = size;
        // SAFETY: `size` bytes of storage.
        if unsafe {
            AudioUnitGetProperty(
                unit,
                kAudioUnitProperty_CocoaUI,
                kAudioUnitScope_Global,
                0,
                storage.as_mut_ptr() as *mut c_void,
                &mut got,
            )
        } != 0
        {
            return Err(HostError::Refused("kAudioUnitProperty_CocoaUI"));
        }
        let url = storage[0];
        let class_name = storage
            .get(1)
            // SAFETY: a class name the property handed over (released below), or null.
            .map(|name| unsafe { cf_string(*name) })
            .unwrap_or_default();
        let mut path = vec![0_u8; 4096];
        // SAFETY: a valid URL and buffer.
        let has_path = !url.is_null()
            && unsafe {
                CFURLGetFileSystemRepresentation(url, 1, path.as_mut_ptr(), path.len() as CFIndex)
            } != 0;
        // The host owns (and releases) the URL and class names it was given.
        for value in storage.iter().filter(|value| !value.is_null()) {
            // SAFETY: owned references from the property.
            unsafe { CFRelease(*value) };
        }
        if !has_path || class_name.is_empty() {
            return Err(HostError::Refused("kAudioUnitProperty_CocoaUI"));
        }
        let end = path.iter().position(|b| *b == 0).unwrap_or(path.len());
        let path = String::from_utf8_lossy(&path[..end]).into_owned();
        let bundle = NSBundle::bundleWithPath(&NSString::from_str(&path))
            .ok_or_else(|| HostError::InvalidArgument(format!("no bundle at {path}")))?;
        let class = bundle
            .classNamed(&NSString::from_str(&class_name))
            .ok_or_else(|| {
                HostError::InvalidArgument(format!("no class {class_name} in {path}"))
            })?;
        // SAFETY: the factory class conforms to AUCocoaUIBase: `new`, then
        // `uiViewForAudioUnit:withSize:` returns an autoreleased NSView.
        let view: Option<Retained<NSView>> = unsafe {
            let factory: Retained<AnyObject> = msg_send![class, new];
            msg_send![&*factory, uiViewForAudioUnit: unit, withSize: NSSize::new(0.0, 0.0)]
        };
        let view = view.ok_or(HostError::Refused("uiViewForAudioUnit:withSize:"))?;
        // SAFETY: the caller's live NSView, on the main thread.
        let parent: &NSView = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
        Ok(self.embed(parent, view, None))
    }
}

/// How long a v3 unit gets to hand over its view controller (an extension may have to
/// build it in its own process).
const VIEW_CONTROLLER_TIMEOUT: Duration = Duration::from_secs(10);

impl AuInstance {
    /// Whether the unit offers a view controller (v3): `AUAudioUnit.providesUserInterface`
    /// when the unit came through `AVAudioUnit`, else the bridge's
    /// `kAudioUnitProperty_RequestViewController`.
    fn has_view_controller(&self) -> bool {
        if let Some(au) = self.au_audio_unit() {
            // SAFETY: a BOOL property (macOS 10.13+, checked).
            let provides = unsafe {
                let known: bool =
                    msg_send![au, respondsToSelector: objc2::sel!(providesUserInterface)];
                known && msg_send![au, providesUserInterface]
            };
            if provides {
                return true;
            }
        }
        let mut size = 0;
        let mut writable = 0;
        // SAFETY: valid out-pointers.
        let status = unsafe {
            AudioUnitGetPropertyInfo(
                self.raw(),
                kAudioUnitProperty_RequestViewController,
                kAudioUnitScope_Global,
                0,
                &mut size,
                &mut writable,
            )
        };
        status == 0 && size as usize == size_of::<*const c_void>()
    }

    /// Asks a v3 unit for its view controller and embeds the controller's view in
    /// `parent`. The controller comes through a completion; this waits for it, running the
    /// main run loop (main thread only).
    fn create_view_controller_gui(&self, parent: NonNull<c_void>) -> Result<AuGui, HostError> {
        // SAFETY: no preconditions.
        if unsafe { pthread_main_np() } == 0 {
            return Err(HostError::WrongThread);
        }
        if !self.has_view_controller() {
            return Err(HostError::Unsupported(
                "kAudioUnitProperty_CocoaUI or a view controller",
            ));
        }
        let completion = Completion::<Option<ObjcObject>>::new();
        let handler = completion.clone();
        let block = RcBlock::new(move |controller: *mut AnyObject| {
            // SAFETY: the controller handed to the block (or null). Retained rather than
            // adopted: the bridge's property documents the Copy rule but AUAudioUnit's
            // completion doesn't, and an extra reference can only leak where adopting
            // could over-release.
            let controller = unsafe { Retained::retain(controller) }.map(ObjcObject);
            if let Some(late) = handler.complete(controller) {
                // Nobody waits any more, and releasing a view controller off the main
                // thread isn't safe: a late one is kept.
                std::mem::forget(late);
            }
        });
        let requested = if let Some(au) = self.au_audio_unit() {
            // SAFETY: AUAudioUnit's requestViewControllerWithCompletionHandler:, which
            // copies the block.
            let () = unsafe { msg_send![au, requestViewControllerWithCompletionHandler: &*block] };
            true
        } else {
            let pointer: *const block2::Block<dyn Fn(*mut AnyObject)> = &*block;
            set(
                self.raw(),
                kAudioUnitProperty_RequestViewController,
                kAudioUnitScope_Global,
                0,
                &pointer,
            ) == 0
        };
        if !requested {
            return Err(HostError::Refused(
                "kAudioUnitProperty_RequestViewController",
            ));
        }
        let Some(controller) = completion.wait(VIEW_CONTROLLER_TIMEOUT) else {
            // The unit may still call the block: keep it alive.
            std::mem::forget(block);
            return Err(HostError::Refused(
                "kAudioUnitProperty_RequestViewController (no answer)",
            ));
        };
        let controller = controller.ok_or(HostError::Refused(
            "kAudioUnitProperty_RequestViewController (no view controller)",
        ))?;
        // SAFETY: an NSViewController on the main thread: its view (loaded on demand) and
        // preferred size.
        let (view, preferred): (Option<Retained<NSView>>, NSSize) = unsafe {
            (
                msg_send![&*controller.0, view],
                msg_send![&*controller.0, preferredContentSize],
            )
        };
        let view = view.ok_or(HostError::Refused("the view controller has no view"))?;
        // A view controller may state no preferred size, and its view may have no frame
        // yet: the preferred size, else the view's own, at least 20 points each way.
        let mut size = preferred;
        if size.width <= 0.0 || size.height <= 0.0 {
            size = view.frame().size;
        }
        view.setFrameSize(NSSize::new(size.width.max(20.0), size.height.max(20.0)));
        // SAFETY: the caller's live NSView, on the main thread.
        let parent: &NSView = unsafe { parent.cast::<NSView>().as_ref() };
        Ok(self.embed(parent, view, Some(controller)))
    }
}
