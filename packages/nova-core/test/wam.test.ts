// @vitest-environment happy-dom
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import { fnv1a32 } from "../src/ids";
import type { ParamSpec } from "../src/params";
import { MAX_PAYLOAD_BYTES } from "../src/payload";
import type { GeneratedBindings } from "../src/types";
import type * as Wam from "../src/wam";
import { decodeEngineCall, decodeSinkCall } from "../src/wam-gui";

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
    id: "com.test.fx",
    name: "Fx",
    vendor: "Test",
    kind: "effect",
    stateVersion: 1,
    ui: { option: "dom", size: [400, 300], allowedOrigins: [] },
  },
  params: { gain },
  signals: {},
};

describe("messages between a WAM and its editor page", () => {
  it("decodes each engine call with its arguments", () => {
    const bytes = Uint8Array.of(1, 2);
    expect(decodeEngineCall({ novaWam: "hello", args: [] })).toEqual({ novaWam: "hello", args: [] });
    expect(decodeEngineCall({ novaWam: "setParam", args: [7, 0.5] })).toEqual({ novaWam: "setParam", args: [7, 0.5] });
    expect(decodeEngineCall({ novaWam: "notes", args: [[{ on: true, key: 60 }]] })).toEqual({
      novaWam: "notes",
      args: [[{ on: true, key: 60 }]],
    });
    expect(decodeEngineCall({ novaWam: "midi", args: [[0xb0, 1, 64]] })).toEqual({
      novaWam: "midi",
      args: [[0xb0, 1, 64]],
    });
    expect(decodeEngineCall({ novaWam: "data", args: [{ a: 1 }] })).toEqual({ novaWam: "data", args: [{ a: 1 }] });
    expect(decodeEngineCall({ novaWam: "message", args: [3, [1, 2]] })).toEqual({
      novaWam: "message",
      args: [3, [1, 2]],
    });
    expect(decodeEngineCall({ novaWam: "bytes", args: [3, 0, bytes] })).toEqual({
      novaWam: "bytes",
      args: [3, 0, bytes],
    });
  });

  it("drops an engine call whose arguments don't fit", () => {
    const malformed: unknown[] = [
      null,
      "setParam",
      { novaWam: "setParam" },
      { novaWam: "setParam", args: ["gain", 1] },
      { novaWam: "setParam", args: "7,1" },
      { novaWam: "notes", args: [] },
      { novaWam: "notes", args: [[{ on: 1, key: 60 }]] },
      { novaWam: "midi", args: [] },
      { novaWam: "midi", args: [["a"]] },
      { novaWam: "data", args: [[1]] },
      { novaWam: "message", args: [3] },
      { novaWam: "bytes", args: [3, 0, [1, 2]] },
      { novaWam: "bytes", args: [3, 0, new Uint8Array(MAX_PAYLOAD_BYTES + 1)] },
      { novaWam: "dispose", args: [] },
    ];
    expect(malformed.map(decodeEngineCall)).toEqual(malformed.map(() => undefined));
  });

  it("decodes sink calls and drops the ones that don't fit", () => {
    const batch = new ArrayBuffer(8);
    expect(decodeSinkCall({ novaWamSink: "batch", args: [batch] })).toEqual({ novaWamSink: "batch", args: [batch] });
    expect(decodeSinkCall({ novaWamSink: "output", args: [7, -6] })).toEqual({ novaWamSink: "output", args: [7, -6] });
    expect(decodeSinkCall({ novaWamSink: "data", args: [{}] })).toEqual({ novaWamSink: "data", args: [{}] });
    const malformed: unknown[] = [
      undefined,
      { novaWamSink: "batch", args: ["AAAA"] },
      { novaWamSink: "batch" },
      { novaWamSink: "output", args: [7] },
      { novaWamSink: "message", args: [1, "x"] },
      { novaWamSink: "data", args: [null] },
      { novaWamSink: "bytes", args: [1, 0, new ArrayBuffer(1)] },
      { novaWam: "setParam", args: [7, 1] },
    ];
    expect(malformed.map(decodeSinkCall)).toEqual(malformed.map(() => undefined));
  });
});

type PortListener = (event: { data: unknown }) => void;

// The SDK's node class extends AudioWorkletNode when it loads, so the stand-in is in place
// before the WAM module is imported.
class FakeWorkletNode {
  private listeners = new Set<PortListener>();
  port = {
    addEventListener: (_type: string, listener: PortListener) => void this.listeners.add(listener),
    removeEventListener: (_type: string, listener: PortListener) => void this.listeners.delete(listener),
    postMessage: vi.fn(),
  };
  context = { currentTime: 2 };
  scheduleEvents = vi.fn();
  getState = async () => ({ params: { gain: -6 }, data: { mode: "wide" } });
  /** What the processor would post, to everything listening on the port. */
  post(data: unknown) {
    for (const listener of [...this.listeners]) listener({ data });
  }
  get listenerCount() {
    return this.listeners.size;
  }
}
let defineNovaWam: typeof Wam.defineNovaWam;
let wamEngine: typeof Wam.wamEngine;

