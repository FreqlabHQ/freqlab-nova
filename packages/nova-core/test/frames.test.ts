// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from "vitest";
import { createStore } from "zustand/vanilla";

import { createFrameLoop } from "../src/client/frames";
import type { Frameloop, NovaState } from "../src/client/types";

/** Every loop a test made, disposed after it (each listens for input on the window). */
const loops: { dispose: () => void }[] = [];

/** A frame loop on a `requestAnimationFrame` the test steps by hand. */
function steppedLoop(frameloop?: Frameloop) {
  let pending: ((time: number) => void) | undefined;
  vi.stubGlobal("requestAnimationFrame", (callback: (time: number) => void) => {
    pending = callback;
    return 1;
  });
  vi.stubGlobal("cancelAnimationFrame", () => {
    pending = undefined;
  });
  const store = createStore<NovaState>(() => ({ visible: true, params: {} }) as NovaState);
  const step = (time: number) => {
    const run = pending;
    pending = undefined;
    run?.(time);
  };
  const loop = createFrameLoop(store, frameloop);
  loops.push(loop);
  return { loop, store, step, scheduled: () => pending !== undefined };
}

describe("the frame loop", () => {
  afterEach(() => {
    for (const loop of loops.splice(0)) loop.dispose();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("passes each callback the time and the seconds since the last frame", () => {
    const { loop, step } = steppedLoop();
    const frames: [number, number][] = [];
    loop.add((time, delta) => {
      frames.push([time, delta]);
      return true;
    });
    step(1000);
    step(1250);
    expect(frames).toEqual([
      [1000, 0],
      [1250, 0.25],
    ]);
  });

  it("reports a callback that throws once, and keeps running the others", () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    const { loop, step } = steppedLoop();
    const times: number[] = [];
    loop.add(() => {
      throw new Error("scene bug");
    });
    loop.add((time) => {
      times.push(time);
      return true;
    });
    step(16);
    step(32);
    step(48);
    expect(times).toEqual([16, 32, 48]);
    expect(warn.mock.calls).toEqual([["[nova] an animation frame callback failed: scene bug"]]);
  });

  it("sleeps once no callback asks for another frame", () => {
    const { loop, step, scheduled } = steppedLoop();
    let moving = 3;
    const times: number[] = [];
    loop.add((time) => {
      times.push(time);
      moving -= 1;
      return moving > 0;
    });
    expect(scheduled()).toBe(true);
    step(16);
    step(32);
    step(48);
    expect(times).toEqual([16, 32, 48]);
    expect(scheduled()).toBe(false);
  });

  it("keeps running while any callback still moves", () => {
    const { loop, step, scheduled } = steppedLoop();
    loop.add(() => undefined);
    loop.add(() => true);
    step(16);
    step(32);
    expect(scheduled()).toBe(true);
  });

  it("wakes for a store change, input or a request, with no frame's length for the sleep", () => {
    const { loop, store, step, scheduled } = steppedLoop();
    const deltas: number[] = [];
    loop.add((_time, delta) => {
      deltas.push(delta);
    });
    step(16);
    expect(scheduled()).toBe(false);

    store.setState({ params: {} });
    expect(scheduled()).toBe(true);
    step(1000);

    window.dispatchEvent(new Event("pointermove"));
    expect(scheduled()).toBe(true);
    step(2000);

    loop.wake();
    expect(scheduled()).toBe(true);
    step(3000);
    expect(deltas).toEqual([0, 0, 0, 0]);
    expect(scheduled()).toBe(false);
  });

  it("tells wake listeners, and stops telling them once they leave", () => {
    const { loop, store } = steppedLoop();
    const listener = vi.fn();
    const stop = loop.onWake(listener);
    loop.wake();
    store.setState({ params: {} });
    expect(listener).toHaveBeenCalledTimes(2);
    stop();
    loop.wake();
    expect(listener).toHaveBeenCalledTimes(2);
  });

  it("runs every frame with frameloop always", () => {
    const { loop, step, scheduled } = steppedLoop("always");
    const times: number[] = [];
    loop.add((time) => {
      times.push(time);
    });
    step(16);
    step(32);
    step(48);
    expect(times).toEqual([16, 32, 48]);
    expect(scheduled()).toBe(true);
  });

  it("stops while the editor is hidden, wakes nothing then, and starts again when it is shown", () => {
    const { loop, store, step, scheduled } = steppedLoop("always");
    const deltas: number[] = [];
    const listener = vi.fn();
    loop.onWake(listener);
    loop.add((_time, delta) => {
      deltas.push(delta);
    });
    step(100);
    store.setState({ visible: false });
    expect(scheduled()).toBe(false);
    loop.wake();
    window.dispatchEvent(new Event("keydown"));
    expect(scheduled()).toBe(false);
    expect(listener).not.toHaveBeenCalled();
    store.setState({ visible: true });
    expect(listener).toHaveBeenCalledTimes(1);
    // The time hidden isn't a frame's length.
    step(5000);
    expect(deltas).toEqual([0, 0]);
  });

  it("stops listening for input when disposed", () => {
    const { loop, step, scheduled } = steppedLoop();
    loop.add(() => undefined);
    step(16);
    loop.dispose();
    window.dispatchEvent(new Event("pointerdown"));
    expect(scheduled()).toBe(false);
  });
});
