// [Freqlab Nova] Shows a WKWebView once its page has painted.
//
// A WKWebView draws WebKit's default page background (white, or dark grey in dark mode)
// until its page first paints, which with a script-built page (React, say) comes after the
// page has loaded. With a background colour set, the WebView starts transparent (alpha,
// not `hidden`, so WebKit still treats the page as visible and renders it) over its
// container's layer of that colour, and this handler makes it opaque when the page reports
// its first contentful paint, or one second after the load event for a page that never
// draws text, an image or a canvas.

use objc2::{
  define_class, msg_send,
  rc::{Retained, Weak},
  runtime::{NSObject, ProtocolObject},
  DeclaredClass, MainThreadOnly, Message,
};
use objc2_foundation::{MainThreadMarker, NSObjectProtocol, NSString};
use objc2_web_kit::{
  WKScriptMessage, WKScriptMessageHandler, WKUserContentController, WKUserScript,
  WKUserScriptInjectionTime, WKWebView,
};

pub const FIRST_PAINT_MESSAGE_HANDLER_NAME: &str = "novaFirstPaint";

/// Posts once: at the first contentful paint, or a second after `load` without one.
const FIRST_PAINT_SCRIPT: &str = r#"(() => {
  let sent = false;
  const send = () => {
    if (sent) return;
    sent = true;
    window.webkit?.messageHandlers?.novaFirstPaint?.postMessage(0);
  };
  try {
    new PerformanceObserver(send).observe({ type: "paint", buffered: true });
  } catch {
    send();
  }
  addEventListener("load", () => setTimeout(send, 1000));
})();"#;

pub struct FirstPaintHandlerIvars {
  web_view: Weak<WKWebView>,
}

define_class!(
  #[unsafe(super(NSObject))]
  #[thread_kind = MainThreadOnly]
  #[ivars = FirstPaintHandlerIvars]
  pub struct FirstPaintHandler;

  unsafe impl NSObjectProtocol for FirstPaintHandler {}

  unsafe impl WKScriptMessageHandler for FirstPaintHandler {
    #[unsafe(method(userContentController:didReceiveScriptMessage:))]
    fn did_receive(&self, _controller: &WKUserContentController, _message: &WKScriptMessage) {
      if let Some(web_view) = self.ivars().web_view.load() {
        web_view.setAlphaValue(1.0);
      }
    }
  }
);

impl FirstPaintHandler {
  /// Makes `web_view` transparent and registers the script and handler that make it
  /// opaque again. [`Self::unregister`] removes the handler (the controller retains it).
  pub fn register(
    web_view: &WKWebView,
    controller: &WKUserContentController,
    mtm: MainThreadMarker,
  ) -> Retained<Self> {
    let handler = mtm.alloc::<Self>().set_ivars(FirstPaintHandlerIvars {
      web_view: Weak::from_retained(&web_view.retain()),
    });
    // SAFETY: NSObject's designated initializer, on an allocation with its ivars set.
    let handler: Retained<Self> = unsafe { msg_send![super(handler), init] };
    // SAFETY: plain WebKit calls on the main thread with live objects.
    unsafe {
      let script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
        WKUserScript::alloc(mtm),
        &NSString::from_str(FIRST_PAINT_SCRIPT),
        WKUserScriptInjectionTime::AtDocumentStart,
        true,
      );
      controller.addUserScript(&script);
      controller.addScriptMessageHandler_name(
        ProtocolObject::from_ref(&*handler),
        &NSString::from_str(FIRST_PAINT_MESSAGE_HANDLER_NAME),
      );
      web_view.setAlphaValue(0.0);
    }
    handler
  }

  pub fn unregister(controller: &WKUserContentController) {
    // SAFETY: removing a handler by name on the main thread; WebKit ignores a missing one.
    unsafe {
      controller
        .removeScriptMessageHandlerForName(&NSString::from_str(FIRST_PAINT_MESSAGE_HANDLER_NAME));
    }
  }
}
