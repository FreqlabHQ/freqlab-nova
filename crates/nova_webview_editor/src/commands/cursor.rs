#[cfg(target_os = "macos")]
use std::cell::Cell;

use serde_json::json;
use wxp::WxpCommandHandler;

/// Registers the native cursor bridge command.
///
/// The frontend stays CSS-driven: it sends a normalized `cursorIntent` derived from
/// `getComputedStyle(...).cursor`, and this bridge applies the closest native cursor
/// only on platforms that need it.
pub fn register_native_cursor_bridge_commands(command_handler: &WxpCommandHandler) {
    let bridge = CursorBridge::default();
    command_handler.register_sync("apply_native_cursor", move |ctx| {
        let cursor_intent = ctx
            .arg::<String>("cursorIntent")
            .map_err(|e| e.to_string())?;
        let reason = ctx.arg::<String>("reason").unwrap_or_default();
        let applied = bridge.apply(&cursor_intent, &reason);
        Ok::<_, String>(json!({ "ok": true, "applied": applied }))
    });
}

/// One editor's cursor bridge.
#[derive(Default)]
struct CursorBridge {
    #[cfg(target_os = "macos")]
    hidden: HiddenCursor,
}

impl CursorBridge {
    /// Sets the native cursor nearest to the CSS one. False where the platform shows the
    /// page's cursors itself.
    #[cfg(target_os = "macos")]
    fn apply(&self, cursor_intent: &str, reason: &str) -> bool {
        let applied = CursorIntent::from_wire(cursor_intent).apply(&self.hidden);
        log::debug!(
            "native cursor bridge: reason={reason} cursor_intent={cursor_intent} native={} \
             fidelity={}",
            applied.native,
            applied.fidelity,
        );
        true
    }

    #[cfg(not(target_os = "macos"))]
    fn apply(&self, cursor_intent: &str, reason: &str) -> bool {
        log::debug!(
            "native cursor bridge: skipped unsupported platform reason={reason} cursor_intent={cursor_intent}"
        );
        false
    }
}

/// Whether one editor's bridge has the cursor hidden (CSS `cursor: none`, usually during
/// a drag). The system counts hides for the whole process, so each editor keeps its own
/// and undoes only that: closing one editor must not show the cursor in the middle of
/// another's drag.
///
/// It lives in the editor's command and is dropped with it, which shows the cursor again:
/// a page torn down mid-drag never sends the intent that would have.
#[cfg(target_os = "macos")]
#[derive(Default)]
struct HiddenCursor(Cell<bool>);

#[cfg(target_os = "macos")]
impl HiddenCursor {
    /// Notes the cursor hidden. True when this editor hadn't hidden it yet, so the
    /// system is to be told.
    fn mark_hidden(&self) -> bool {
        !self.0.replace(true)
    }

    /// Notes the cursor shown. True when this editor had hidden it, so the system is to
    /// be told.
    fn mark_shown(&self) -> bool {
        self.0.replace(false)
    }

    fn hide(&self) {
        if self.mark_hidden() {
            objc2_app_kit::NSCursor::hide();
        }
    }

