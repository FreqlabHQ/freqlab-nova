// @vitest-environment happy-dom
import { fnv1a32, type GeneratedBindings, type KeyboardMode, type NovaClient } from "@freqlab/nova-core";
import { connectBrowser } from "@freqlab/nova-core/browser";
import { createFrontendRuntime } from "@freqlab/nova-frontend-runtime";
import { act, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  EDITOR_KEYS_CHORD,
  EditorKeysToggle,
  focusKeysFor,
  Knob,
  NovaProvider,
  PianoKeyboard,
  SLIDER_KEYS,
  wantsKeysAttributes,
} from "../src";
import { KeyboardController } from "../src/keyboard";

const bindings: GeneratedBindings = {
  plugin: {
    id: "com.test",
    name: "Test",
    vendor: "T",
    kind: "effect",
    stateVersion: 1,
    ui: { option: "dom", size: [400, 300], allowedOrigins: [] },
  },
  params: {
    gain: {
      key: "gain",
      id: fnv1a32("gain"),
      name: "Gain",
      kind: "float",
      min: -60,
      max: 12,
      default: 0,
      unit: "dB",
      taper: "linear",
      skew: 1,
      precision: 1,
      choices: [],
      group: "",
      automatable: true,
      bypass: false,
    },
  },
  signals: {},
};

/** The parts of a client the keyboard controller uses, recording what it tells the plugin.
 * `declared` is the keyboard mode the plugin's bindings put in the store. */
function recordingClient(declared: KeyboardMode = "host") {
  const calls: string[] = [];
  const runtime = createFrontendRuntime({
    async invoke<TResponse>(command: string) {
      calls.push(command);
      return { ok: true } as TResponse;
    },
    createChannel(onMessage) {
      return { onmessage: onMessage };
    },
  });
  let state = { editorKeys: false, keyboardMode: declared };
  const claims: string[][] = [];
  const client = {
    runtime,
    store: {
      getState: () => state,
      setState: (next: Partial<typeof state>) => {
        state = { ...state, ...next };
      },
    },
    async setKeyboardMode(mode: KeyboardMode, textFocused: boolean) {
      calls.push(`mode:${mode}:${textFocused}`);
      return mode;
    },
    setTextFocus(focused: boolean) {
      calls.push(`textFocus:${focused}`);
    },
    async setEditorKeys(on: boolean) {
      state = { ...state, editorKeys: on };
      calls.push(`editorKeys:${on}`);
    },
    claimKeys(chords: string[]) {
      claims.push(chords);
      calls.push(`claim:${chords.join(" ")}`);
      return () => calls.push(`release:${chords.join(" ")}`);
    },
  } as unknown as NovaClient;
  return { client, calls, claims };
}

const nextTask = () => new Promise((resolve) => setTimeout(resolve, 0));

afterEach(() => {
  document.body.innerHTML = "";
});

describe("keyboard modes", () => {
  it("defaults to host mode", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    expect(client.store.getState().keyboardMode).toBe("host");
    client.dispose();
  });

  it("reports focus in text fields and data-nova-keys elements in host mode", async () => {
    const { client, calls } = recordingClient();
    const keyboard = new KeyboardController(client);
    keyboard.start();
    await keyboard.apply("host");
    expect(keyboard.currentMode()).toBe("host");
    expect(calls).toEqual([`claim:${EDITOR_KEYS_CHORD}`, "mode:host:false"]);

    document.body.innerHTML = `
      <input id="name" type="text">
      <div data-nova-keys><canvas id="editor" tabindex="0"></canvas></div>
      <div id="knob" tabindex="0" role="slider"></div>`;
    const focus = (id: string) => (document.getElementById(id) as HTMLElement).focus();
    focus("name");
    focus("editor");
    // A click on the knob: its focus comes from the pointer.
    document.getElementById("knob")?.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
    focus("knob");
    expect(calls.slice(2).filter((call) => call.startsWith("textFocus"))).toEqual([
      "textFocus:true",
      "textFocus:true",
      "textFocus:false",
    ]);

    // Clicking a control leaves focus where it is: the native layer forwards keys, so focus
    // isn't handed back to the host as in js mode.
    document.getElementById("knob")?.dispatchEvent(new PointerEvent("pointerup", { bubbles: true }));
    await nextTask();
    expect(calls).not.toContain("focus_host_window");
    keyboard.stop();
  });

  it("hands focus back to the host after a gesture in js mode", async () => {
    const { client, calls } = recordingClient();
    const keyboard = new KeyboardController(client);
    keyboard.start();
    await keyboard.apply("js");
    document.body.innerHTML = `<div id="knob" tabindex="0" role="slider"></div>`;
    document.getElementById("knob")?.dispatchEvent(new PointerEvent("pointerup", { bubbles: true }));
    await nextTask();
    expect(calls).toContain("focus_host_window");
    keyboard.stop();
  });

  it("routes keys the declared mode's way until the plugin answers", async () => {
    const gestureEnds = async (declared: KeyboardMode) => {
      const { client, calls } = recordingClient(declared);
      const keyboard = new KeyboardController(client);
      // Started, and the plugin hasn't said which mode the session saved.
      keyboard.start();
      document.body.innerHTML = `<div id="knob" tabindex="0" role="slider"></div>`;
      document.getElementById("knob")?.dispatchEvent(new PointerEvent("pointerup", { bubbles: true }));
      await nextTask();
      keyboard.stop();
      return { mode: keyboard.currentMode(), calls };
    };
    // Host and editor modes leave focus in the editor; only js mode hands it back.
    expect(await gestureEnds("host")).toEqual({ mode: "host", calls: [] });
    expect(await gestureEnds("editor")).toEqual({ mode: "editor", calls: [] });
    expect(await gestureEnds("js")).toEqual({ mode: "js", calls: ["focus_host_window"] });
  });

  it("PianoKeyboard claims its keys only while it has keyboard focus", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const release = vi.fn();
    const claim = vi.spyOn(client, "claimKeys").mockReturnValue(release);
    const view = render(
      <NovaProvider client={client}>
        <PianoKeyboard first={60} last={64} />
      </NovaProvider>,
    );
    const pianoKeys = ["ArrowLeft", "ArrowRight", "ArrowDown", "ArrowUp", "Enter"];
    const piano = view.container.querySelector("svg") as SVGSVGElement;
    // A click: keys stay with the host.
    piano.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
    act(() => piano.focus());
    expect(claim).not.toHaveBeenCalledWith(pianoKeys);
    act(() => piano.blur());
    // Keyboard focus (Tab, a screen reader): its arrows and Enter.
    await new Promise((resolve) => setTimeout(resolve, 650));
    act(() => piano.focus());
    expect(claim).toHaveBeenCalledWith(pianoKeys);
    act(() => piano.blur());
    expect(release).toHaveBeenCalled();
    view.unmount();
    client.dispose();
  });
});

