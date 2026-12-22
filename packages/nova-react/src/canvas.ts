// A 2D canvas whose drawing buffer follows its size on screen.
import { type RefObject, useCallback, useLayoutEffect, useRef } from "react";

/** What `useFittedCanvas` returns: the canvas's ref, and `fit` to call before drawing. */
export type FittedCanvas = {
  /** For the `<canvas>`. */
  ref: RefObject<HTMLCanvasElement | null>;
  /**
   * Call at the start of a draw: sizes the drawing buffer to the canvas's size on screen
   * in device pixels (which clears it) when that has changed, and returns the canvas, or
   * `undefined` before it is mounted. Draw in `canvas.width` by `canvas.height`.
   */
  fit: () => HTMLCanvasElement | undefined;
};

/**
 * A canvas for drawing in a frame callback. Its size on screen is measured when it
 * changes, not on every frame: reading `clientWidth` in a frame callback forces layout.
 */
export function useFittedCanvas(): FittedCanvas {
  const ref = useRef<HTMLCanvasElement>(null);
  // In CSS pixels.
  const size = useRef({ width: 0, height: 0 });
  useLayoutEffect(() => {
    const element = ref.current;
    if (!element) return;
    const measure = () => {
      size.current = { width: element.clientWidth, height: element.clientHeight };
    };
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  }, []);
  const fit = useCallback(() => {
    const element = ref.current;
    if (!element) return undefined;
    const ratio = window.devicePixelRatio || 1;
    const width = Math.max(1, Math.round(size.current.width * ratio));
    const height = Math.max(1, Math.round(size.current.height * ratio));
    if (element.width !== width || element.height !== height) {
      element.width = width;
      element.height = height;
    }
    return element;
  }, []);
  return { ref, fit };
}
