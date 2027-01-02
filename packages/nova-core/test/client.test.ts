// @vitest-environment happy-dom
import type { RuntimeChannel } from "@freqlab/nova-frontend-runtime";
import { afterEach, describe, expect, it, vi } from "vitest";

import { connectBrowser, createBrowserTransport } from "../src/browser";
import { connectNova, type NovaClient } from "../src/client";
import { fnv1a32 } from "../src/ids";
import { parseRecording } from "../src/recording";
import type { ParamSpec } from "../src/params";
import { bufferToBase64, encodeBatch } from "../src/signals";
import type { GeneratedBindings, HelloResponse, PushMessage } from "../src/types";
import type { BrowserEngine, WebEngineSink } from "../src/web";

const gain: ParamSpec = {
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
};
const bindings: GeneratedBindings = {
  plugin: {
    id: "com.test.gain",
    name: "Gain",
    vendor: "Test",
    kind: "effect",
    stateVersion: 1,
    ui: { option: "dom", size: [400, 300], allowedOrigins: [] },
  },
  params: { gain },
  signals: {
    "output.peak": { key: "output.peak", id: fnv1a32("output.peak"), kind: "peak", source: "output", size: 1 },
  },
};

/** The store's state for a parameter the bindings declare. */
function paramState(client: NovaClient, key: string) {
  const state = client.store.getState().params[key];
  if (!state) throw new Error(`no parameter "${key}" in the store`);
  return state;
}

describe("connectBrowser", () => {
  it("loads params, applies edits and parses text like Rust", async () => {
    const client = connectBrowser(bindings);
    await client.ready;
    expect(client.isNative).toBe(false);
    expect(paramState(client, "gain").text).toBe("0.0 dB");
    client.begin("gain");
    client.set("gain", -6.02);
    client.end("gain");
    expect(paramState(client, "gain").text).toBe("-6.0 dB");
    await client.setText("gain", "-12 dB");
    expect(paramState(client, "gain").value).toBe(-12);
    await expect(client.setText("gain", "loud")).rejects.toThrow();
    client.dispose();
  });

  it("receives signals through window.__novaSignals into stable buffers", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const peak = client.signals.get("output.peak");
    const batch = encodeBatch([
      { id: fnv1a32("output.peak"), kind: 1, sequence: 1, sampleRate: 48000, samplePosition: 0, data: [0.5] },
    ]);
    window.__novaSignals?.("base64", bufferToBase64(batch));
    expect(peak.data[0]).toBe(0.5);
    window.__novaEditorVisibility?.(false);
    expect(client.store.getState().visible).toBe(false);
    client.dispose();
  });

  it("keeps editor state", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    client.setEditorState({ page: "fx" });
    expect(client.store.getState().editorState).toEqual({ page: "fx" });
    client.dispose();
  });
});

/** Records every command the client sends, passing it through to the browser mode. */
function spy(client: NovaClient) {
  const calls: { command: string; args: Record<string, unknown> | undefined }[] = [];
  const invoke = client.runtime.invoke.bind(client.runtime);
  (client.runtime as { invoke: typeof invoke }).invoke = (command: string, args?: Record<string, unknown>) => {
    calls.push({ command, args });
    return invoke(command, args as never);
  };
  return calls;
}

const frame = () => new Promise((resolve) => setTimeout(resolve, 40));

describe("inside a plugin", () => {
  /** What the plugin answers to `nova.hello`, with gain at `value` dB. */
  const hello = (value: number): HelloResponse => ({
    plugin: { id: "com.test.gain", name: "Gain", vendor: "Test", version: "1.0.0", kind: "effect" },
    params: [{ id: gain.id, key: "gain", value, text: `${value.toFixed(1)} dB` }],
    editorState: { tab: "mix" },
    keyboardMode: "host",
    encoding: "base64-f32",
    runtime: { os: "macos", pluginFormat: "clap", hostName: "Test Host", debug: false },
  });

  /** The plugin's bridge on the page (`window.invoke`), answering `nova.hello` when the
   * test says. */
  function pluginBridge() {
    let answer: (() => void) | undefined;
    const answered = new Promise<void>((resolve) => (answer = resolve));
    const page = window as unknown as Record<string, unknown>;
    page.Channel = class {
      constructor(public onmessage?: (message: unknown) => void) {}
      toIPC() {
        return "channel";
      }
    };
    page.invoke = async (command: string) => {
      if (command !== "nova.hello") return { ok: true, encoding: "base64-f32", signals: [] };
      await answered;
      return hello(-12);
    };
    return { answer: () => answer?.() };
  }
  afterEach(() => {
    const page = window as unknown as Record<string, unknown>;
    delete page.Channel;
    delete page.invoke;
    delete window.__novaInitialData;
  });

  it("renders the plugin's values from the start, then what its hello says", async () => {
    const bridge = pluginBridge();
    window.__novaInitialData = hello(-6);
    const client = connectNova(bindings, { signals: [] });
    expect(client.isNative).toBe(true);
    // Before any answer from the plugin.
    const first = client.store.getState();
    expect(paramState(client, "gain")).toMatchObject({ value: -6, text: "-6.0 dB" });
    expect(first.editorState).toEqual({ tab: "mix" });
    expect(first.runtime?.hostName).toBe("Test Host");
    expect(first.ready).toBe(false);

    bridge.answer();
    await client.ready;
    expect(paramState(client, "gain").value).toBe(-12);
    client.dispose();
  });

  it("starts from the defaults when the page has no initial data", async () => {
    const bridge = pluginBridge();
    const client = connectNova(bindings, { signals: [] });
    expect(paramState(client, "gain").value).toBe(0);
    bridge.answer();
    await client.ready;
    expect(paramState(client, "gain").value).toBe(-12);
    client.dispose();
  });

  it("shows every value of the hello in one store update", async () => {
    const keys = ["a", "b", "c"];
    const many: GeneratedBindings = {
      ...bindings,
      params: Object.fromEntries(keys.map((key) => [key, { ...gain, key, id: fnv1a32(key) }])),
    };
    const page = window as unknown as Record<string, unknown>;
    page.Channel = class {
      toIPC() {
        return "channel";
      }
    };
    page.invoke = async (command: string) =>
      command === "nova.hello"
        ? { ...hello(0), params: keys.map((key) => ({ id: fnv1a32(key), key, value: -3, text: "-3.0 dB" })) }
        : { ok: true, encoding: "base64-f32", signals: [] };
    const client = connectNova(many, { signals: [] });
    let updates = 0;
    client.store.subscribe((state, previous) => {
      if (state.params !== previous.params) updates += 1;
    });
    await client.ready;
    expect(keys.map((key) => paramState(client, key).value)).toEqual([-3, -3, -3]);
    expect(updates).toBe(1);
    client.dispose();
  });

  it("is the only place the initial data is read: the browser mode ignores it", async () => {
    window.__novaInitialData = hello(-6);
    const client = connectBrowser(bindings, { signals: [] });
    expect(paramState(client, "gain").value).toBe(0);
    await client.ready;
    expect(paramState(client, "gain").value).toBe(0);
    client.dispose();
  });
});

