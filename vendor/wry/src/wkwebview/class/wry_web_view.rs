// Copyright 2020-2024 Tauri Programme within The Commons Conservancy
// SPDX-License-Identifier: Apache-2.0
// SPDX-License-Identifier: MIT

use std::{
  collections::HashMap,
  sync::{Mutex, MutexGuard},
};

#[cfg(target_os = "macos")]
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, rc::Retained, runtime::Bool, DeclaredClass};
#[cfg(target_os = "macos")]
use objc2_app_kit::{NSDraggingDestination, NSEvent};
use objc2_foundation::{NSObjectProtocol, NSUUID};

#[cfg(target_os = "ios")]
use crate::wkwebview::ios::WKWebView::WKWebView;
#[cfg(target_os = "macos")]
use crate::{
  wkwebview::{drag_drop, synthetic_mouse_events},
  DragDropEvent,
};
#[cfg(target_os = "ios")]
use objc2_ui_kit::UIEvent as NSEvent;
#[cfg(target_os = "macos")]
use objc2_web_kit::WKWebView;

pub struct WryWebViewIvars {
  pub(crate) is_child: bool,
  #[cfg(target_os = "macos")]
  pub(crate) drag_drop_handler: Box<dyn Fn(DragDropEvent) -> bool>,
  #[cfg(target_os = "macos")]
  pub(crate) accept_first_mouse: objc2::runtime::Bool,
  // [Freqlab Nova] Drags from other apps are refused (see `drag_drop::is_refused`), until
  // `WebViewExtMacOS::set_external_drops` allows them.
  #[cfg(target_os = "macos")]
  pub(crate) refuse_external_drops: std::cell::Cell<bool>,
  #[cfg(target_os = "macos")]
  pub(crate) keyboard_event_routing: Mutex<crate::KeyboardEventRouting<u16>>,
  #[cfg(target_os = "ios")]
  pub(crate) input_accessory_view_builder: Option<Box<crate::InputAccessoryViewBuilder>>,
}

define_class!(
  #[unsafe(super(WKWebView))]
  #[ivars = WryWebViewIvars]
  pub struct WryWebView;

  /// Overridden NSView methods.
  impl WryWebView {
    #[unsafe(method(performKeyEquivalent:))]
    fn perform_key_equivalent(&self, event: &NSEvent) -> Bool {
      // This is a temporary workaround for https://github.com/tauri-apps/tauri/issues/9426
      // FIXME: When the webview is a child webview, performKeyEquivalent always return YES
      // and stop propagating the event to the window, hence the menu shortcut won't be
      // triggered. However, overriding this method also means the cmd+key event won't be
      // handled in webview, which means the key cannot be listened by JavaScript.
      if self.ivars().is_child {
        Bool::NO
      } else {
        unsafe { objc2::msg_send![super(self), performKeyEquivalent: event] }
      }
    }

    #[cfg(target_os = "macos")]
    #[unsafe(method(keyDown:))]
    fn key_down(&self, event: &NSEvent) {
      if crate::wkwebview::keyboard_routing::handle_key_event(self, event, objc2::sel!(keyDown:)) {
        return;
      }

      unsafe { msg_send![super(self), keyDown: event] }
    }

    #[cfg(target_os = "macos")]
    #[unsafe(method(keyUp:))]
    fn key_up(&self, event: &NSEvent) {
      if crate::wkwebview::keyboard_routing::handle_key_event(self, event, objc2::sel!(keyUp:)) {
        return;
      }

      unsafe { msg_send![super(self), keyUp: event] }
    }

    #[cfg(target_os = "macos")]
    #[unsafe(method(acceptsFirstMouse:))]
    fn accept_first_mouse(&self, _event: &NSEvent) -> Bool {
      self.ivars().accept_first_mouse
    }

    #[cfg(target_os = "ios")]
    #[unsafe(method_id(inputAccessoryView))]
    fn input_accessory_view(&self) -> Option<Retained<objc2_ui_kit::UIView>> {
      if let Some(builder) = &self.ivars().input_accessory_view_builder {
        builder(self)
      } else {
        unsafe { objc2::msg_send![super(self), inputAccessoryView] }
      }
    }
  }
  unsafe impl NSObjectProtocol for WryWebView {}

  // Drag & Drop
  #[cfg(target_os = "macos")]
  unsafe impl NSDraggingDestination for WryWebView {
    #[unsafe(method(draggingEntered:))]
    fn dragging_entered(
      &self,
      drag_info: &ProtocolObject<dyn objc2_app_kit::NSDraggingInfo>,
    ) -> objc2_app_kit::NSDragOperation {
      drag_drop::dragging_entered(self, drag_info)
    }

    #[unsafe(method(draggingUpdated:))]
    fn dragging_updated(
      &self,
      drag_info: &ProtocolObject<dyn objc2_app_kit::NSDraggingInfo>,
    ) -> objc2_app_kit::NSDragOperation {
      drag_drop::dragging_updated(self, drag_info)
    }

    #[unsafe(method(performDragOperation:))]
    fn perform_drag_operation(
      &self,
      drag_info: &ProtocolObject<dyn objc2_app_kit::NSDraggingInfo>,
    ) -> Bool {
      drag_drop::perform_drag_operation(self, drag_info)
    }

    #[unsafe(method(draggingExited:))]
    fn dragging_exited(&self, drag_info: &ProtocolObject<dyn objc2_app_kit::NSDraggingInfo>) {
      drag_drop::dragging_exited(self, drag_info)
    }
  }

  // Synthetic mouse events
  #[cfg(target_os = "macos")]
  impl WryWebView {
    #[unsafe(method(otherMouseDown:))]
    fn other_mouse_down(&self, event: &NSEvent) {
      synthetic_mouse_events::other_mouse_down(self, event)
    }

    #[unsafe(method(otherMouseUp:))]
    fn other_mouse_up(&self, event: &NSEvent) {
      synthetic_mouse_events::other_mouse_up(self, event)
    }
  }
);