beforeAll(async () => {
  vi.stubGlobal("AudioWorkletNode", FakeWorkletNode);
  ({ defineNovaWam, wamEngine } = await import("../src/wam"));
});
afterAll(() => vi.unstubAllGlobals());

describe("a WAM's editor frame", () => {
  /** The frame `createGui` makes, with a stand-in for the editor page's window. */
  async function editorFrame() {
    const Wam = defineNovaWam({ bindings, wasm: new ArrayBuffer(0), gui: "https://editor.example/index.html" });
    const wam = new Wam("group", {} as BaseAudioContext);
    const node = new FakeWorkletNode();
    wam.audioNode = node as never;
    wam.initialized = true;
    const frame = (await wam.createGui()) as HTMLIFrameElement;
    const editor = { postMessage: vi.fn() };
    Object.defineProperty(frame, "contentWindow", { value: editor });
    const post = (data: unknown, origin = "https://editor.example", source: unknown = editor) =>
      window.dispatchEvent(new MessageEvent("message", { data, origin, source: source as never }));
    return { wam, node, frame, editor, post };
  }

  it("opens the editor page as a WAM's GUI, at the editor's size", async () => {
    const { frame } = await editorFrame();
    expect(frame.src).toBe("https://editor.example/index.html?wam=1");
    expect([frame.style.width, frame.style.height]).toEqual(["400px", "300px"]);
  });

  it("passes the editor page's calls on to the WAM", async () => {
    const { node, post, wam, frame } = await editorFrame();
    post({ novaWam: "setParam", args: [gain.id, -12] });
    post({ novaWam: "midi", args: [[0xb0, 1, 64]] });
    post({ novaWam: "data", args: [{ mode: "wide" }] });
    expect(node.port.postMessage.mock.calls).toEqual([
      [{ nova: "param", id: gain.id, value: -12, editor: expect.any(Number) as number }],
      [{ nova: "data", data: { mode: "wide" }, editor: expect.any(Number) as number }],
    ]);
    expect(node.scheduleEvents).toHaveBeenCalledWith({ type: "wam-midi", time: 2, data: { bytes: [0xb0, 1, 64] } });
    wam.destroyGui(frame);
    post({ novaWam: "setParam", args: [gain.id, 0] });
    expect(node.port.postMessage).toHaveBeenCalledTimes(2);
  });

  it("shows a page that says hello the WAM's values and data, at the page's origin only", async () => {
    const { editor, post, wam, frame } = await editorFrame();
    post({ novaWam: "hello", args: [] });
    await vi.waitFor(() => expect(editor.postMessage).toHaveBeenCalledTimes(2));
    expect(editor.postMessage.mock.calls).toEqual([
      [{ novaWamSink: "output", args: [gain.id, -6] }, "https://editor.example"],
      [{ novaWamSink: "data", args: [{ mode: "wide" }] }, "https://editor.example"],
    ]);
    wam.destroyGui(frame);
  });

  it("shows the page the state a host restores while it is open", async () => {
    const { editor, node, post, wam, frame } = await editorFrame();
    post({ novaWam: "hello", args: [] });
    await vi.waitFor(() => expect(editor.postMessage).toHaveBeenCalledTimes(2));
    editor.postMessage.mockClear();
    // What the processor posts for a `setState`: the data, then the values a render found
    // changed.
    node.post({ nova: "data", data: { mode: "narrow" } });
    node.post({ nova: "params", values: [[gain.id, 3]] });
    expect(editor.postMessage.mock.calls).toEqual([
      [{ novaWamSink: "data", args: [{ mode: "narrow" }] }, "https://editor.example"],
      [{ novaWamSink: "output", args: [gain.id, 3] }, "https://editor.example"],
    ]);
    wam.destroyGui(frame);
  });

  it("ignores another origin, another window and calls that don't fit", async () => {
    const { node, post, wam, frame } = await editorFrame();
    // The frame was navigated to another site.
    post({ novaWam: "setParam", args: [gain.id, -12] }, "https://elsewhere.example");
    // Some other window on the page.
    post({ novaWam: "setParam", args: [gain.id, -12] }, "https://editor.example", {});
    post({ novaWam: "midi", args: [] });
    post({ novaWam: "notes", args: [undefined] });
    post({ novaWam: "message", args: [1] });
    expect(node.scheduleEvents).not.toHaveBeenCalled();
    expect(node.port.postMessage).not.toHaveBeenCalled();
    wam.destroyGui(frame);
  });
});