describe("client efficiency", () => {
  it("sends one set per frame during a drag, with the latest value, before the gesture ends", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const calls = spy(client);
    client.begin("gain");
    for (const value of [-1, -2, -3, -4, -5]) client.set("gain", value);
    expect(calls.filter((call) => call.command === "nova.param.set")).toHaveLength(0);
    // The UI shows the latest value at once.
    expect(paramState(client, "gain").value).toBe(-5);
    await frame();
    const sets = calls.filter((call) => call.command === "nova.param.set");
    expect(sets).toHaveLength(1);
    expect(sets[0]?.args?.value).toBe(-5);
    client.set("gain", -7);
    client.end("gain");
    const order = calls.map((call) => call.command).filter((command) => command !== "nova.param.begin");
    expect(order.slice(-2)).toEqual(["nova.param.set", "nova.param.end"]);
    expect(calls.slice(-2)[0]?.args?.value).toBe(-7);
    client.dispose();
  });

  it("doesn't notify the store when nothing changed", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    let notifications = 0;
    client.store.subscribe(() => {
      notifications += 1;
    });
    client.set("gain", -3);
    await frame();
    const afterFirst = notifications;
    client.set("gain", -3);
    await frame();
    expect(afterFirst).toBe(1);
    expect(notifications).toBe(afterFirst);
    client.dispose();
  });

  it("streams only retained signals, combining components", async () => {
    const client = connectBrowser(bindings);
    await client.ready;
    const calls = spy(client);
    const subscriptions = () =>
      calls.filter((call) => call.command === "nova.signals.subscribe").map((call) => call.args?.signals);
    const releaseA = client.retainSignal("output.peak");
    const releaseB = client.retainSignal("output.peak");
    await frame();
    expect(subscriptions()).toEqual([["output.peak"]]);
    releaseA();
    await frame();
    expect(subscriptions()).toHaveLength(1); // still retained by B
    releaseB();
    await frame();
    expect(subscriptions().slice(-1)[0]).toEqual([]);
    client.dispose();
  });

  it("streams no signals while the page is hidden", async () => {
    let visibility: DocumentVisibilityState = "visible";
    const own = Object.getOwnPropertyDescriptor(document, "visibilityState");
    Object.defineProperty(document, "visibilityState", { configurable: true, get: () => visibility });
    const setVisibility = (state: DocumentVisibilityState) => {
      visibility = state;
      document.dispatchEvent(new Event("visibilitychange"));
    };
    try {
      const client = connectBrowser(bindings);
      await client.ready;
      const calls = spy(client);
      const subscriptions = () =>
        calls.filter((call) => call.command === "nova.signals.subscribe").map((call) => call.args?.signals);
      const release = client.retainSignal("output.peak");
      await frame();
      expect(subscriptions()).toEqual([["output.peak"]]);
      // Covered, minimised or on another Space: nothing draws, so nothing streams.
      setVisibility("hidden");
      await frame();
      expect(subscriptions().slice(-1)[0]).toEqual([]);
      // A component that mounts meanwhile is streamed once the page shows again.
      const releaseAgain = client.retainSignal("output.peak");
      await frame();
      expect(subscriptions()).toHaveLength(2);
      const peak = client.signals.get("output.peak");
      peak.data = Float32Array.of(0.8);
      const before = peak.sequence;
      setVisibility("visible");
      // What it held is from before it hid; a frame from back then is still dropped.
      expect(peak.data).toHaveLength(0);
      expect(client.signals.apply(peak.id, before, 0, 48_000, [0.8])).toBe(false);
      await frame();
      expect(subscriptions()).toEqual([["output.peak"], [], ["output.peak"]]);
      // The same when the host hides and shows the editor.
      peak.data = Float32Array.of(0.8);
      client.store.setState({ visible: false });
      client.store.setState({ visible: true });
      expect(peak.data).toHaveLength(0);
      release();
      releaseAgain();
      client.dispose();
      // A disposed client no longer follows the page.
      setVisibility("hidden");
      await frame();
      expect(subscriptions()).toHaveLength(3);
    } finally {
      if (own) Object.defineProperty(document, "visibilityState", own);
      else delete (document as { visibilityState?: unknown }).visibilityState;
    }
  });

  it("combines key claims and drops each one on release", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const calls = spy(client);
    const captured = () => calls.filter((call) => call.command === "nova.keyboard.capture").slice(-1)[0]?.args?.chords;
    const releaseSpace = client.claimKeys(["Space"]);
    const releaseUndo = client.claimKeys(["Mod+Z"]);
    expect(captured()).toEqual(["Space", "Mod+Z"]);
    releaseSpace();
    expect(captured()).toEqual(["Mod+Z"]);
    releaseUndo();
    expect(captured()).toEqual([]);
    client.dispose();
  });
});

describe("disposing a client", () => {
  const peakBatch = (sequence: number) =>
    bufferToBase64(
      encodeBatch([
        { id: fnv1a32("output.peak"), kind: 0, sequence, sampleRate: 48000, samplePosition: 0, data: [0.5] },
      ]),
    );

  it("leaves another client on the page receiving the plugin's signals", async () => {
    const first = connectBrowser(bindings, { signals: ["output.peak"] });
    const second = connectBrowser(bindings, { signals: ["output.peak"] });
    await Promise.all([first.ready, second.ready]);
    second.dispose();
    window.__novaSignals?.("base64", peakBatch(1000));
    expect(first.signal("output.peak").sequence).toBe(1000);
    expect(second.signal("output.peak").sequence).not.toBe(1000);
    first.dispose();
    expect(window.__novaSignals).toBeUndefined();
    expect(window.__novaEditorVisibility).toBeUndefined();
  });

  it("stops the plugin's pushes and gives claimed keys back", async () => {
    const browser = createBrowserTransport(bindings, { onBatch: () => {} });
    let channel: RuntimeChannel<PushMessage> | undefined;
    const captured: unknown[] = [];
    const transport = {
      ...browser,
      invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === "nova.params.subscribe") channel = args?.channel as RuntimeChannel<PushMessage>;
        if (command === "nova.keyboard.capture") captured.push(args?.chords);
        return browser.invoke<T>(command, args);
      },
    };
    const client = connectNova(bindings, { signals: [], transport });
    await client.ready;
    client.claimKeys(["Space"]);
    client.dispose();
    expect(captured).toEqual([["Space"], []]);
    expect(channel?.onmessage).toBeUndefined();
    // Disposing twice does nothing more.
    client.dispose();
    expect(captured).toHaveLength(2);
  });

  it("stops a connection that is still being made", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    const calls = spy(client);
    client.dispose();
    await client.ready;
    expect(client.store.getState().ready).toBe(false);
    expect(calls.map((call) => call.command)).not.toContain("nova.params.subscribe");
  });
});

