// Which signals the plugin streams: the union of what components retain and the always-on
// set, sent once the editor is connected and again (debounced) whenever it changes. A
// hidden page (its window covered, minimised or on another Space) asks for none: its
// animation frames stop, so nothing would draw them. When the page or the editor shows
// again, the frames held from before are dropped.
import type { FrontendRuntime } from "@freqlab/nova-frontend-runtime";
import type { StoreApi } from "zustand/vanilla";

import type { SignalBuffer, SignalRegistry } from "../signals";
import type { GeneratedBindings } from "../types";
import type { PluginCalls } from "./calls";
import type { PageVisibility } from "./page-visibility";
import type { NovaState } from "./types";

/** Long enough to gather the signals a view retains as it mounts into one request. */
const RESUBSCRIBE_DELAY_MS = 16;

export type SignalSubscription = {
  signal: (key: string) => SignalBuffer;
  retain: (key: string) => () => void;
  /** Replaces the always-on set and sends the subscription. */
  setAlwaysOn: (keys: readonly string[]) => Promise<void>;
  /** Marks the editor connected and sends the first subscription. */
  connect: () => Promise<void>;
  dispose: () => void;
};

export function createSignalSubscription(options: {
  bindings: GeneratedBindings;
  signals: SignalRegistry;
  store: StoreApi<NovaState>;
  runtime: FrontendRuntime;
  calls: PluginCalls;
  page: PageVisibility;
  alwaysOn: readonly string[];
}): SignalSubscription {
  const { bindings, signals, store, runtime, calls, page } = options;
  let alwaysOn = new Set(options.alwaysOn);
  const retained = new Map<string, number>();
  let subscribed = "";
  let connected = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const warnedUndeclared = new Set<string>();

  const push = async () => {
    if (!connected) return;
    const keys = page.visible() ? [...new Set([...alwaysOn, ...retained.keys()])].sort() : [];
    const signature = keys.join("|");
    if (signature === subscribed) return;
    for (const key of keys) signals.get(key);
    const response = await runtime.invoke<{ encoding: string }>("nova.signals.subscribe", { signals: keys });
    // Recorded only once the plugin took it: a failed request is retried on the next change
    // instead of being taken as already sent.
    subscribed = signature;
    store.setState({ encoding: response.encoding });
  };
  const send = () => void calls.settle("nova.signals.subscribe", push());
  const schedule = () => {
    if (timer !== undefined) clearTimeout(timer);
    timer = setTimeout(() => {
      timer = undefined;
      send();
    }, RESUBSCRIBE_DELAY_MS);
  };
  // At once rather than debounced: a hidden page's timers are throttled.
  const stopFollowingPage = page.onChange((visible) => {
    if (visible) signals.forget();
    send();
  });
  // The plugin pauses analysis while the host hides the editor.
  const stopFollowingEditor = store.subscribe((state, previous) => {
    if (state.visible && !previous.visible) signals.forget();
  });
  const signal = (key: string) => {
    if (!(key in bindings.signals) && !warnedUndeclared.has(key)) {
      warnedUndeclared.add(key);
      console.warn(
        `[nova] signal "${key}" isn't declared in plugin.toml ([[signal]] id = "${key}"); it will never receive data`,
      );
    }
    return signals.get(key);
  };

  return {
    signal,
    retain(key) {
      signal(key);
      retained.set(key, (retained.get(key) ?? 0) + 1);
      schedule();
      let released = false;
      return () => {
        if (released) return;
        released = true;
        const count = (retained.get(key) ?? 1) - 1;
        if (count <= 0) retained.delete(key);
        else retained.set(key, count);
        schedule();
      };
    },
    async setAlwaysOn(keys) {
      alwaysOn = new Set(keys);
      await push();
    },
    async connect() {
      connected = true;
      await push();
    },
    dispose() {
      if (timer !== undefined) clearTimeout(timer);
      stopFollowingPage();
      stopFollowingEditor();
      connected = false;
      void calls.notify("nova.signals.unsubscribe");
    },
  };
}
