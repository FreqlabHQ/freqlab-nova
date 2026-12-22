import { afterEach, expect, it, vi } from "vitest";

import { defaultIsEditableElement } from "../src/host-focus";
import { installHostKeyRouting } from "../src/host-key-routing";
import { createFrontendRuntime } from "../src/runtime";

/** What the routing reads from an element; the tests build only that much. */
type FakeElement = {
  tagName: string;
  type?: string;
  getAttribute?: (name: string) => string | null;
  closest?: (selector: string) => FakeElement | null;
};

const element = (tagName: string, props: Omit<FakeElement, "tagName"> = {}): FakeElement => ({ tagName, ...props });
const editable = (target: FakeElement) => defaultIsEditableElement(target as unknown as Element);

type FakeEvent = {
  type: string;
  target: FakeElement;
  key: string;
  code: string;
  keyCode: number;
  isComposing: boolean;
  relatedTarget?: FakeElement | null;
  defaultPrevented: boolean;
  propagationStopped: boolean;
  immediateStopped: boolean;
  preventDefault(): void;
  stopPropagation(): void;
  stopImmediatePropagation(): void;
};

type Listener = { type: string; listener: (event: FakeEvent) => void; capture: boolean };
type ListenerOptions = boolean | { capture?: boolean };

const captures = (options?: ListenerOptions) => options === true || (typeof options === "object" && !!options.capture);

/** A window or document that keeps its listeners, capture and bubble apart. */
function fakeTarget() {
  const listeners: Listener[] = [];
  return {
    listeners,
    addEventListener(type: string, listener: Listener["listener"], options?: ListenerOptions) {
      listeners.push({ type, listener, capture: captures(options) });
    },
    removeEventListener(type: string, listener: Listener["listener"], options?: ListenerOptions) {
      const capture = captures(options);
      const index = listeners.findIndex(
        (entry) => entry.type === type && entry.listener === listener && entry.capture === capture,
      );
      if (index >= 0) listeners.splice(index, 1);
    },
  };
}

/**
 * A window/document pair with the DOM dispatch order the routing relies on: window
 * capture, document capture, document bubble, window bubble.
 */
function fakeDom() {
  const window = { ...fakeTarget(), setTimeout: globalThis.setTimeout };
  const dom = { activeElement: null as FakeElement | null, hasFocus: true };
  const document = {
    ...fakeTarget(),
    get activeElement() {
      return dom.activeElement;
    },
    hasFocus: () => dom.hasFocus,
  };
  const dispatch = (type: string, target: FakeElement, init: Partial<FakeEvent> = {}): FakeEvent => {
    const event: FakeEvent = {
      type,
      target,
      key: "",
      code: "",
      keyCode: 0,
      isComposing: false,
      defaultPrevented: false,
      propagationStopped: false,
      immediateStopped: false,
      preventDefault() {
        this.defaultPrevented = true;
      },
      stopPropagation() {
        this.propagationStopped = true;
      },
      stopImmediatePropagation() {
        this.propagationStopped = true;
        this.immediateStopped = true;
      },
      ...init,
    };
    const phases = [
      [window, true],
      [document, true],
      [document, false],
      [window, false],
    ] as const;
    for (const [currentTarget, capture] of phases) {
      for (const entry of [...currentTarget.listeners]) {
        if (entry.type !== type || entry.capture !== capture) continue;
        entry.listener(event);
        if (event.immediateStopped) return event;
      }
      if (event.propagationStopped) return event;
    }
    return event;
  };
  return { window, document, dom, dispatch };
}

function setup() {
  const { window, document, dom, dispatch } = fakeDom();
  vi.stubGlobal("window", window);
  vi.stubGlobal("document", document);
  const focusCalls: string[] = [];
  const runtime = createFrontendRuntime({
    invoke: async <T>(command: string) => {
      focusCalls.push(command);
      return { ok: true } as T;
    },
    createChannel: (onMessage) => ({ onmessage: onMessage }),
  });
  const routing = installHostKeyRouting(runtime);
  return { dom, dispatch, focusCalls, routing };
}

afterEach(() => vi.unstubAllGlobals());

const nextTask = () => new Promise((resolve) => setTimeout(resolve, 0));