describe("a parameter the editor is setting", () => {
  it("stays the editor's while a set sent after a state load is in flight, whatever older replies do", async () => {
    const browser = createBrowserTransport(bindings, { onBatch: () => {} });
    let push: ((message: PushMessage) => void) | undefined;
    // Replies to `nova.param.set` wait here until the test lets them through.
    const held: (() => void)[] = [];
    const transport = {
      ...browser,
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === "nova.params.subscribe") {
          push = (args?.channel as RuntimeChannel<PushMessage>).onmessage;
        }
        const reply = await browser.invoke<T>(command, args);
        if (command === "nova.param.set") await new Promise<void>((resolve) => held.push(resolve));
        return reply;
      },
    };
    const client = connectNova(bindings, { signals: [], transport });
    await client.ready;

    client.set("gain", -1);
    await client.importState(await client.exportState());
    client.set("gain", -3);
    // The first set's reply arrives late, after the load forgot it.
    held[0]?.();
    await frame();
    push?.({ type: "params", values: [[gain.id, -9, "-9.0 dB"]] });
    expect(paramState(client, "gain").value).toBe(-3);

    held[1]?.();
    await frame();
    push?.({ type: "params", values: [[gain.id, -9, "-9.0 dB"]] });
    expect(paramState(client, "gain").value).toBe(-9);
    client.dispose();
  });
});

describe("factory presets in browser mode", () => {
  const presets = [{ key: "quiet", name: "Quiet", category: "", description: "", params: { gain: -24 }, data: {} }];

  it("the browser mode records the loaded preset, as the plugin does; the client writes nothing", async () => {
    const client = connectBrowser({ ...bindings, presets }, { signals: [] });
    await client.ready;
    const calls = spy(client);
    await client.loadPreset("quiet");
    expect(paramState(client, "gain").value).toBe(-24);
    expect(client.store.getState().editorState.nova).toEqual({ preset: "quiet" });
    expect(calls.map((call) => call.command)).not.toContain("nova.editorState.set");
    client.dispose();
  });

  it("keeps Nova's own editor state whatever the page saves", async () => {
    const transport = createBrowserTransport({ ...bindings, presets }, { onBatch: () => {} });
    await transport.invoke("nova.presets.load", { key: "quiet" });
    await transport.invoke("nova.editorState.set", { state: { tab: "mix", nova: { preset: "mine" } } });
    const hello = await transport.invoke<{ editorState: Record<string, unknown> }>("nova.hello");
    expect(hello.editorState).toEqual({ tab: "mix", nova: { preset: "quiet" } });
    transport.stop();
  });
});

describe("user presets and A/B in browser mode", () => {
  it("saves, lists, loads and deletes a user preset", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    client.set("gain", -9);
    const path = await client.saveUserPreset("Quiet");
    expect((await client.listUserPresets()).presets.map((preset) => preset.name)).toEqual(["Quiet"]);
    client.set("gain", 3);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(await client.loadUserPreset(path)).toBe("Quiet");
    expect(paramState(client, "gain").value).toBe(-9);
    await client.deleteUserPreset(path);
    expect((await client.listUserPresets()).presets).toEqual([]);
    client.dispose();
  });

  it("exports and imports the whole state", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    client.set("gain", -20);
    const a = await client.exportState();
    client.set("gain", 6);
    await new Promise((resolve) => setTimeout(resolve, 20));
    await client.importState(a);
    expect(paramState(client, "gain").value).toBe(-20);
    client.dispose();
  });
});

describe("editor undo", () => {
  it("undoes and redoes a drag as one step, and typed values", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    client.begin("gain");
    for (const value of [-1, -2, -3]) client.set("gain", value);
    client.end("gain");
    await client.setText("gain", "-12 dB");
    expect(client.history.canUndo()).toBe(true);
    expect(client.history.undo()).toBe(true);
    expect(paramState(client, "gain").value).toBe(-3);
    expect(client.history.undo()).toBe(true);
    expect(paramState(client, "gain").value).toBe(0);
    expect(client.history.undo()).toBe(false);
    expect(client.history.redo()).toBe(true);
    expect(paramState(client, "gain").value).toBe(-3);
    // A new edit drops the redo branch.
    client.begin("gain");
    client.set("gain", -6);
    client.end("gain");
    expect(client.history.canRedo()).toBe(false);
    client.dispose();
  });
});

describe("editor undo beyond parameters", () => {
  it("undoes plugin data changes, putting back what they replaced", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    client.setData({ scale: "major" });
    client.setData({ scale: "minor", root: 2 });
    client.setData({ scale: "minor" });
    expect(client.history.undo()).toBe(true);
    expect(client.store.getState().data).toEqual({ scale: "major" });
    expect(client.history.undo()).toBe(true);
    // The key it added is deleted again.
    expect(client.store.getState().data).toEqual({});
    expect(client.history.canUndo()).toBe(false);
    expect(client.history.redo()).toBe(true);
    expect(client.history.redo()).toBe(true);
    expect(client.store.getState().data).toEqual({ scale: "minor", root: 2 });
    client.dispose();
  });

  it("groups a transaction into one named step with actions, data and parameters", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const points: number[] = [];
    client.history.beginTransaction("Add Point");
    client.history.perform({ name: "push", redo: () => points.push(1), undo: () => points.pop() });
    client.setData({ points: 1 });
    client.begin("gain");
    client.set("gain", -6);
    client.end("gain");
    client.history.endTransaction();
    client.history.perform({ name: "Select", redo: () => undefined, undo: () => undefined });
    expect(client.history.undoName()).toBe("Select");
    expect(client.history.undo()).toBe(true);
    expect(client.history.undoName()).toBe("Add Point");
    expect(client.history.undo()).toBe(true);
    expect(points).toEqual([]);
    expect(client.store.getState().data).toEqual({});
    expect(paramState(client, "gain").value).toBe(0);
    expect(client.history.canUndo()).toBe(false);
    expect(client.history.redoName()).toBe("Add Point");
    expect(client.history.redo()).toBe(true);
    expect(points).toEqual([1]);
    expect(paramState(client, "gain").value).toBe(-6);
    // An empty transaction adds no step.
    client.history.beginTransaction("Nothing");
    client.history.endTransaction();
    expect(client.history.undoName()).toBe("Add Point");
    client.dispose();
  });
});

