import { createResizeController } from "./resize-controller";
import type { FrontendRuntime } from "./runtime";

/** An installed resize grip. */
export type ResizeBridge = {
  /** Removes the grip's listeners and cancels a drag under way. */
  dispose: () => void;
};

/** What `installResizeBridge` needs. */
export type ResizeBridgeOptions = {
  runtime: FrontendRuntime;
  /** The element the user drags to resize the plugin's window. */
  resizeGrip: HTMLElement;
  /** Called as a drag ends, to give the keyboard back to the host (`installHostKeyRouting`). */
  restoreHostFocus?: (target?: EventTarget | null) => void;
};

/**
 * Makes `resizeGrip` resize the plugin's window as the user drags it.
 *
 * The drag follows the pointer anywhere on the screen (the grip captures it), and each
 * size goes to the host through `runtime`; the host may give the window another.
 */
export function installResizeBridge({ runtime, resizeGrip, restoreHostFocus }: ResizeBridgeOptions): ResizeBridge {
  const controller = createResizeController(runtime);
  let pointerId: number | undefined;
  let resizeDragSeq = 0;

  const handlePointerDown = (event: PointerEvent) => {
    pointerId = event.pointerId;
    controller.begin({
      dragId: ++resizeDragSeq,
      width: window.innerWidth,
      height: window.innerHeight,
      screenX: event.screenX,
      screenY: event.screenY,
    });
    resizeGrip.setPointerCapture(event.pointerId);
    event.preventDefault();
  };

  const handlePointerMove = (event: PointerEvent) => {
    if (pointerId !== event.pointerId) {
      return;
    }
    controller.move({
      screenX: event.screenX,
      screenY: event.screenY,
    });
    event.preventDefault();
  };

  const finishResize = (event: PointerEvent) => {
    if (pointerId !== event.pointerId) {
      return;
    }
    pointerId = undefined;
    controller.move({
      screenX: event.screenX,
      screenY: event.screenY,
    });
    controller.end();
    restoreHostFocus?.(event.target);
  };

  const cancelResize = (event: PointerEvent) => {
    if (pointerId !== event.pointerId) {
      return;
    }
    pointerId = undefined;
    controller.cancel();
    restoreHostFocus?.(event.target);
  };

  resizeGrip.addEventListener("pointerdown", handlePointerDown);
  window.addEventListener("pointermove", handlePointerMove);
  window.addEventListener("pointerup", finishResize);
  window.addEventListener("pointercancel", cancelResize);

  return {
    dispose() {
      resizeGrip.removeEventListener("pointerdown", handlePointerDown);
      window.removeEventListener("pointermove", handlePointerMove);
      window.removeEventListener("pointerup", finishResize);
      window.removeEventListener("pointercancel", cancelResize);
      controller.cancel();
    },
  };
}
