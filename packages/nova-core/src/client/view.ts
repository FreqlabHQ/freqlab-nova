// The editor window: its size and the user's zoom.
import type { FrontendRuntime } from "@freqlab/nova-frontend-runtime";
import type { StoreApi } from "zustand/vanilla";

import type { PluginCalls } from "./calls";
import type { NovaClient, NovaState } from "./types";

const MIN_USER_SCALE = 0.5;
const MAX_USER_SCALE = 3;

export type EditorView = Pick<NovaClient, "requestResize" | "setUserScale">;

/** Zooms the page by the user's scale (CSS `zoom` on the root, which WebKit and WebView2
 * honour); 1 clears it. */
export function applyZoom(scale: number): void {
  if (typeof document === "undefined") return;
  document.documentElement.style.setProperty("zoom", scale === 1 ? "" : String(scale));
}

export function createEditorView(store: StoreApi<NovaState>, runtime: FrontendRuntime, calls: PluginCalls): EditorView {
  return {
    async requestResize(width, height) {
      await runtime.requestGuiResize({ width, height });
    },
    async setUserScale(scale) {
      const next = Math.min(MAX_USER_SCALE, Math.max(MIN_USER_SCALE, Number.isFinite(scale) ? scale : 1));
      const previous = store.getState().userScale;
      if (next === previous) return;
      store.setState({ userScale: next });
      applyZoom(next);
      // The page is zoomed either way; the saved scale and the window size follow when the
      // host takes them.
      await calls.notify("nova.window.setUserScale", { scale: next });
      if (typeof window !== "undefined" && window.innerWidth > 0) {
        const ratio = next / previous;
        await calls.settle(
          "resize for the user scale",
          runtime.requestGuiResize({
            width: Math.round(window.innerWidth * ratio),
            height: Math.round(window.innerHeight * ratio),
          }),
        );
      }
    },
  };
}