describe("the DSP and the editor talking (through an engine, as the web build does)", () => {
  /** A stand-in for the WebAssembly engine: records what the client sends it. */
  function fakeEngine() {
    const sent = {
      params: [] as [number, number][],
      notes: [] as unknown[],
      messages: [] as [number, number[]][],
      midi: [] as number[][],
      data: [] as Record<string, unknown>[],
    };
    let sink: WebEngineSink | undefined;
    const engine: BrowserEngine = {
      connect: (next) => {
        sink = next;
      },
      setParam: (id, value) => sent.params.push([id, value]),
      notes: (notes) => sent.notes.push(...notes),
      midi: (data) => sent.midi.push(data),
      data: (data) => sent.data.push(data),
      message: (tag, values) => sent.messages.push([tag, values]),
    };
    return { engine, sent, sink: () => sink! };
  }

  it("tells a web build from a replay, a bare preview and a plugin", async () => {
    const web = connectBrowser(bindings, { engine: fakeEngine().engine, signals: [] });
    await web.ready;
    expect(web.mode).toBe("web");
    expect(web.store.getState().runtime?.pluginFormat).toBe("web");
    const recording = parseRecording({
      format: "nova-recording",
      version: 1,
      plugin: "com.test.gain",
      sampleRate: 48000,
      signals: [],
      frames: [],
      params: [],
      durationMs: 10,
    });
    const replay = connectBrowser(bindings, { recording, signals: [] });
    expect(replay.mode).toBe("replay");
    const preview = connectBrowser(bindings, { signals: [] });
    expect(preview.mode).toBe("preview");
    // A transport of its own stands in for a plugin.
    const plugin = connectNova(bindings, {
      signals: [],
      transport: createBrowserTransport(bindings, { onBatch: () => {} }),
    });
    expect(plugin.mode).toBe("plugin");
    for (const client of [web, replay, preview, plugin]) client.dispose();
  });

  it("counts a malformed frame of a replayed recording and plays the frames after it", async () => {
    const peak = (sequence: number) =>
      encodeBatch([
        { id: fnv1a32("output.peak"), kind: 1, sequence, sampleRate: 48000, samplePosition: 0, data: [sequence] },
      ]);
    const recording = parseRecording({
      format: "nova-recording",
      version: 1,
      frames: [
        { t: 0, b: bufferToBase64(peak(1)) },
        { t: 0, b: bufferToBase64(peak(2).slice(0, 20)) },
        { t: 0, b: bufferToBase64(peak(3)) },
      ],
      durationMs: 60_000,
    });
    const replay = connectBrowser(bindings, { recording, signals: ["output.peak"] });
    await replay.ready;
    await vi.waitFor(() => expect(replay.signal("output.peak").sequence).toBe(3));
    expect(replay.signals.rejected).toBe(1);
    expect(replay.signal("output.peak").framesReceived).toBe(2);
    replay.dispose();
  });

  it("holds a hidden page's parameter changes and sends the latest of each when it shows", async () => {
    let visibility: DocumentVisibilityState = "visible";
    const own = Object.getOwnPropertyDescriptor(document, "visibilityState");
    Object.defineProperty(document, "visibilityState", { configurable: true, get: () => visibility });
    const setVisibility = (state: DocumentVisibilityState) => {
      visibility = state;
      document.dispatchEvent(new Event("visibilitychange"));
    };
    try {
      const { engine, sink } = fakeEngine();
      const client = connectBrowser(bindings, { engine, signals: [] });
      await client.ready;
      const calls = spy(client);
      const holds = () => calls.filter((call) => call.command === "nova.params.hold").map((call) => call.args?.hold);
      // Covered under automation: the plugin holds the values.
      setVisibility("hidden");
      sink().output(gain.id, -12);
      sink().output(gain.id, -6);
      await frame();
      expect(holds()).toEqual([true]);
      expect(paramState(client, "gain").value).toBe(0);
      // Shown: the latest value at once.
      setVisibility("visible");
      await frame();
      expect(holds()).toEqual([true, false]);
      expect(paramState(client, "gain").value).toBe(-6);
      client.dispose();

      // A page that connects hidden says so once it is subscribed.
      setVisibility("hidden");
      const hidden = connectBrowser(bindings, { engine: fakeEngine().engine, signals: [] });
      const hiddenCalls = spy(hidden);
      await hidden.ready;
      expect(hiddenCalls.filter((call) => call.command === "nova.params.hold").map((call) => call.args?.hold)).toEqual([
        true,
      ]);
      hidden.dispose();

      // "live": every change while hidden, and nothing held.
      const live = fakeEngine();
      const follower = connectBrowser(bindings, { engine: live.engine, signals: [], hiddenParams: "live" });
      const liveCalls = spy(follower);
      await follower.ready;
      live.sink().output(gain.id, -3);
      await frame();
      expect(paramState(follower, "gain").value).toBe(-3);
      setVisibility("visible");
      expect(liveCalls.some((call) => call.command === "nova.params.hold")).toBe(false);
      follower.dispose();
    } finally {
      if (own) Object.defineProperty(document, "visibilityState", own);
      else delete (document as { visibilityState?: unknown }).visibilityState;
    }
  });

  it("routes notes, messages and parameters to the DSP, and its messages and outputs back", async () => {
    const meter: ParamSpec = { ...gain, key: "reduction", id: fnv1a32("reduction"), name: "Reduction", readonly: true };
    const { engine, sent, sink } = fakeEngine();
    const client = connectBrowser({ ...bindings, params: { gain, reduction: meter } }, { engine, signals: [] });
    await client.ready;

    client.playNote(60, 0.5);
    client.releaseNote(60);
    await frame();
    expect(sent.notes).toEqual([
      { on: true, key: 60, velocity: 0.5, channel: 0 },
      { on: false, key: 60, channel: 0 },
    ]);

    // Controllers and bend from the editor reach the DSP as MIDI.
    client.sendMidi([
      [0xb0, 1, 64],
      [0xe1, 0, 0x40],
    ]);
    await frame();
    expect(sent.midi).toEqual([
      [0xb0, 1, 64],
      [0xe1, 0, 0x40],
    ]);

    // MIDI the DSP receives reaches onMidi listeners, only while one listens.
    sink().midi?.([0xb0, 7, 100]);
    const heard: number[][] = [];
    const stopMidi = client.onMidi((message) => heard.push(message));
    await frame();
    sink().midi?.([0xb0, 1, 64]);
    stopMidi();
    await frame();
    sink().midi?.([0xb0, 1, 65]);
    expect(heard).toEqual([[0xb0, 1, 64]]);

    // Plugin data reaches the DSP (its prepare_data), the whole object each time.
    client.setData({ scale: "dorian" });
    client.setData({ root: 2 });
    await frame();
    expect(sent.data.slice(-1)[0]).toEqual({ scale: "dorian", root: 2 });

    client.sendMessage("panic", [1, 2]);
    await frame();
    expect(sent.messages).toEqual([[fnv1a32("panic"), [1, 2]]]);

    client.set("gain", -6);
    await frame();
    expect(sent.params.slice(-1)[0]).toEqual([gain.id, -6]);

    // The DSP's messages reach onMessage listeners for their name.
    const received: number[][] = [];
    const stop = client.onMessage("voices", (values) => received.push(values));
    sink().message(fnv1a32("voices"), [3, 0, 0, 0, 0, 0, 0, 0]);
    sink().message(fnv1a32("other"), [9]);
    expect(received).toEqual([[3, 0, 0, 0, 0, 0, 0, 0]]);
    stop();
    sink().message(fnv1a32("voices"), [4]);
    expect(received).toHaveLength(1);

    // A read-only output the DSP sets shows up in the store, and isn't echoed back.
    const before = sent.params.length;
    sink().output(meter.id, -3);
    expect(paramState(client, "reduction").value).toBe(-3);
    expect(sent.params).toHaveLength(before);
    client.dispose();
  });
});

