import type { NativeCursorIntent, FrontendRuntime } from "./runtime";

/** An installed native cursor bridge. */
export type NativeCursorBridge = {
  /** Stops following the pointer. */
  dispose: () => void;
  /** Sets the cursor again for the element under the pointer, after the page changed it. */
  refresh: (reason?: string) => void;
};

/** What `installNativeCursorBridge` needs. */
export type NativeCursorBridgeOptions = {
  runtime: FrontendRuntime;
  /** Hears why the runtime context couldn't be read; nothing is installed then. */
  onError?: (error: unknown) => void;
};

/**
 * Has the plugin set the native cursor for the CSS cursor under the pointer, in hosts
 * that don't show a WebView's own. The plugin decides which (`nativeCursorBridge` in
 * `runtime.getFrontendRuntimeContext()`); elsewhere nothing is installed. The answer
 * arrives later: `dispose` before it leaves nothing installed, and `refresh` does nothing
 * until then.
 */
export function installNativeCursorBridge({ runtime, onError }: NativeCursorBridgeOptions): NativeCursorBridge {
  let listening: NativeCursorBridge | undefined;
  let disposed = false;
  runtime.getFrontendRuntimeContext().then(
    (context) => {
      if (!disposed && context.nativeCursorBridge) listening = listenForCursors(runtime);
    },
    (error: unknown) => onError?.(error),
  );
  return {
    dispose: () => {
      disposed = true;
      listening?.dispose();
      listening = undefined;
    },
    refresh: (reason) => listening?.refresh(reason),
  };
}

/** Follows the pointer from now until disposed. */
function listenForCursors(runtime: FrontendRuntime): NativeCursorBridge {
  let lastCssCursor = "";
  let lastPointer: { clientX: number; clientY: number } | undefined;

  const applyNativeCursor = (cursorIntent: NativeCursorIntent, reason: string): void => {
    // A cursor the plugin couldn't set stays as it was until the next change.
    void runtime.applyNativeCursor(cursorIntent, reason).catch(() => undefined);
  };

  const applyCursorAtPoint = (clientX: number, clientY: number, reason: string): void => {
    const hitElement = document.elementFromPoint(clientX, clientY);
    const hitCursor = hitElement ? window.getComputedStyle(hitElement).cursor : "none";
    if (hitCursor === lastCssCursor) {
      return;
    }
    lastCssCursor = hitCursor;
    applyNativeCursor(nativeCursorIntentFromCss(hitCursor), reason);
  };

  const handlePointerCursor: EventListener = (event): void => {
    if (!(event instanceof MouseEvent)) {
      return;
    }
    lastPointer = {
      clientX: event.clientX,
      clientY: event.clientY,
    };
    applyCursorAtPoint(event.clientX, event.clientY, `css-change:${event.type}`);
  };

  const resetNativeCursor = (reason: string): void => {
    lastCssCursor = "auto";
    applyNativeCursor("arrow", reason);
  };
  const handleDocumentMouseLeave = () => resetNativeCursor("document-mouseleave");
  const handleWindowBlur = () => resetNativeCursor("window-blur");
  const handlePageHide = () => resetNativeCursor("pagehide");
  const handlePointerCancel = () => resetNativeCursor("pointercancel");

  for (const type of ["pointerover", "pointermove", "pointerout"]) {
    document.addEventListener(type, handlePointerCursor, {
      capture: true,
    });
  }

  document.addEventListener("mouseleave", handleDocumentMouseLeave, {
    capture: true,
  });
  window.addEventListener("blur", handleWindowBlur);
  window.addEventListener("pagehide", handlePageHide);
  window.addEventListener("pointercancel", handlePointerCancel);

  return {
    dispose: () => {
      for (const type of ["pointerover", "pointermove", "pointerout"]) {
        document.removeEventListener(type, handlePointerCursor, {
          capture: true,
        });
      }
      document.removeEventListener("mouseleave", handleDocumentMouseLeave, {
        capture: true,
      });
      window.removeEventListener("blur", handleWindowBlur);
      window.removeEventListener("pagehide", handlePageHide);
      window.removeEventListener("pointercancel", handlePointerCancel);
      resetNativeCursor("dispose");
    },
    refresh: (reason = "manual-refresh") => {
      if (lastPointer) {
        applyCursorAtPoint(lastPointer.clientX, lastPointer.clientY, reason);
      }
    },
  };
}

function nativeCursorIntentFromCss(cssCursor: string): NativeCursorIntent {
  switch (cssCursor) {
    case "auto":
    case "default":
      return "arrow";
    case "alias":
    case "all-scroll":
    case "cell":
    case "col-resize":
    case "context-menu":
    case "copy":
    case "crosshair":
    case "e-resize":
    case "ew-resize":
    case "grab":
    case "grabbing":
    case "help":
    case "move":
    case "n-resize":
    case "ne-resize":
    case "nesw-resize":
    case "no-drop":
    case "none":
    case "not-allowed":
    case "ns-resize":
    case "nw-resize":
    case "nwse-resize":
    case "pointer":
    case "progress":
    case "row-resize":
    case "s-resize":
    case "se-resize":
    case "sw-resize":
    case "text":
    case "vertical-text":
    case "w-resize":
    case "wait":
    case "zoom-in":
    case "zoom-out":
      return cssCursor;
    default:
      return "unsupported";
  }
}