describe("keys for keyboard-focused controls", () => {
  const element = (html: string) => {
    document.body.innerHTML = html;
    return document.body.firstElementChild as Element;
  };

  it("claims a control's own keys only for keyboard focus, by role", () => {
    const slider = element(`<div role="slider" tabindex="0"></div>`);
    expect(focusKeysFor(slider, true)).toEqual([...SLIDER_KEYS]);
    expect(SLIDER_KEYS).toContain("Shift+ArrowUp");
    expect(focusKeysFor(slider, false)).toEqual([]);
    expect(focusKeysFor(element(`<button>Go</button>`), true)).toEqual(["Space", "Enter"]);
    expect(
      focusKeysFor(element(`<div role="radiogroup"><button role="radio">A</button></div>`).firstElementChild!, true),
    ).toContain("ArrowRight");
    expect(focusKeysFor(element(`<input type="range">`), true)).toEqual([...SLIDER_KEYS]);
    expect(focusKeysFor(element(`<div tabindex="0"></div>`), true)).toEqual([]);
  });

  it("follows data-nova-keys lists for any focus and data-nova-focus-keys for keyboard focus", () => {
    const listed = element(`<div data-nova-keys="ArrowUp ArrowDown"><span role="slider" tabindex="0"></span></div>`);
    expect(focusKeysFor(listed.firstElementChild!, false)).toEqual(["ArrowUp", "ArrowDown"]);
    const own = element(`<div role="slider" data-nova-focus-keys="ArrowLeft, ArrowRight"></div>`);
    expect(focusKeysFor(own, true)).toEqual(["ArrowLeft", "ArrowRight"]);
    expect(focusKeysFor(own, false)).toEqual([]);
    expect(focusKeysFor(element(`<div role="slider" data-nova-focus-keys="none"></div>`), true)).toEqual([]);
  });

  it("maps wantsKeys onto those attributes", () => {
    expect(wantsKeysAttributes(undefined, SLIDER_KEYS)).toEqual({});
    expect(wantsKeysAttributes("keyboard", SLIDER_KEYS)).toEqual({});
    expect(wantsKeysAttributes("never", SLIDER_KEYS)).toEqual({ "data-nova-focus-keys": "none" });
    expect(wantsKeysAttributes("always", ["ArrowUp", "End"])).toEqual({ "data-nova-keys": "ArrowUp End" });
    expect(wantsKeysAttributes(["Mod+Z"], SLIDER_KEYS)).toEqual({ "data-nova-keys": "Mod+Z" });
    expect(wantsKeysAttributes([], SLIDER_KEYS)).toEqual({ "data-nova-focus-keys": "none" });
  });

  it("claims a knob's keys after Tab and none after a click, and releases them on blur", async () => {
    const { client, calls } = recordingClient();
    const keyboard = new KeyboardController(client);
    keyboard.start();
    await keyboard.apply("host");
    document.body.innerHTML = `<div id="a" role="slider" tabindex="0"></div><div id="b" role="slider" tabindex="0"></div>`;
    const [a, b] = ["a", "b"].map((id) => document.getElementById(id) as HTMLElement);
    calls.length = 0;
    a!.focus();
    expect(calls).toEqual([`claim:${SLIDER_KEYS.join(" ")}`]);
    b!.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
    b!.focus();
    expect(calls).toEqual([`claim:${SLIDER_KEYS.join(" ")}`, `release:${SLIDER_KEYS.join(" ")}`]);
    keyboard.stop();
  });

  it("claims nothing when it was stopped while the plugin was answering a mode change", async () => {
    const { client, calls } = recordingClient();
    let answer = () => {};
    client.setKeyboardMode = (mode) => new Promise((resolve) => (answer = () => resolve(mode)));
    const keyboard = new KeyboardController(client);
    keyboard.start();
    document.body.innerHTML = `<div id="a" role="slider" tabindex="0"></div>`;
    document.getElementById("a")?.focus();
    const applied = keyboard.apply("editor");
    keyboard.stop();
    calls.length = 0;
    answer();
    await applied;
    expect(calls).toEqual([]);
  });

  it("the editor-keys chord hands the keyboard over until Escape or focus leaves", async () => {
    const { client, calls } = recordingClient();
    const keyboard = new KeyboardController(client);
    keyboard.start();
    await keyboard.apply("host");
    const press = (init: KeyboardEventInit) =>
      document.body.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init }));
    const mac = navigator.platform.includes("Mac");
    press({ key: "E", code: "KeyE", shiftKey: true, metaKey: mac, ctrlKey: !mac });
    await nextTask();
    expect(keyboard.editorKeys()).toBe(true);
    press({ key: "Escape", code: "Escape" });
    await nextTask();
    expect(keyboard.editorKeys()).toBe(false);
    press({ key: "E", code: "KeyE", shiftKey: true, metaKey: mac, ctrlKey: !mac });
    await nextTask();
    expect(keyboard.editorKeys()).toBe(true);
    window.dispatchEvent(new Event("blur"));
    await nextTask();
    expect(keyboard.editorKeys()).toBe(false);
    expect(calls.filter((call) => call.startsWith("editorKeys"))).toEqual([
      "editorKeys:true",
      "editorKeys:false",
      "editorKeys:true",
      "editorKeys:false",
    ]);
    // An Escape a component used itself (a value field cancelling) doesn't end them.
    press({ key: "E", code: "KeyE", shiftKey: true, metaKey: mac, ctrlKey: !mac });
    await nextTask();
    const cancel = (event: KeyboardEvent) => event.preventDefault();
    document.body.addEventListener("keydown", cancel);
    press({ key: "Escape", code: "Escape" });
    document.body.removeEventListener("keydown", cancel);
    expect(keyboard.editorKeys()).toBe(true);
    keyboard.stop();
  });

  it("claims no chord outside host mode", async () => {
    const { client, calls } = recordingClient();
    const keyboard = new KeyboardController(client, { editorKeysChord: null });
    keyboard.start();
    await keyboard.apply("host");
    expect(calls).toEqual(["mode:host:false"]);
    const other = recordingClient();
    const editor = new KeyboardController(other.client);
    editor.start();
    await editor.apply("editor");
    expect(other.calls).toEqual(["mode:editor:false"]);
    keyboard.stop();
    editor.stop();
  });

  it("EditorKeysToggle hands the keyboard over, or switches the saved mode with persist", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const view = render(
      <NovaProvider client={client}>
        <EditorKeysToggle />
        <EditorKeysToggle persist label="Keep keys" />
        <Knob param={"gain"} wantsKeys="always" />
      </NovaProvider>,
    );
    const toggle = view.getByRole("button", { name: "Keys" });
    expect(toggle.getAttribute("aria-pressed")).toBe("false");
    act(() => toggle.click());
    await act(nextTask);
    expect(client.store.getState().editorKeys).toBe(true);
    expect(toggle.getAttribute("aria-pressed")).toBe("true");
    act(() => view.getByRole("button", { name: "Keep keys" }).click());
    await act(nextTask);
    expect(client.store.getState().keyboardMode).toBe("editor");
    view.unmount();
    client.dispose();
  });

  it("EditorKeysToggle reports a mode the plugin refused instead of leaving a rejection", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const refused = new Error("refused");
    client.setKeyboardMode = () => Promise.reject(refused);
    const logged = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    const view = render(
      <NovaProvider client={client}>
        <EditorKeysToggle persist label="Keep keys" />
      </NovaProvider>,
    );
    await act(nextTask);
    logged.mockClear();
    act(() => view.getByRole("button", { name: "Keep keys" }).click());
    // An unhandled rejection would fail the run.
    await act(nextTask);
    expect(logged.mock.calls).toEqual([["[nova] switching the keyboard mode failed: refused"]]);
    logged.mockRestore();
    view.unmount();
    client.dispose();
  });
});