describe("host-facing editor commands", () => {
  it("renames a parameter and asks for the host's parameter menu with its ID", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const calls = spy(client);
    await client.renameParam("gain", "Drive");
    // No host in a browser: Nova's own menu shows instead.
    expect(await client.showParamMenu("gain", 10, 20)).toBe(true);
    document.body.replaceChildren();
    expect(calls.find((call) => call.command === "nova.param.rename")?.args).toMatchObject({
      id: gain.id,
      name: "Drive",
    });
    expect(calls.find((call) => call.command === "nova.param.contextMenu")?.args).toMatchObject({
      id: gain.id,
      x: 10,
      y: 20,
    });
    client.dispose();
  });
});

describe("controls for the host", () => {
  it("reports control boxes by parameter ID and hands control clicks over", async () => {
    const browser = createBrowserTransport(bindings, { onBatch: () => {} });
    const sent: { command: string; args?: Record<string, unknown> }[] = [];
    const transport = {
      ...browser,
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        sent.push({ command, args });
        if (command === "nova.param.layout") return { ok: true } as T;
        if (command === "nova.param.controlClick") return { handled: true } as T;
        const result = await browser.invoke<Record<string, unknown>>(command, args);
        if (command === "nova.hello") return { ...result, controlClicks: true } as T;
        return result as T;
      },
    };
    const client = connectNova(bindings, { signals: [], transport });
    expect(client.store.getState().controlClicks).toBe(false);
    await client.ready;
    expect(client.store.getState().controlClicks).toBe(true);
    client.reportControls([
      { key: "gain", x: 1, y: 2, width: 30, height: 40 },
      { key: "not-a-param", x: 0, y: 0, width: 5, height: 5 },
    ]);
    expect(await client.controlClick("gain", true)).toBe(true);
    expect(sent.find((call) => call.command === "nova.param.layout")?.args).toEqual({
      controls: [[gain.id, 1, 2, 30, 40]],
      scale: window.devicePixelRatio || 1,
    });
    expect(sent.find((call) => call.command === "nova.param.controlClick")?.args).toEqual({
      id: gain.id,
      secondary: true,
    });
    client.dispose();
  });

  it("learns MIDI controllers by parameter ID and reads the map back by key", async () => {
    const browser = createBrowserTransport(bindings, { onBatch: () => {} });
    const sent: { command: string; args?: Record<string, unknown> }[] = [];
    const transport = {
      ...browser,
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        sent.push({ command, args });
        if (command.startsWith("nova.midi.") && command !== "nova.midi.listen") {
          return {
            learn: true,
            learning: command === "nova.midi.learn" ? gain.id : null,
            assignments: [
              { id: gain.id, channel: null, controller: "cc7" },
              { id: 0xdead, channel: 3, controller: "cc1" },
            ],
          } as T;
        }
        return browser.invoke<T>(command, args);
      },
    };
    const client = connectNova(bindings, { signals: [], transport });
    await client.ready;
    const learning = await client.learnMidi("gain");
    expect(sent.find((call) => call.command === "nova.midi.learn")?.args).toEqual({ id: gain.id, on: true });
    expect(learning?.learning).toBe("gain");
    // An ID the editor doesn't know (a parameter added since) is left out.
    expect(learning?.assignments).toEqual([{ key: "gain", channel: null, controller: "cc7" }]);
    expect((await client.forgetMidi("gain"))?.learning).toBeNull();
    expect(sent.find((call) => call.command === "nova.midi.forget")?.args).toEqual({ id: gain.id });
    client.dispose();
  });

  it("resolves MIDI learn null without a plugin that learns", async () => {
    const browser = createBrowserTransport(bindings, { onBatch: () => {} });
    const transport = {
      ...browser,
      invoke: <T>(command: string, args?: Record<string, unknown>): Promise<T> =>
        command.startsWith("nova.midi.")
          ? Promise.reject(new Error("MIDI learn is off"))
          : browser.invoke<T>(command, args),
    };
    const client = connectNova(bindings, { signals: [], transport });
    await client.ready;
    expect(await client.learnMidi("gain")).toBeNull();
    expect(await client.midiMap()).toBeNull();
    client.dispose();
  });

  it("lets a parameter wait to learn in browser mode, where no controller arrives", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    expect(await client.midiMap()).toEqual({ learn: true, learning: null, assignments: [] });
    expect(await client.learnMidi("gain")).toEqual({ learn: true, learning: "gain", assignments: [] });
    expect(await client.midiMap()).toEqual({ learn: true, learning: "gain", assignments: [] });
    expect(await client.learnMidi("gain", false)).toEqual({ learn: true, learning: null, assignments: [] });
    await client.learnMidi("gain");
    expect(await client.forgetMidi("gain")).toEqual({ learn: true, learning: null, assignments: [] });
    client.dispose();
  });

  it("takes the control boxes in browser mode, which has no host to ask for them", async () => {
    const transport = createBrowserTransport(bindings, { onBatch: () => {} });
    await expect(
      transport.invoke("nova.param.layout", { controls: [[gain.id, 0, 0, 40, 40]], scale: 1 }),
    ).resolves.toEqual({ ok: true });
    await expect(transport.invoke("nova.param.controlClick", { id: gain.id, secondary: false })).resolves.toEqual({
      handled: false,
    });
    transport.stop();
  });

  it("resolves a control click false when the plugin can't take it", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    expect(client.store.getState().controlClicks).toBe(false);
    expect(await client.controlClick("gain", false)).toBe(false);
    client.dispose();
  });
});