    fn show(&self) {
        if self.mark_shown() {
            objc2_app_kit::NSCursor::unhide();
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for HiddenCursor {
    fn drop(&mut self) {
        self.show();
    }
}

#[cfg(target_os = "macos")]
enum CursorIntent {
    Alias,
    AllScroll,
    Arrow,
    Cell,
    ColumnResize,
    ContextMenu,
    Copy,
    Crosshair,
    EdgeResize(ResizeEdge),
    Grab,
    Grabbing,
    Help,
    IBeam,
    Move,
    NoDrop,
    None,
    NotAllowed,
    PointingHand,
    RowResize,
    VerticalIBeam,
    Wait,
    ZoomIn,
    ZoomOut,
    Unknown,
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy)]
enum ResizeEdge {
    E,
    W,
    N,
    S,
    Ne,
    Nw,
    Se,
    Sw,
    Ew,
    Ns,
    Nesw,
    Nwse,
}

/// The native cursor set for an intent, and how close it is to the CSS one, for the log.
#[cfg(target_os = "macos")]
struct AppliedCursor {
    native: &'static str,
    fidelity: &'static str,
}

#[cfg(target_os = "macos")]
impl CursorIntent {
    fn from_wire(cursor_intent: &str) -> Self {
        match cursor_intent {
            "alias" => Self::Alias,
            "all-scroll" => Self::AllScroll,
            "arrow" => Self::Arrow,
            "cell" => Self::Cell,
            "col-resize" => Self::ColumnResize,
            "context-menu" => Self::ContextMenu,
            "copy" => Self::Copy,
            "crosshair" => Self::Crosshair,
            "e-resize" => Self::EdgeResize(ResizeEdge::E),
            "ew-resize" => Self::EdgeResize(ResizeEdge::Ew),
            "grab" => Self::Grab,
            "grabbing" => Self::Grabbing,
            "help" => Self::Help,
            "move" => Self::Move,
            "n-resize" => Self::EdgeResize(ResizeEdge::N),
            "ne-resize" => Self::EdgeResize(ResizeEdge::Ne),
            "nesw-resize" => Self::EdgeResize(ResizeEdge::Nesw),
            "no-drop" => Self::NoDrop,
            "none" => Self::None,
            "not-allowed" => Self::NotAllowed,
            "ns-resize" => Self::EdgeResize(ResizeEdge::Ns),
            "nw-resize" => Self::EdgeResize(ResizeEdge::Nw),
            "nwse-resize" => Self::EdgeResize(ResizeEdge::Nwse),
            "pointer" => Self::PointingHand,
            "progress" => Self::Wait,
            "row-resize" => Self::RowResize,
            "s-resize" => Self::EdgeResize(ResizeEdge::S),
            "se-resize" => Self::EdgeResize(ResizeEdge::Se),
            "sw-resize" => Self::EdgeResize(ResizeEdge::Sw),
            "text" => Self::IBeam,
            "vertical-text" => Self::VerticalIBeam,
            "w-resize" => Self::EdgeResize(ResizeEdge::W),
            "wait" => Self::Wait,
            "zoom-in" => Self::ZoomIn,
            "zoom-out" => Self::ZoomOut,
            _ => Self::Unknown,
        }
    }

    #[expect(
        deprecated,
        reason = "the cursors that replace these need macOS 15; Nova's floor is macOS 11"
    )]
    fn apply(&self, hidden: &HiddenCursor) -> AppliedCursor {
        use objc2::sel;
        use objc2_app_kit::NSCursor;

        if !matches!(self, Self::None) {
            hidden.show();
        }

        match self {
            Self::Alias => set_cursor("drag-link", "good-semantic-fallback", || {
                NSCursor::dragLinkCursor().set();
            }),
            Self::AllScroll => unsupported_cursor(),
            Self::Arrow => set_cursor("arrow", "exact", || {
                NSCursor::arrowCursor().set();
            }),
            Self::Cell => unsupported_cursor(),
            Self::ColumnResize => set_cursor("resize-left-right", "good-semantic-fallback", || {
                NSCursor::resizeLeftRightCursor().set();
            }),
            Self::ContextMenu => set_cursor("contextual-menu", "exact", || {
                NSCursor::contextualMenuCursor().set();
            }),
            Self::Copy => set_cursor("drag-copy", "good-semantic-fallback", || {
                NSCursor::dragCopyCursor().set();
            }),
            Self::Crosshair => set_cursor("crosshair", "exact", || {
                NSCursor::crosshairCursor().set();
            }),
            Self::EdgeResize(edge) => apply_edge_resize_cursor(*edge),
            Self::Grab => set_cursor("open-hand", "exact", || {
                NSCursor::openHandCursor().set();
            }),
            Self::Grabbing => set_cursor("closed-hand", "exact", || {
                NSCursor::closedHandCursor().set();
            }),
            Self::Help => unsupported_cursor(),
            Self::IBeam => set_cursor("ibeam", "exact", || {
                NSCursor::IBeamCursor().set();
            }),
            Self::Move => set_cursor("open-hand", "visual-fallback", || {
                NSCursor::openHandCursor().set();
            }),
            Self::NoDrop | Self::NotAllowed => {
                set_cursor("operation-not-allowed", "good-semantic-fallback", || {
                    NSCursor::operationNotAllowedCursor().set();
                })
            }
            Self::None => {
                hidden.hide();
                AppliedCursor {
                    native: "hidden",
                    fidelity: "exact",
                }
            }
            Self::PointingHand => set_cursor("pointing-hand", "exact", || {
                NSCursor::pointingHandCursor().set();
            }),
            Self::RowResize => set_cursor("resize-up-down", "good-semantic-fallback", || {
                NSCursor::resizeUpDownCursor().set();
            }),
            Self::VerticalIBeam => set_cursor("vertical-ibeam", "exact", || {
                NSCursor::IBeamCursorForVerticalLayout().set();
            }),
            Self::Wait => unsupported_cursor(),
            Self::ZoomIn => apply_if_class_method_exists(sel!(zoomInCursor), "zoom-in", || {
                NSCursor::zoomInCursor().set();
            }),
            Self::ZoomOut => apply_if_class_method_exists(sel!(zoomOutCursor), "zoom-out", || {
                NSCursor::zoomOutCursor().set();
            }),
            Self::Unknown => unsupported_cursor(),
        }
    }
}

