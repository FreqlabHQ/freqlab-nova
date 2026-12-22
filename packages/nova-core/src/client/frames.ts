// One requestAnimationFrame loop for every frame callback. It sleeps while nothing moves
// (no callback asked for another frame and nothing new arrived), and while the host has
// the editor hidden.
import type { StoreApi } from "zustand/vanilla";

import { failureReporter } from "../report";
import type { FrameCallback, Frameloop, NovaState } from "./types";

export type FrameLoop = {
  add: (callback: FrameCallback) => () => void;
  /** Runs the callbacks at the next display frame, and tells `onWake` listeners. */
  wake: () => void;
  onWake: (listener: () => void) => () => void;
  dispose: () => void;
};

/** What wakes the loop besides `wake`: input on the page. */
const INPUT_EVENTS = ["pointerdown", "pointermove", "pointerup", "wheel", "keydown", "keyup"] as const;

export function createFrameLoop(store: StoreApi<NovaState>, frameloop: Frameloop = "demand"): FrameLoop {
  const callbacks = new Set<FrameCallback>();
  const wakeListeners = new Set<() => void>();
  const reportThrow = failureReporter("an animation frame callback");
  const reportWakeThrow = failureReporter("a frame request listener");
  let handle = 0;
  let lastFrame = 0;

  const stop = () => {
    if (handle) cancelAnimationFrame(handle);
    handle = 0;
    // The time asleep or hidden isn't a frame's length.
    lastFrame = 0;
  };
  const run = (time: number) => {
    handle = 0;
    const delta = lastFrame ? Math.max(0, time - lastFrame) / 1000 : 0;
    lastFrame = time;
    let more = frameloop === "always";
    for (const callback of callbacks) {
      try {
        if (callback(time, delta) === true) more = true;
      } catch (error) {
        reportThrow(callback, error);
      }
    }
    // A callback that woke the loop (an edit from a frame callback) already scheduled.
    if (more) schedule();
    else if (!handle) lastFrame = 0;
  };
  const schedule = () => {
    if (handle || callbacks.size === 0 || !store.getState().visible) return;
    if (typeof requestAnimationFrame !== "function") return;
    handle = requestAnimationFrame(run);
  };
  const wake = () => {
    if (!store.getState().visible) return;
    schedule();
    for (const listener of wakeListeners) {
      try {
        listener();
      } catch (error) {
        reportWakeThrow(listener, error);
      }
    }
  };

  // Parameters, plugin data and the rest of the store: a change may move what a callback
  // draws. Visibility starts and stops the loop.
  const unsubscribe = store.subscribe((state, previous) => {
    if (state.visible) wake();
    else if (previous.visible) stop();
  });
  const onInput = () => wake();
  const target = typeof window === "undefined" ? undefined : window;
  for (const event of INPUT_EVENTS) target?.addEventListener(event, onInput, { capture: true, passive: true });

  return {
    add(callback) {
      callbacks.add(callback);
      schedule();
      return () => {
        callbacks.delete(callback);
        if (callbacks.size === 0) stop();
      };
    },
    wake,
    onWake(listener) {
      wakeListeners.add(listener);
      return () => wakeListeners.delete(listener);
    },
    dispose() {
      stop();
      callbacks.clear();
      wakeListeners.clear();
      unsubscribe();
      for (const event of INPUT_EVENTS) target?.removeEventListener(event, onInput, { capture: true });
    },
  };
}