describe("host indications", () => {
  it("arrive with hello and as pushes, by parameter key", async () => {
    const browser = createBrowserTransport(bindings, { onBatch: () => {} });
    let channel: { onmessage?: (message: unknown) => void } | undefined;
    const mapped = {
      mapped: true,
      mappingColor: [255, 0, 0, 255],
      label: "Knob 1",
      description: null,
      automation: "none",
      automationColor: null,
    };
    const transport = {
      ...browser,
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        const result = await browser.invoke<Record<string, unknown>>(command, args);
        if (command === "nova.params.subscribe") channel = args?.channel as typeof channel;
        if (command === "nova.hello") return { ...result, indications: { gain: mapped } } as T;
        return result as T;
      },
    };
    const client = connectNova(bindings, { signals: [], transport });
    await client.ready;
    expect(client.store.getState().indications.gain).toEqual(mapped);
    const playing = { ...mapped, mapped: false, mappingColor: null, label: null, automation: "playing" };
    channel?.onmessage?.({ type: "indications", indications: { gain: playing } });
    expect(client.store.getState().indications.gain?.automation).toBe("playing");
    channel?.onmessage?.({ type: "indications", indications: {} });
    expect(client.store.getState().indications.gain).toBeUndefined();
    client.dispose();
  });
});

describe("user scale", () => {
  it("comes back with hello, zooms the page and is saved through the native command", async () => {
    const browser = createBrowserTransport(bindings, { onBatch: () => {} });
    const calls: [string, unknown][] = [];
    const transport = {
      ...browser,
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        calls.push([command, args]);
        const result = await browser.invoke<Record<string, unknown>>(command, args);
        if (command === "nova.hello") return { ...result, userScale: 1.5 } as T;
        return result as T;
      },
    };
    const client = connectNova(bindings, { signals: [], transport });
    await client.ready;
    expect(client.store.getState().userScale).toBe(1.5);
    expect(document.documentElement.style.getPropertyValue("zoom")).toBe("1.5");
    await client.setUserScale(9);
    expect(client.store.getState().userScale).toBe(3);
    expect(calls).toContainEqual(["nova.window.setUserScale", { scale: 3 }]);
    await client.setUserScale(1);
    expect(document.documentElement.style.getPropertyValue("zoom")).toBe("");
    client.dispose();
  });
});

describe("host modulation", () => {
  it("arrives with hello and as pushes, by parameter key", async () => {
    const browser = createBrowserTransport(bindings, { onBatch: () => {} });
    let channel: { onmessage?: (message: unknown) => void } | undefined;
    const transport = {
      ...browser,
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        const result = await browser.invoke<Record<string, unknown>>(command, args);
        if (command === "nova.params.subscribe") channel = args?.channel as typeof channel;
        if (command === "nova.hello") return { ...result, modulation: { gain: -6 } } as T;
        return result as T;
      },
    };
    const client = connectNova(bindings, { signals: [], transport });
    await client.ready;
    expect(client.store.getState().modulation.gain).toBe(-6);
    channel?.onmessage?.({ type: "modulation", modulation: {} });
    expect(client.store.getState().modulation.gain).toBeUndefined();
    client.dispose();
  });
});

describe("SysEx", () => {
  it("is sent as a command and heard only while listening", async () => {
    const browser = createBrowserTransport(bindings, { onBatch: () => {} });
    let channel: { onmessage?: (message: unknown) => void } | undefined;
    const calls: [string, unknown][] = [];
    const transport = {
      ...browser,
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command.startsWith("nova.midi.")) calls.push([command, args]);
        const result = await browser.invoke<T>(command, args);
        if (command === "nova.params.subscribe") channel = args?.channel as typeof channel;
        return result;
      },
    };
    const client = connectNova(bindings, { signals: [], transport });
    await client.ready;
    expect(await client.sendSysex(new Uint8Array([0xf0, 0x7d, 1, 0xf7]))).toBe(true);
    expect(calls).toContainEqual(["nova.midi.sysex", { bytes: [0xf0, 0x7d, 1, 0xf7] }]);

    const heard: number[][] = [];
    const stopSysex = client.onSysex((bytes) => heard.push(bytes));
    const stopMidi = client.onMidi(() => undefined);
    channel?.onmessage?.({ type: "sysex", messages: [[0xf0, 0x42, 0xf7]] });
    expect(heard).toEqual([[0xf0, 0x42, 0xf7]]);
    // Listening stays on until the last MIDI or SysEx listener goes.
    stopSysex();
    expect(calls.filter(([command]) => command === "nova.midi.listen")).toEqual([["nova.midi.listen", { on: true }]]);
    stopMidi();
    expect(calls.slice(-1)[0]).toEqual(["nova.midi.listen", { on: false }]);
    client.dispose();
  });
});