#[cfg(target_os = "macos")]
fn unsupported_cursor() -> AppliedCursor {
    objc2_app_kit::NSCursor::arrowCursor().set();
    AppliedCursor {
        native: "arrow",
        fidelity: "arrow-fallback",
    }
}

#[cfg(target_os = "macos")]
fn set_cursor(native: &'static str, fidelity: &'static str, apply: impl FnOnce()) -> AppliedCursor {
    apply();
    AppliedCursor { native, fidelity }
}

#[cfg(target_os = "macos")]
fn class_method_exists(selector: objc2::runtime::Sel) -> bool {
    objc2::runtime::AnyClass::get(c"NSCursor")
        .and_then(|class| class.class_method(selector))
        .is_some()
}

#[cfg(target_os = "macos")]
fn apply_if_class_method_exists(
    selector: objc2::runtime::Sel,
    native: &'static str,
    apply: impl FnOnce(),
) -> AppliedCursor {
    if !class_method_exists(selector) {
        return unsupported_cursor();
    }
    apply();
    AppliedCursor {
        native,
        fidelity: "exact",
    }
}

#[cfg(target_os = "macos")]
#[expect(
    deprecated,
    reason = "the fallback for macOS before 15 uses the cursors it deprecated"
)]
fn apply_edge_resize_cursor(edge: ResizeEdge) -> AppliedCursor {
    use objc2::sel;
    use objc2_app_kit::{NSCursor, NSCursorFrameResizeDirections, NSCursorFrameResizePosition};

    // The frame-resize cursor API (macOS 15) is newer than Nova's macOS 11 floor, so it is
    // used only where the selector exists; older systems get the fallback cursors.
    if class_method_exists(sel!(frameResizeCursorFromPosition:inDirections:)) {
        let position = match edge {
            ResizeEdge::E => NSCursorFrameResizePosition::Right,
            ResizeEdge::W => NSCursorFrameResizePosition::Left,
            ResizeEdge::N => NSCursorFrameResizePosition::Top,
            ResizeEdge::S => NSCursorFrameResizePosition::Bottom,
            ResizeEdge::Ne => NSCursorFrameResizePosition::TopRight,
            ResizeEdge::Nw => NSCursorFrameResizePosition::TopLeft,
            ResizeEdge::Se => NSCursorFrameResizePosition::BottomRight,
            ResizeEdge::Sw => NSCursorFrameResizePosition::BottomLeft,
            ResizeEdge::Ew => NSCursorFrameResizePosition::Right,
            ResizeEdge::Ns => NSCursorFrameResizePosition::Bottom,
            ResizeEdge::Nesw => NSCursorFrameResizePosition::TopRight,
            ResizeEdge::Nwse => NSCursorFrameResizePosition::BottomRight,
        };
        NSCursor::frameResizeCursorFromPosition_inDirections(
            position,
            NSCursorFrameResizeDirections::All,
        )
        .set();
        return AppliedCursor {
            native: "frame-resize",
            fidelity: "exact",
        };
    }

    match edge {
        ResizeEdge::E => set_cursor("resize-right", "good-semantic-fallback", || {
            NSCursor::resizeRightCursor().set();
        }),
        ResizeEdge::W => set_cursor("resize-left", "good-semantic-fallback", || {
            NSCursor::resizeLeftCursor().set();
        }),
        ResizeEdge::N => set_cursor("resize-up", "good-semantic-fallback", || {
            NSCursor::resizeUpCursor().set();
        }),
        ResizeEdge::S => set_cursor("resize-down", "good-semantic-fallback", || {
            NSCursor::resizeDownCursor().set();
        }),
        ResizeEdge::Ew => set_cursor("resize-left-right", "good-semantic-fallback", || {
            NSCursor::resizeLeftRightCursor().set();
        }),
        ResizeEdge::Ns => set_cursor("resize-up-down", "good-semantic-fallback", || {
            NSCursor::resizeUpDownCursor().set();
        }),
        ResizeEdge::Ne
        | ResizeEdge::Nw
        | ResizeEdge::Se
        | ResizeEdge::Sw
        | ResizeEdge::Nesw
        | ResizeEdge::Nwse => unsupported_cursor(),
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::HiddenCursor;

    #[test]
    fn each_editor_shows_only_the_cursor_it_hid() {
        let (dragging, closing) = (HiddenCursor::default(), HiddenCursor::default());
        assert!(dragging.mark_hidden());
        assert!(!dragging.mark_hidden(), "hidden once, however often asked");
        // Another editor closes, or sets a cursor, during the drag: it hid nothing, so
        // it shows nothing.
        assert!(!closing.mark_shown());
        assert!(dragging.mark_shown(), "the drag's own editor still can");
        assert!(!dragging.mark_shown());
    }
}
