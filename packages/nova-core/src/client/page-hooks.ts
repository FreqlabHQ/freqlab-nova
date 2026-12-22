// What the plugin gives the page through globals: its answer to `nova.hello`, set before
// the page's scripts run, and the two functions it calls (through evaluateJavaScript):
// signal batches and the editor's visibility. A page has one of each, so every client on
// the page listens through this module rather than owning the globals.
import type { SignalEncoding } from "../signals";
import type { HelloResponse } from "../types";

declare global {
  interface Window {
    /** The plugin's answer to `nova.hello` as the WebView was built, set before any of
     * the page's scripts run. */
    __novaInitialData?: HelloResponse;
    /** Called by the plugin with each signal batch. */
    __novaSignals?: (encoding: string, payload: unknown) => void;
    /** Called by the plugin when the host shows or hides the editor. */
    __novaEditorVisibility?: (visible: boolean) => void;
  }
}

export type PluginListener = {
  signals: (encoding: SignalEncoding, payload: unknown) => void;
  visibility: (visible: boolean) => void;
};

const listeners = new Set<PluginListener>();

/** Delivers the plugin's calls to `listener` until the returned function is called. The
 * globals exist while at least one client listens. */
export function listenToPlugin(listener: PluginListener): () => void {
  if (listeners.size === 0) {
    window.__novaSignals = (encoding, payload) => {
      for (const each of listeners) each.signals(encoding as SignalEncoding, payload);
    };
    window.__novaEditorVisibility = (visible) => {
      for (const each of listeners) each.visibility(visible);
    };
  }
  listeners.add(listener);
  return () => {
    if (!listeners.delete(listener) || listeners.size > 0) return;
    delete window.__novaSignals;
    delete window.__novaEditorVisibility;
  };
}

/** The plugin's `nova.hello` answer from before the page loaded, if it gave one: what the
 * first render shows, before the page's own hello returns. */
export function initialData(): HelloResponse | undefined {
  return typeof window === "undefined" ? undefined : window.__novaInitialData;
}
