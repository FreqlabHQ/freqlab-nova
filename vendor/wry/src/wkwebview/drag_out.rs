// [Freqlab Nova] Dragging files out of the webview into other apps (a rendered sample onto a
// DAW's track), as the page asks while the mouse button is down.

use std::{cell::RefCell, path::PathBuf};

use objc2::{
  define_class, msg_send,
  rc::Retained,
  runtime::{NSObject, ProtocolObject},
  AnyThread, MainThreadMarker, MainThreadOnly,
};
use objc2_app_kit::{
  NSApplication, NSDragOperation, NSDraggingContext, NSDraggingItem, NSDraggingSession,
  NSDraggingSource, NSEventType, NSWorkspace,
};
use objc2_foundation::{NSArray, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSURL};

use super::WryWebView;

define_class!(
  /// Offers the dragged files as copies, to any app.
  #[unsafe(super(NSObject))]
  #[thread_kind = MainThreadOnly]
  pub struct WryFileDragSource;

  unsafe impl NSObjectProtocol for WryFileDragSource {}

  unsafe impl NSDraggingSource for WryFileDragSource {
    #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
    fn source_operation_mask(
      &self,
      _session: &NSDraggingSession,
      _context: NSDraggingContext,
    ) -> NSDragOperation {
      NSDragOperation::Copy
    }
  }
);

thread_local! {
  /// The source of the drag in progress: AppKit doesn't keep it.
  static SOURCE: RefCell<Option<Retained<WryFileDragSource>>> = const { RefCell::new(None) };
}

/// Starts dragging `paths` from `view`, from the mouse event AppKit is handling: a press or
/// a drag with the left button.
pub(crate) fn start_file_drag(view: &WryWebView, paths: &[PathBuf]) -> crate::Result<()> {
  let mtm = MainThreadMarker::new().ok_or(crate::Error::NotMainThread)?;
  let event = NSApplication::sharedApplication(mtm)
    .currentEvent()
    .filter(|event| {
      matches!(
        event.r#type(),
        NSEventType::LeftMouseDown | NSEventType::LeftMouseDragged
      )
    })
    .ok_or_else(|| {
      crate::Error::Io(std::io::Error::other(
        "a drag starts only while the mouse button is held",
      ))
    })?;
  let location = view.convertPoint_fromView(event.locationInWindow(), None);
  let workspace = NSWorkspace::sharedWorkspace();
  let items: Vec<Retained<NSDraggingItem>> = paths
    .iter()
    .enumerate()
    .map(|(index, path)| {
      let path = NSString::from_str(&path.to_string_lossy());
      let url = NSURL::fileURLWithPath(&path);
      let item =
        NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), ProtocolObject::from_ref(&*url));
      // The file's own icon under the pointer, each further file a little offset.
      let offset = index as f64 * 4.0;
      let frame = NSRect::new(
        NSPoint::new(location.x - 16.0 + offset, location.y - 16.0 - offset),
        NSSize::new(32.0, 32.0),
      );
      let icon = workspace.iconForFile(&path);
      unsafe { item.setDraggingFrame_contents(frame, Some(icon.as_ref())) };
      item
    })
    .collect();
  if items.is_empty() {
    return Ok(());
  }
  let source: Retained<WryFileDragSource> =
    unsafe { msg_send![WryFileDragSource::alloc(mtm), init] };
  view.beginDraggingSessionWithItems_event_source(
    &NSArray::from_retained_slice(&items),
    &event,
    ProtocolObject::from_ref(&*source),
  );
  SOURCE.with(|kept| kept.replace(Some(source)));
  Ok(())
}
