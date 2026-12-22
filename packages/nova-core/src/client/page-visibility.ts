// Whether the system shows the editor's page: it is hidden while its window is covered,
// minimised or on another Space (`document.visibilityState`). One listener serves the
// client: while hidden, the page asks for no signals, and the plugin holds its parameter
// changes until the page shows.
import type { PluginCalls } from "./calls";
import type { HiddenParams } from "./types";

export type PageVisibility = {
  visible: () => boolean;
  /** Calls `listener` each time the page shows or hides; returns the function that stops. */
  onChange: (listener: (visible: boolean) => void) => () => void;
  dispose: () => void;
};

export function createPageVisibility(): PageVisibility {
  const doc = typeof document === "undefined" ? undefined : document;
  const listeners = new Set<(visible: boolean) => void>();
  const visible = () => doc?.visibilityState !== "hidden";
  const changed = () => {
    const now = visible();
    for (const listener of listeners) listener(now);
  };
  doc?.addEventListener("visibilitychange", changed);
  return {
    visible,
    onChange(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    dispose() {
      doc?.removeEventListener("visibilitychange", changed);
      listeners.clear();
    },
  };
}

/**
 * Asks the plugin to hold parameter changes while the page is hidden and to send the
 * latest value of each at once when it shows (`hiddenParams: "hold"`, the default). A
 * covered editor under automation otherwise lays out and paints every value. Messages,
 * state loads and everything else keep flowing. `"live"` keeps every push.
 */
export function createParamHold(options: { page: PageVisibility; calls: PluginCalls; hiddenParams: HiddenParams }): {
  connect: () => void;
  dispose: () => void;
} {
  const { page, calls, hiddenParams } = options;
  let connected = false;
  const send = (visible: boolean) => {
    if (connected && hiddenParams === "hold") void calls.notify("nova.params.hold", { hold: !visible });
  };
  const stop = page.onChange(send);
  return {
    // The plugin starts every page unheld (`nova.hello`): one that connects hidden says so.
    connect() {
      connected = true;
      if (!page.visible()) send(false);
    },
    dispose() {
      connected = false;
      stop();
    },
  };
}