describe("binary messages and requests", () => {
  /** An engine whose DSP answers each request with its bytes reversed. */
  function echoEngine() {
    let sink: WebEngineSink | undefined;
    const plain: [number, number[]][] = [];
    const engine: BrowserEngine = {
      connect: (next) => {
        sink = next;
      },
      setParam: () => undefined,
      notes: () => undefined,
      midi: () => undefined,
      data: () => undefined,
      message: () => undefined,
      bytes: (tag, id, bytes) => {
        if (id === 0) plain.push([tag, [...bytes]]);
        // Answered asynchronously, as the worklet does with the next render quantum.
        else setTimeout(() => sink?.bytes?.(tag, id, Uint8Array.from([...bytes].reverse())), 0);
      },
    };
    return { engine, plain, sink: () => sink! };
  }

  it("resolves requests with the DSP's answer, sends plain bytes and hears the DSP's", async () => {
    const { engine, plain, sink } = echoEngine();
    const client = connectBrowser(bindings, { engine, signals: [] });
    await client.ready;
    const [first, second] = await Promise.all([
      client.request("wave", new Uint8Array([1, 2, 3])),
      client.request("wave", [9, 8]),
    ]);
    expect([...first]).toEqual([3, 2, 1]);
    expect([...second]).toEqual([8, 9]);

    expect(await client.sendBytes("load", new Uint8Array([7, 7]).buffer)).toBe(true);
    expect(plain).toEqual([[fnv1a32("load"), [7, 7]]]);
    expect(await client.sendBytes("big", new Uint8Array(64 * 1024 + 1))).toBe(false);

    const heard: number[][] = [];
    const stop = client.onBytes("scope", (bytes) => heard.push([...bytes]));
    sink().bytes?.(fnv1a32("scope"), 0, new Uint8Array([4, 5]));
    sink().bytes?.(fnv1a32("other"), 0, new Uint8Array([6]));
    // An answer nobody waits for (timed out) isn't mistaken for a message.
    sink().bytes?.(fnv1a32("scope"), 999, new Uint8Array([1]));
    stop();
    sink().bytes?.(fnv1a32("scope"), 0, new Uint8Array([7]));
    expect(heard).toEqual([[4, 5]]);
    client.dispose();
  });

  it("decodes native base64 pushes and times a request out when the DSP doesn't answer", async () => {
    const browser = createBrowserTransport(bindings, { onBatch: () => {} });
    let channel: { onmessage?: (message: unknown) => void } | undefined;
    const requests: Record<string, unknown>[] = [];
    const transport = {
      ...browser,
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === "nova.message.sendBytes") {
          requests.push(args ?? {});
          return { ok: true } as T;
        }
        const result = await browser.invoke<T>(command, args);
        if (command === "nova.params.subscribe") channel = args?.channel as typeof channel;
        return result;
      },
    };
    const client = connectNova(bindings, { signals: [], transport });
    await client.ready;
    const answer = client.request("peaks", [1]);
    await frame();
    // What the plugin's editor pushes: [tag, id, base64].
    const { id, tag, bytes } = requests[0] as { id: number; tag: number; bytes: string };
    expect(tag).toBe(fnv1a32("peaks"));
    expect(bytes).toBe(bufferToBase64(new Uint8Array([1]).buffer));
    channel?.onmessage?.({ type: "bytes", messages: [[tag, id, bufferToBase64(new Uint8Array([0, 255]).buffer)]] });
    expect([...(await answer)]).toEqual([0, 255]);

    await expect(client.request("peaks", [], { timeoutMs: 10 })).rejects.toThrow(/no answer/);
    client.dispose();
  });

  it("fail fast in the preview without a DSP, which measures no load", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    await expect(client.request("anything")).rejects.toThrow(/no DSP/);
    expect(await client.sendBytes("anything", [1])).toBe(false);
    expect(await client.cpuLoad()).toEqual({ load: 0, overruns: 0, active: false });
    client.dispose();
  });
});

describe("calls to the main-thread side", () => {
  it("resolve with the plugin's answer, reject with its error, and hear its events", async () => {
    const browser = createBrowserTransport(bindings, { onBatch: () => {} });
    let channel: { onmessage?: (message: unknown) => void } | undefined;
    const calls: Record<string, unknown>[] = [];
    const transport = {
      ...browser,
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === "nova.main.call") {
          calls.push(args ?? {});
          if (args?.name !== "activate") throw new Error(`no call ${String(args?.name)}`);
          return { result: { accepted: true } } as T;
        }
        const result = await browser.invoke<T>(command, args);
        if (command === "nova.params.subscribe") channel = args?.channel as typeof channel;
        return result;
      },
    };
    const client = connectNova(bindings, { signals: [], transport });
    await client.ready;
    expect(await client.callMain("activate", { key: "ABC" })).toEqual({ accepted: true });
    await expect(client.callMain("refund")).rejects.toThrow(/no call refund/);
    expect(calls).toEqual([
      { name: "activate", args: { key: "ABC" } },
      { name: "refund", args: null },
    ]);

    const heard: unknown[] = [];
    const stop = client.onEvent("licence", (value) => heard.push(value));
    channel?.onmessage?.({
      type: "events",
      events: [
        ["licence", { licensed: true }],
        ["other", 1],
      ],
    });
    stop();
    channel?.onmessage?.({ type: "events", events: [["licence", { licensed: false }]] });
    expect(heard).toEqual([{ licensed: true }]);
    client.dispose();
  });

  it("fail in the browser preview, which has no main-thread side", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    await expect(client.callMain("activate")).rejects.toThrow(/no main-thread side/);
    await expect(client.revealPath("/Users")).rejects.toThrow(/no file manager/);
    await expect(client.dragFiles(["/Users/take.wav"])).rejects.toThrow(/no dragging files out/);
    client.dispose();
  });
});

describe("files dropped from other apps", () => {
  /** A drop event as a WebView fires one for files from another app. */
  function fileDrop(target: Element, x: number, y: number) {
    const event = new Event("drop", { bubbles: true, cancelable: true });
    Object.assign(event, { clientX: x, clientY: y });
    Object.defineProperty(event, "dataTransfer", { value: { types: ["Files"], files: { length: 1 } } });
    target.dispatchEvent(event);
    return event;
  }

  it("turn drops on, pair the page's drop with the plugin's paths in either order, and turn them off", async () => {
    const browser = createBrowserTransport(bindings, { onBatch: () => {} });
    let channel: { onmessage?: (message: unknown) => void } | undefined;
    const accepted: unknown[] = [];
    const transport = {
      ...browser,
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === "nova.fileDrop.accept") {
          accepted.push(args?.extensions);
          return { ok: true } as T;
        }
        const result = await browser.invoke<T>(command, args);
        if (command === "nova.params.subscribe") channel = args?.channel as typeof channel;
        return result;
      },
    };
    const client = connectNova(bindings, { signals: [], transport });
    await client.ready;
    const pad = document.createElement("div");
    document.body.append(pad);
    const drops: { paths: string[]; x: number; target: Element | null }[] = [];
    const stop = client.onFileDrop((drop) => drops.push(drop), { extensions: ["wav"] });
    expect(accepted).toEqual([["wav"]]);

    // The page's drop first, then the paths; it isn't left to navigate the editor.
    expect(fileDrop(pad, 40, 12).defaultPrevented).toBe(true);
    channel?.onmessage?.({ type: "fileDrop", paths: ["/samples/Kick.wav"] });
    // The paths first, then the page's drop.
    channel?.onmessage?.({ type: "fileDrop", paths: ["/samples/Snare.wav"] });
    fileDrop(pad, 80, 12);
    // Files the plugin didn't take: nothing is delivered.
    fileDrop(pad, 0, 0);
    channel?.onmessage?.({ type: "fileDrop", paths: [] });
    expect(drops.map(({ paths, x, target }) => [paths, x, target === pad])).toEqual([
      [["/samples/Kick.wav"], 40, true],
      [["/samples/Snare.wav"], 80, true],
    ]);

    stop();
    expect(accepted).toEqual([["wav"], null]);
    expect(fileDrop(pad, 1, 1).defaultPrevented).toBe(false);
    pad.remove();
    client.dispose();
  });
});

