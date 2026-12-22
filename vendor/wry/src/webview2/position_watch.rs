// Copyright 2020-2023 Tauri Programme within The Commons Conservancy
// SPDX-License-Identifier: Apache-2.0
// SPDX-License-Identifier: MIT

//! [Freqlab Nova] Tells child webviews when their top-level window moves.
//!
//! WebView2 positions popups (`<select>` lists, tooltips, IME windows) and its accessibility
//! tree from the last known window position, refreshed by `NotifyParentWindowPositionChanged`.
//! Upstream wry calls it from a subclass of the parent, which a child webview doesn't have,
//! and a plug-in host can move or re-dock the editor's top-level window (REAPER's docker,
//! Ableton Live's detached windows) without the editor hearing about it. A WinEvent hook on
//! location changes of this process's windows catches every case, including a top-level that
//! changed since the webview was created.

use std::cell::RefCell;

use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller;
use windows::Win32::{
  Foundation::HWND,
  System::Threading::GetCurrentProcessId,
  UI::{
    Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK},
    WindowsAndMessaging::{
      GetAncestor, CHILDID_SELF, EVENT_OBJECT_LOCATIONCHANGE, GA_ROOT, OBJID_WINDOW,
      WINEVENT_OUTOFCONTEXT,
    },
  },
};

#[derive(Default)]
struct Watch {
  hook: Option<HWINEVENTHOOK>,
  webviews: Vec<(HWND, ICoreWebView2Controller)>,
}

thread_local! {
  static WATCH: RefCell<Watch> = RefCell::new(Watch::default());
}

/// Starts telling `controller` (hosted in `container`) when its top-level window moves.
pub(super) fn register(container: HWND, controller: ICoreWebView2Controller) {
  WATCH.with(|watch| {
    let mut watch = watch.borrow_mut();
    watch.webviews.retain(|(hwnd, _)| *hwnd != container);
    watch.webviews.push((container, controller));
    if watch.hook.is_none() {
      // Out of context: delivered through this thread's message loop, which is the one
      // that owns the controllers.
      let hook = unsafe {
        SetWinEventHook(
          EVENT_OBJECT_LOCATIONCHANGE,
          EVENT_OBJECT_LOCATIONCHANGE,
          None,
          Some(location_changed),
          GetCurrentProcessId(),
          0,
          WINEVENT_OUTOFCONTEXT,
        )
      };
      if hook.is_invalid() {
        log::warn!("WebView2: can't watch window moves; popups may open at the old position");
      } else {
        watch.hook = Some(hook);
      }
    }
  });
}

/// Stops watching for `container`; the hook goes with the last webview.
pub(super) fn unregister(container: HWND) {
  let hook = WATCH.with(|watch| {
    let mut watch = watch.borrow_mut();
    watch.webviews.retain(|(hwnd, _)| *hwnd != container);
    if watch.webviews.is_empty() {
      watch.hook.take()
    } else {
      None
    }
  });
  if let Some(hook) = hook {
    let _ = unsafe { UnhookWinEvent(hook) };
  }
}

unsafe extern "system" fn location_changed(
  _hook: HWINEVENTHOOK,
  _event: u32,
  hwnd: HWND,
  object: i32,
  child: i32,
  _thread: u32,
  _time: u32,
) {
  // Every caret, cursor and child window move in the process lands here, so filter to
  // top-level windows before anything else.
  if object != OBJID_WINDOW.0 || child != CHILDID_SELF as i32 || hwnd.is_invalid() {
    return;
  }
  if GetAncestor(hwnd, GA_ROOT) != hwnd {
    return;
  }
  // Collected first: notifying can dispatch messages that register or unregister webviews.
  let moved: Vec<ICoreWebView2Controller> = WATCH.with(|watch| {
    let Ok(watch) = watch.try_borrow() else {
      return Vec::new();
    };
    watch
      .webviews
      .iter()
      .filter(|(container, _)| GetAncestor(*container, GA_ROOT) == hwnd)
      .map(|(_, controller)| controller.clone())
      .collect()
  });
  for controller in moved {
    let _ = controller.NotifyParentWindowPositionChanged();
  }
}
