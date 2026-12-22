import { afterEach, expect, it, vi } from "vitest";

import { installNativeCursorBridge } from "../src/native-cursor-bridge";
import { createFrontendRuntime, type FrontendRuntimeContext } from "../src/runtime";

class FakeMouseEvent {
  constructor(
    readonly type: string,
    readonly clientX: number,
    readonly clientY: number,
  ) {}
}

type Listener = (event: FakeMouseEvent) => void;

/** A window or document that keeps its listeners. */
function fakeTarget() {
  const listeners = new Map<string, Listener>();
  return {
    listeners,
    addEventListener: (type: string, listener: Listener) => void listeners.set(type, listener),
    removeEventListener: (type: string) => void listeners.delete(type),
  };
}

/** A window/document pair where the element under the pointer has the CSS cursor `dom.cursor`. */
function installFakeDom() {
  const dom = { cursor: "auto", window: fakeTarget(), document: fakeTarget() };
  vi.stubGlobal("window", { ...dom.window, getComputedStyle: () => ({ cursor: dom.cursor }) });
  vi.stubGlobal("document", { ...dom.document, elementFromPoint: () => ({}) });
  vi.stubGlobal("MouseEvent", FakeMouseEvent);
  return {
    dom,
    movePointer: () => dom.document.listeners.get("pointermove")?.(new FakeMouseEvent("pointermove", 10, 20)),
    listenerCount: () => dom.document.listeners.size + dom.window.listeners.size,
  };
}

afterEach(() => vi.unstubAllGlobals());

/** A runtime whose plugin answers `context` (or fails, given an Error), and the cursors it
 * was asked to set. */
function createRuntime(context: FrontendRuntimeContext | Error) {
  const cursors: [intent: unknown, reason: unknown][] = [];
  const runtime = createFrontendRuntime({
    invoke: async <T>(command: string, args?: Record<string, unknown>) => {
      if (command === "get_frontend_runtime_context") {
        if (context instanceof Error) throw context;
        return context as T;
      }
      if (command === "apply_native_cursor") cursors.push([args?.cursorIntent, args?.reason]);
      return { ok: true } as T;
    },
    createChannel: (onMessage) => ({ onmessage: onMessage }),
  });
  return { runtime, cursors };
}

/** Lets the plugin's answer arrive. */
const answered = () => new Promise((resolve) => setTimeout(resolve, 0));

it("installs nothing unless the plugin says the host needs it", async () => {
  const { listenerCount } = installFakeDom();

  for (const context of [{}, { os: "macos", pluginFormat: "vst3" }, { nativeCursorBridge: false }]) {
    const { runtime, cursors } = createRuntime(context);
    const bridge = installNativeCursorBridge({ runtime });
    await answered();
    expect(listenerCount()).toBe(0);
    // Nothing to refresh or to give back.
    bridge.refresh();
    bridge.dispose();
    expect(cursors).toEqual([]);
  }
});

it("sends the CSS cursor under the pointer when it changes", async () => {
  const { dom, movePointer } = installFakeDom();
  const { runtime, cursors } = createRuntime({ nativeCursorBridge: true });
  installNativeCursorBridge({ runtime });
  await answered();

  dom.cursor = "grab";
  movePointer();
  movePointer();
  // A cursor image has no native counterpart.
  dom.cursor = 'url("knob.cur"), auto';
  movePointer();
  dom.cursor = "default";
  movePointer();

  expect(cursors).toEqual([
    ["grab", "css-change:pointermove"],
    ["unsupported", "css-change:pointermove"],
    ["arrow", "css-change:pointermove"],
  ]);
});

it("gives the arrow back and stops listening when disposed", async () => {
  const { dom, movePointer, listenerCount } = installFakeDom();
  const { runtime, cursors } = createRuntime({ nativeCursorBridge: true });
  const bridge = installNativeCursorBridge({ runtime });
  await answered();
  dom.cursor = "pointer";
  movePointer();

  bridge.dispose();

  expect(cursors).toEqual([
    ["pointer", "css-change:pointermove"],
    ["arrow", "dispose"],
  ]);
  expect(listenerCount()).toBe(0);
});

it("installs nothing when disposed before the plugin answers", async () => {
  const { listenerCount } = installFakeDom();
  const { runtime, cursors } = createRuntime({ nativeCursorBridge: true });

  installNativeCursorBridge({ runtime }).dispose();
  await answered();

  expect(listenerCount()).toBe(0);
  expect(cursors).toEqual([]);
});

it("says why the runtime context couldn't be read, and installs nothing", async () => {
  const { listenerCount } = installFakeDom();
  const failure = new Error("no such command");
  const { runtime } = createRuntime(failure);
  const errors: unknown[] = [];

  installNativeCursorBridge({ runtime, onError: (error) => errors.push(error) });
  await answered();

  expect(errors).toEqual([failure]);
  expect(listenerCount()).toBe(0);
});
