import { describe, expect, it, vi } from "vitest";

import { defaultRedraw, drawMode, frameLoop, invalidateOnChanges } from "../src/drawing";

describe("the canvas's frame loop", () => {
  it("stops while the canvas isn't shown, whatever the mode", () => {
    expect(frameLoop(false, "full")).toBe("never");
    expect(frameLoop(false, "still")).toBe("never");
  });

  it("draws every frame, or on demand in the still mode", () => {
    expect(frameLoop(true, "full")).toBe("always");
    expect(frameLoop(true, "reduced")).toBe("always");
    expect(frameLoop(true, "still")).toBe("demand");
  });

  it("draws on demand in every mode for a scene that redraws on changes", () => {
    expect(frameLoop(true, "full", "changes")).toBe("demand");
    expect(frameLoop(true, "reduced", "changes")).toBe("demand");
    expect(frameLoop(false, "full", "changes")).toBe("never");
  });
});

describe("a canvas drawing on demand", () => {
  type Shown = { params: object; visible: boolean };

  /** The parts of a client a canvas watches: a store the test can set, and the frame
   * loop's wake listeners, which the test wakes. */
  function client() {
    let state: Shown = { params: {}, visible: true };
    const listeners = new Set<(state: Shown, previous: Shown) => void>();
    const wakeListeners = new Set<() => void>();
    const store = {
      subscribe(listener: (state: Shown, previous: Shown) => void) {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
      setState(next: Partial<Shown>) {
        const previous = state;
        state = { ...state, ...next };
        for (const listener of listeners) listener(state, previous);
      },
    };
    const onFrameRequest = (listener: () => void) => {
      wakeListeners.add(listener);
      return () => wakeListeners.delete(listener);
    };
    const wake = () => {
      for (const listener of wakeListeners) listener();
    };
    const nova = { store, onFrameRequest } as unknown as Parameters<typeof invalidateOnChanges>[0];
    return { client: nova, store, wake };
  }

  it("asks for a frame whenever the client's frame loop wakes, until stopped", () => {
    const { client: nova, wake } = client();
    const invalidate = vi.fn();
    const stop = invalidateOnChanges(nova, invalidate, { signals: true });
    wake();
    wake();
    expect(invalidate).toHaveBeenCalledTimes(2);
    stop();
    wake();
    expect(invalidate).toHaveBeenCalledTimes(2);
  });

  it("asks only for parameter changes in the still mode", () => {
    const { client: nova, store, wake } = client();
    const invalidate = vi.fn();
    const stop = invalidateOnChanges(nova, invalidate, { signals: false });
    wake();
    store.setState({ visible: false });
    expect(invalidate).not.toHaveBeenCalled();
    store.setState({ params: {} });
    expect(invalidate).toHaveBeenCalledTimes(1);
    stop();
    store.setState({ params: {} });
    expect(invalidate).toHaveBeenCalledTimes(1);
  });

  it("follows the client's frame loop unless the canvas names its redraw", () => {
    expect(defaultRedraw("demand")).toBe("changes");
    expect(defaultRedraw("always")).toBe("always");
  });
});

describe("the mode a canvas draws in", () => {
  it("is the saved mode on a GPU", () => {
    expect(drawMode(undefined, "full", false)).toBe("full");
    expect(drawMode(undefined, "still", false)).toBe("still");
  });

  it("comes down from full on a software renderer, and no further", () => {
    expect(drawMode(undefined, "full", true)).toBe("reduced");
    expect(drawMode(undefined, "still", true)).toBe("still");
  });

  it("is the mode asked for, even on a software renderer", () => {
    expect(drawMode("full", "reduced", true)).toBe("full");
  });
});
