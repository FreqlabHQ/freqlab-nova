//! WebView bounds from logical sizes: logical on macOS, iOS and Windows, where the
//! WebView lays out in points; physical on Linux.

use nova_gui_host::DpiConverter;
use wxp::dpi::{LogicalPosition, LogicalSize, Size};

const USES_LOGICAL: bool = cfg!(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows"
));

/// Bounds as wxp's `Rect`, for code that posts to a `WebViewDispatch` directly.
pub(crate) fn webview_rect(dpi: &DpiConverter, size: LogicalSize<f64>) -> wxp::Rect {
    wxp::Rect {
        position: LogicalPosition::new(0, 0).into(),
        size: if USES_LOGICAL {
            Size::Logical(size)
        } else {
            Size::Physical(size.to_physical::<f64>(dpi.scale()).cast())
        },
    }
}

/// Bounds in the form the WebView backend takes on this platform.
pub(crate) fn webview_bounds(
    dpi: &DpiConverter,
    size: LogicalSize<f64>,
) -> nova_webview::WebViewBounds {
    if USES_LOGICAL {
        nova_webview::WebViewBounds::Logical {
            width: size.width,
            height: size.height,
        }
    } else {
        let physical = size.to_physical::<u32>(dpi.scale());
        nova_webview::WebViewBounds::Physical {
            width: physical.width,
            height: physical.height,
        }
    }
}