it("returns focus to the host after GUI operations so Space reaches the host", async () => {
  const { dom, dispatch, focusCalls, routing } = setup();
  const knob = element("DIV");
  const select = element("SELECT");

  dispatch("pointerup", knob);
  // A committed select choice also returns focus to the host.
  dom.activeElement = select;
  dispatch("change", select);
  await nextTask();

  expect(focusCalls).toEqual(["focus_host_window", "focus_host_window"]);
  routing.dispose();
});

it("keeps a native select open until its choice is committed", async () => {
  const { dom, dispatch, focusCalls, routing } = setup();
  const select = element("SELECT");
  dom.activeElement = select;

  dispatch("pointerup", select);
  await nextTask();
  expect(focusCalls).toEqual([]);

  dispatch("change", select);
  await nextTask();
  expect(focusCalls).toEqual(["focus_host_window"]);
  routing.dispose();
});

it("drops Space on a non-editable element instead of scrolling or opening it", async () => {
  const { dom, dispatch, focusCalls, routing } = setup();
  const select = element("SELECT");
  dom.activeElement = select;

  const event = dispatch("keydown", select, { key: " ", code: "Space" });
  await nextTask();

  expect(event.defaultPrevented).toBe(true);
  expect(focusCalls).toEqual(["focus_host_window"]);
  routing.dispose();
});

it("keeps focus in the GUI while typing into a text field", async () => {
  const { dom, dispatch, focusCalls, routing } = setup();
  const input = element("INPUT", { type: "number" });
  dom.activeElement = input;

  const space = dispatch("keydown", input, { key: " ", code: "Space" });
  dispatch("pointerup", input);
  await nextTask();

  expect(space.defaultPrevented).toBe(false);
  expect(focusCalls).toEqual([]);
  routing.dispose();
});

it("keeps keys and focus in an element marked data-nova-keys", async () => {
  const { dom, dispatch, focusCalls, routing } = setup();
  const marked = (value: string) =>
    element("DIV", { getAttribute: (name) => (name === "data-nova-keys" ? value : null) });
  const container = marked("");
  // `closest` as the DOM has it: the element itself or an ancestor carrying the attribute.
  const inside = element("CANVAS", {
    closest: (selector) => (selector === "[data-nova-keys]" ? container : null),
  });
  const outside = element("DIV", { closest: () => null });
  expect(editable(inside)).toBe(true);
  expect(editable(outside)).toBe(false);
  // A list of chords claims those keys (nova-react) without making the element text-like.
  const listed = element("CANVAS", { closest: () => marked("ArrowUp ArrowDown") });
  expect(editable(listed)).toBe(false);
  expect(editable(element("CANVAS", { closest: () => marked("all") }))).toBe(true);

  dom.activeElement = inside;
  const space = dispatch("keydown", inside, { key: " ", code: "Space" });
  dispatch("pointerup", inside);
  await nextTask();

  expect(space.defaultPrevented).toBe(false);
  expect(focusCalls).toEqual([]);
  routing.dispose();
});

it("returns focus after a text field closes unless the host took focus", async () => {
  const { dom, dispatch, focusCalls, routing } = setup();
  const input = element("INPUT", { type: "text" });
  const body = element("BODY");

  // Enter followed by blur: focus stays in the WebView, so it goes back to the host.
  dom.activeElement = body;
  dispatch("focusout", input, { relatedTarget: null });
  await nextTask();
  await nextTask();
  expect(focusCalls).toEqual(["focus_host_window"]);

  // A click into the host's own UI: focus already left the WebView.
  dom.hasFocus = false;
  dispatch("focusout", input, { relatedTarget: null });
  await nextTask();
  await nextTask();
  expect(focusCalls).toEqual(["focus_host_window"]);
  routing.dispose();
});

it("consumes the confirming Enter of a text field through its keyup", () => {
  const { dispatch, routing } = setup();
  const input = element("INPUT", { type: "text" });

  const keydown = dispatch("keydown", input, { key: "Enter" });
  const keyup = dispatch("keyup", input, { key: "Enter" });

  expect(keydown.defaultPrevented).toBe(true);
  expect(keyup.propagationStopped).toBe(true);
  routing.dispose();
});

it("leaves IME confirmation Enter to the browser", () => {
  const { dispatch, routing } = setup();
  const input = element("INPUT", { type: "text" });

  const keydown = dispatch("keydown", input, { key: "Enter", keyCode: 229, isComposing: true });

  expect(keydown.defaultPrevented).toBe(false);
  routing.dispose();
});