describe("an editor's engine on a WAM's node", () => {
  /** An engine on a fresh node, with a sink that records what it is told. */
  function connected() {
    const node = new FakeWorkletNode();
    const engine = wamEngine(node as never);
    const sink = { batch: vi.fn(), output: vi.fn(), message: vi.fn(), bytes: vi.fn(), data: vi.fn() };
    engine.connect(sink);
    return { node, engine, sink };
  }
  /** The token the node's last parameter change came under. */
  const tokenOf = (node: FakeWorkletNode) => (node.port.postMessage.mock.lastCall?.[0] as { editor: number }).editor;

  it("refuses a node that isn't a Nova WAM's", () => {
    expect(() => wamEngine({} as never)).toThrow("wamEngine needs a Nova WAM's audio node");
  });

  it("passes what the processor posts on to the sink", () => {
    const { node, sink } = connected();
    const batch = new ArrayBuffer(4);
    // One event record: an output (kind 0), parameter 9 at 0.5.
    const events = new DataView(new ArrayBuffer(9));
    events.setUint32(1, 9, true);
    events.setFloat32(5, 0.5, true);
    node.post({ nova: "batch", bytes: batch });
    node.post({ nova: "events", bytes: events.buffer });
    node.post({ nova: "params", values: [[gain.id, -12]] });
    node.post({ nova: "data", data: { mode: "wide" } });
    // The SDK's own messages share the port.
    node.post({ id: 3, response: "get/state" });
    expect(sink.batch.mock.calls).toEqual([[batch]]);
    expect(sink.output.mock.calls).toEqual([
      [9, 0.5],
      [gain.id, -12],
    ]);
    expect(sink.data.mock.calls).toEqual([[{ mode: "wide" }]]);
  });

  it("posts a binary message of up to the limit, and throws for one byte more", () => {
    const { node, engine } = connected();
    const largest = new Uint8Array(MAX_PAYLOAD_BYTES);
    engine.bytes?.(3, 1, largest);
    expect(node.port.postMessage.mock.calls).toEqual([[{ nova: "bytes", tag: 3, id: 1, bytes: largest }]]);
    expect(() => engine.bytes?.(3, 2, new Uint8Array(MAX_PAYLOAD_BYTES + 1))).toThrow(
      new RangeError("a binary message carries at most 65536 bytes"),
    );
    expect(node.port.postMessage).toHaveBeenCalledTimes(1);
  });

  it("doesn't hear its own parameter change back, and follows another editor's", () => {
    const { node, engine, sink } = connected();
    engine.setParam(gain.id, -12);
    const own = tokenOf(node);
    node.post({ nova: "params", values: [[gain.id, -12]], editor: own });
    expect(sink.output).not.toHaveBeenCalled();
    node.post({ nova: "params", values: [[gain.id, -20]], editor: own + 1 });
    expect(sink.output.mock.calls).toEqual([[gain.id, -20]]);
  });

  it("doesn't hear its own plugin data back, and follows another editor's", () => {
    const { node, engine, sink } = connected();
    engine.data({ mode: "wide" });
    const own = tokenOf(node);
    expect(node.port.postMessage.mock.lastCall).toEqual([{ nova: "data", data: { mode: "wide" }, editor: own }]);
    node.post({ nova: "data", data: { mode: "wide" }, editor: own });
    expect(sink.data).not.toHaveBeenCalled();
    node.post({ nova: "data", data: { mode: "narrow" }, editor: own + 1 });
    expect(sink.data.mock.calls).toEqual([[{ mode: "narrow" }]]);
  });

  it("follows a host's change that lands right after its own", () => {
    const { node, engine, sink } = connected();
    engine.setParam(gain.id, -12);
    node.post({ nova: "params", values: [[gain.id, -12]], editor: tokenOf(node) });
    // The host's automation takes over as the knob is released.
    node.post({ nova: "params", values: [[gain.id, -30]] });
    expect(sink.output.mock.calls).toEqual([[gain.id, -30]]);
  });

  it("gives each engine on a node its own token", () => {
    const node = new FakeWorkletNode();
    wamEngine(node as never).setParam(gain.id, 1);
    const first = tokenOf(node);
    wamEngine(node as never).setParam(gain.id, 1);
    expect(tokenOf(node)).not.toBe(first);
  });

  it("listens once however often it connects, and not at all once disconnected", () => {
    const { node, engine, sink } = connected();
    const second = { ...sink, output: vi.fn() };
    engine.connect(second);
    expect(node.listenerCount).toBe(1);
    node.post({ nova: "params", values: [[gain.id, -3]] });
    expect(sink.output).not.toHaveBeenCalled();
    expect(second.output.mock.calls).toEqual([[gain.id, -3]]);
    engine.disconnect?.();
    expect(node.listenerCount).toBe(0);
  });
});

describe("a WAM whose WebAssembly couldn't be fetched", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("fetches it again for the next instance", async () => {
    const fetched = vi.fn(async () => ({ ok: false, status: 503 }));
    vi.stubGlobal("fetch", fetched);
    const Wam = defineNovaWam({ bindings, wasm: "/plugin.wasm" });
    const context = { audioWorklet: { addModule: async () => undefined } } as unknown as BaseAudioContext;
    for (const attempt of [1, 2]) {
      await expect(new Wam("group", context).createAudioNode()).rejects.toThrow("couldn't load /plugin.wasm: HTTP 503");
      expect(fetched).toHaveBeenCalledTimes(attempt);
    }
  });
});