describe("the browser mode standing in for the plugin", () => {
  it("records a loaded or saved user preset by name, as the plugin does", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const path = await client.saveUserPreset("Quiet");
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect((client.store.getState().editorState.nova as { preset?: string }).preset).toBe("Quiet");
    client.setEditorState({ nova: { preset: "other" } });
    await client.loadUserPreset(path);
    expect((client.store.getState().editorState.nova as { preset?: string }).preset).toBe("Quiet");
    client.dispose();
  });

  it("rejects commands the browser mode doesn't know, and answers host plumbing", async () => {
    const transport = createBrowserTransport(bindings, { onBatch: () => undefined });
    await expect(transport.invoke("nova.no.such.command")).rejects.toThrow(/unknown command/);
    await expect(transport.invoke("toString")).rejects.toThrow(/unknown command/);
    await expect(transport.invoke("focus_host_window")).resolves.toEqual({ ok: true });
    await expect(transport.invoke("write_to_log", { entry: {} })).resolves.toEqual({ ok: true });
    transport.stop();
  });

  it("retries a signal subscription that failed", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const invoke = client.runtime.invoke.bind(client.runtime);
    let fail = true;
    const subscriptions: unknown[] = [];
    (client.runtime as { invoke: typeof invoke }).invoke = (command: string, args?: Record<string, unknown>) => {
      if (command === "nova.signals.subscribe") {
        subscriptions.push(args?.signals);
        if (fail) return Promise.reject(new Error("busy"));
      }
      return invoke(command, args as never);
    };
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    const release = client.retainSignal("output.peak");
    await frame();
    expect(subscriptions).toHaveLength(1);
    expect(warn).toHaveBeenCalledWith("[nova] nova.signals.subscribe failed: busy");
    fail = false;
    // The same set again: a failed request wasn't taken as sent.
    await client.subscribeSignals([]);
    expect(subscriptions).toEqual([["output.peak"], ["output.peak"]]);
    release();
    warn.mockRestore();
    client.dispose();
  });

  it("reports a failed begin or end instead of leaving an unhandled rejection", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const invoke = client.runtime.invoke.bind(client.runtime);
    (client.runtime as { invoke: typeof invoke }).invoke = (command: string, args?: Record<string, unknown>) =>
      command === "nova.param.begin" || command === "nova.param.end"
        ? Promise.reject(new Error("gone"))
        : invoke(command, args as never);
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    client.begin("gain");
    client.end("gain");
    await frame();
    expect(warn.mock.calls.map(([message]): unknown => message)).toEqual([
      "[nova] nova.param.begin failed: gone",
      "[nova] nova.param.end failed: gone",
    ]);
    warn.mockRestore();
    client.dispose();
  });

  it("logs failed fire-and-forget calls by command and keeps the editor's state", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const invoke = client.runtime.invoke.bind(client.runtime);
    (client.runtime as { invoke: typeof invoke }).invoke = (command: string, args?: Record<string, unknown>) =>
      ["nova.param.set", "nova.param.reset", "nova.data.set", "nova.window.setUserScale"].includes(command)
        ? Promise.reject(new Error("closing"))
        : invoke(command, args as never);
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    client.set("gain", -6);
    client.reset("gain");
    client.setData({ scale: "minor" });
    await client.setUserScale(2);
    await frame();
    expect(warn.mock.calls.map(([message]): unknown => message).sort()).toEqual([
      "[nova] nova.data.set failed: closing",
      "[nova] nova.param.reset failed: closing",
      "[nova] nova.param.set failed: closing",
      "[nova] nova.window.setUserScale failed: closing",
    ]);
    // The optimistic values stay: the plugin's next push corrects them if needed.
    expect(paramState(client, "gain").value).toBe(-6);
    expect(client.store.getState().data).toEqual({ scale: "minor" });
    expect(client.store.getState().userScale).toBe(2);
    warn.mockRestore();
    client.dispose();
  });
});

describe("processor fault", () => {
  it("arrives with hello and as pushes, and reload asks the plugin", async () => {
    const browser = createBrowserTransport(bindings, { onBatch: () => {} });
    let channel: { onmessage?: (message: unknown) => void } | undefined;
    const calls: string[] = [];
    const transport = {
      ...browser,
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        calls.push(command);
        if (command === "nova.fault.reload") return { ok: true } as T;
        const result = await browser.invoke<Record<string, unknown>>(command, args);
        if (command === "nova.params.subscribe") channel = args?.channel as typeof channel;
        if (command === "nova.hello") return { ...result, fault: { message: "dsp" } } as T;
        return result as T;
      },
    };
    const client = connectNova(bindings, { signals: [], transport });
    await client.ready;
    expect(client.store.getState().fault).toEqual({ message: "dsp" });
    expect(await client.reload()).toBe(true);
    expect(calls).toContain("nova.fault.reload");
    channel?.onmessage?.({ type: "fault", fault: null });
    expect(client.store.getState().fault).toBeNull();
    channel?.onmessage?.({ type: "fault", fault: { message: null } });
    expect(client.store.getState().fault).toEqual({ message: null });
    client.dispose();
  });

  it("is never set in the browser mode, where reload asks nothing", async () => {
    const transport = createBrowserTransport(bindings, { onBatch: () => {} });
    const client = connectNova(bindings, { signals: [], transport });
    await client.ready;
    expect(client.store.getState().fault).toBeNull();
    expect(await client.reload()).toBe(false);
    client.dispose();
  });

  it("resolves reload false when the call fails", async () => {
    const browser = createBrowserTransport(bindings, { onBatch: () => {} });
    const transport = {
      ...browser,
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === "nova.fault.reload") throw new Error("closing");
        return browser.invoke<T>(command, args);
      },
    };
    const client = connectNova(bindings, { signals: [], transport });
    await client.ready;
    expect(await client.reload()).toBe(false);
    client.dispose();
  });
});