// Custom Protocol Task Checker
impl WryWebView {
  #[cfg(target_os = "macos")]
  pub(crate) fn perform_webview_accelerator(
    &self,
    event: &NSEvent,
    delivery: crate::WebViewAcceleratorDelivery,
  ) {
    match delivery {
      crate::WebViewAcceleratorDelivery::PlatformDefault => {
        if let Some(action) = crate::wkwebview::keyboard_routing::standard_editing_action(event) {
          let mtm = objc2_foundation::MainThreadMarker::new().unwrap();
          let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
          let first_responder = self.window().and_then(|window| window.firstResponder());
          let handled: bool = unsafe {
            msg_send![
              &*app,
              sendAction: action,
              to: first_responder.as_deref(),
              from: self
            ]
          };
          if handled {
            return;
          }
        }

        // The platform-default contract must retain shortcuts such as undo/redo that WKWebView
        // implements in performKeyEquivalent. The parent owns this event and suppresses any
        // responder-chain bounce, so bypassing this class's override cannot re-run routing.
        let _: Bool = unsafe { msg_send![super(self), performKeyEquivalent: event] };
      }
      crate::WebViewAcceleratorDelivery::KeyEvent => {
        // Application shortcuts opt into the DOM path even when WebKit has a native key equivalent.
        unsafe { msg_send![super(self), keyDown: event] }
      }
    }
  }

  #[cfg(target_os = "macos")]
  pub(crate) fn set_keyboard_event_routing(&self, routing: crate::KeyboardEventRouting<u16>) {
    crate::wkwebview::keyboard_routing::set_routing(self, routing);
  }

  // [Freqlab Nova] wry #1733: in-flight scheme tasks are tracked outside the ivars, keyed by
  // this view's address. objc2 drops the ivars before calling WKWebView's `dealloc`, which
  // stops the tasks still in flight through `webView:stopURLSchemeTask:`; reaching ivars from
  // there read freed memory. `forget_custom_tasks` clears a view's entries before its last
  // release, so a stop that arrives during `dealloc` finds nothing and touches nothing.
  fn custom_task_key(&self, task_id: usize) -> (usize, usize) {
    (self as *const Self as usize, task_id)
  }
  pub(crate) fn add_custom_task_key(&self, task_id: usize) -> Retained<NSUUID> {
    let task_uuid = NSUUID::new();
    custom_tasks().insert(self.custom_task_key(task_id), task_uuid.clone());
    task_uuid
  }
  pub(crate) fn remove_custom_task_key(&self, task_id: usize) {
    custom_tasks().remove(&self.custom_task_key(task_id));
  }
  pub(crate) fn get_custom_task_uuid(&self, task_id: usize) -> Option<Retained<NSUUID>> {
    custom_tasks().get(&self.custom_task_key(task_id)).cloned()
  }
  /// Drops every task record of this view; responses still in flight are then discarded.
  pub(crate) fn forget_custom_tasks(&self) {
    let view = self as *const Self as usize;
    custom_tasks().retain(|(owner, _), _| *owner != view);
  }
}

/// [Freqlab Nova] In-flight scheme tasks of every webview: (view address, task hash) to the
/// UUID that tells a live task from a later one at the same address. Main thread only, but a
/// `Mutex` keeps it `Sync` for the static.
#[allow(clippy::type_complexity)]
fn custom_tasks() -> MutexGuard<'static, HashMap<(usize, usize), Retained<NSUUID>>> {
  struct Tasks(Mutex<HashMap<(usize, usize), Retained<NSUUID>>>);
  // SAFETY: the UUIDs are immutable `NSUUID`s, and the map is only used on the main thread.
  unsafe impl Sync for Tasks {}
  static TASKS: std::sync::OnceLock<Tasks> = std::sync::OnceLock::new();
  TASKS
    .get_or_init(|| Tasks(Mutex::new(HashMap::new())))
    .0
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
}
