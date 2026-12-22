// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from "vitest";

import { MAX_PAYLOAD_BYTES } from "../src/payload";
import type { GeneratedBindings } from "../src/types";
import { wamGuiEngine } from "../src/wam-gui";
import { createWebEngine, decodeWebEvents, noteMessage } from "../src/web";

const bindings: GeneratedBindings = {
  plugin: {
    id: "com.test.fx",
    name: "Fx",
    vendor: "Test",
    kind: "effect",
    stateVersion: 1,
    ui: { option: "dom", size: [400, 300], allowedOrigins: [] },
  },
  params: {},
  signals: {},
};

afterEach(() => vi.unstubAllGlobals());

/** The Web Audio createWebEngine needs: the worklet node answers `answer` ("ready"
 * unless the test says otherwise). */
function fakeAudio(answer: { type: string; message?: string } = { type: "ready" }) {
  const started: { stopped: boolean }[] = [];
  class FakeNode {
    port = { onmessage: null as ((event: MessageEvent) => void) | null, postMessage: () => undefined };
    onprocessorerror: (() => void) | null = null;
    constructor() {
      queueMicrotask(() => this.port.onmessage?.({ data: answer } as MessageEvent));
    }
    connect() {}
    disconnect() {}
  }
  vi.stubGlobal("AudioWorkletNode", FakeNode);
  const context = {
    state: "running",
    destination: {},
    audioWorklet: { addModule: async () => undefined },
    resume: async () => undefined,
    close: vi.fn(async () => undefined),
    decodeAudioData: async () => ({}) as AudioBuffer,
    createBufferSource: () => {
      const source = {
        stopped: false,
        buffer: null,
        loop: false,
        connect() {},
        disconnect() {},
        start() {
          started.push(source);
        },
        stop() {
          source.stopped = true;
        },
      };
      return source;
    },
  };
  return { context: context as unknown as AudioContext, started, closed: context.close };
}

describe("a web engine that fails to start", () => {
  const badAbi = { type: "error", message: "plugin.wasm has ABI 2, the page expects 3" };

  it("closes the AudioContext it made", async () => {
    const { context, closed } = fakeAudio(badAbi);
    vi.stubGlobal("AudioContext", function AudioContext() {
      return context;
    });
    await expect(createWebEngine({ bindings, wasm: new ArrayBuffer(8) })).rejects.toThrow(badAbi.message);
    expect(closed).toHaveBeenCalledTimes(1);
  });

  it("closes it when the plugin can't be fetched, too", async () => {
    const { context, closed } = fakeAudio();
    vi.stubGlobal("AudioContext", function AudioContext() {
      return context;
    });
    vi.stubGlobal("fetch", async () => ({ ok: false, status: 404 }));
    await expect(createWebEngine({ bindings, wasm: "/plugin.wasm" })).rejects.toThrow(
      "couldn't load /plugin.wasm: HTTP 404",
    );
    expect(closed).toHaveBeenCalledTimes(1);
  });

  it("leaves a context the caller passed open", async () => {
    const { context, closed } = fakeAudio(badAbi);
    await expect(createWebEngine({ bindings, wasm: new ArrayBuffer(8), context })).rejects.toThrow(badAbi.message);
    expect(closed).not.toHaveBeenCalled();
  });
});

describe("notes as MIDI", () => {
  it("become note-on and note-off messages on the note's channel", () => {
    expect(noteMessage({ on: true, key: 60 })).toEqual([0x90, 60, 102]);
    expect(noteMessage({ on: true, key: 61, velocity: 1, channel: 3 })).toEqual([0x93, 61, 127]);
    expect(noteMessage({ on: false, key: 60, velocity: 0 })).toEqual([0x80, 60, 0]);
  });

  it("never send a note-on at velocity 0, which would be a note-off", () => {
    expect(noteMessage({ on: true, key: 60, velocity: 0 })).toEqual([0x90, 60, 1]);
  });
});

describe("web engine events", () => {
  it("decodes outputs and messages", () => {
    const bytes = new ArrayBuffer(1 + 8 + 1 + 36);
    const view = new DataView(bytes);
    view.setUint8(0, 0);
    view.setUint32(1, 0xabcd, true);
    view.setFloat32(5, 6.5, true);
    view.setUint8(9, 1);
    view.setUint32(10, 42, true);
    for (let index = 0; index < 8; index += 1) view.setFloat32(14 + index * 4, index, true);
    const outputs: [number, number][] = [];
    const messages: [number, number[]][] = [];
    decodeWebEvents(bytes, {
      output: (id, value) => outputs.push([id, value]),
      message: (tag, values) => messages.push([tag, values]),
    });
    expect(outputs).toEqual([[0xabcd, 6.5]]);
    expect(messages).toEqual([[42, [0, 1, 2, 3, 4, 5, 6, 7]]]);
  });

  it("decodes binary messages and answers", () => {
    // web.rs: 2, tag, id, len, bytes.
    const bytes = new ArrayBuffer(1 + 12 + 3 + (1 + 12));
    const view = new DataView(bytes);
    view.setUint8(0, 2);
    view.setUint32(1, 77, true);
    view.setUint32(5, 5, true);
    view.setUint32(9, 3, true);
    new Uint8Array(bytes, 13, 3).set([1, 2, 3]);
    view.setUint8(16, 2);
    view.setUint32(17, 78, true);
    view.setUint32(21, 0, true);
    view.setUint32(25, 0, true);
    const received: [number, number, number[]][] = [];
    decodeWebEvents(bytes, {
      output: () => undefined,
      message: () => undefined,
      bytes: (tag, id, data) => received.push([tag, id, [...data]]),
    });
    expect(received).toEqual([
      [77, 5, [1, 2, 3]],
      [78, 0, []],
    ]);
  });
});

describe("web engine input", () => {
  it("says which file an input couldn't be loaded from", async () => {
    const { context, started } = fakeAudio();
    const engine = await createWebEngine({ bindings, wasm: new ArrayBuffer(8), context });
    vi.stubGlobal("fetch", async () => ({ ok: false, status: 404 }));
    await expect(engine.setInput({ kind: "url", url: "/loop.wav" })).rejects.toThrow(
      "couldn't load /loop.wav: HTTP 404",
    );
    expect(started).toHaveLength(0);
    engine.dispose();
  });

  it("a source that finishes opening after a newer setInput is never started", async () => {
    const { context, started } = fakeAudio();
    const engine = await createWebEngine({ bindings, wasm: new ArrayBuffer(8), context });
    let resolveMic: (stream: MediaStream) => void = () => undefined;
    const track = {
      stopped: false,
      stop() {
        track.stopped = true;
      },
    };
    vi.stubGlobal("navigator", {
      mediaDevices: { getUserMedia: () => new Promise<MediaStream>((resolve) => (resolveMic = resolve)) },
    });
    const microphone = engine.setInput({ kind: "microphone" });
    const buffer = {} as AudioBuffer;
    await engine.setInput({ kind: "buffer", buffer });
    expect(started).toHaveLength(1);
    // The microphone prompt is answered only now: superseded, so it's closed, not connected.
    resolveMic({ getTracks: () => [track] } as unknown as MediaStream);
    await microphone;
    expect(track.stopped).toBe(true);
    expect(started[0]!.stopped).toBe(false);
    engine.dispose();
    expect(started[0]!.stopped).toBe(true);
  });
});

describe("web engine binary messages", () => {
  it("posts one of up to the limit to the worklet, and throws for one byte more", async () => {
    const { context } = fakeAudio();
    const engine = await createWebEngine({ bindings, wasm: new ArrayBuffer(8), context });
    const post = vi.spyOn(engine.node.port, "postMessage");
    const largest = new Uint8Array(MAX_PAYLOAD_BYTES);
    engine.bytes?.(3, 1, largest);
    expect(post.mock.calls).toEqual([[{ type: "bytes", tag: 3, id: 1, bytes: largest }]]);
    expect(() => engine.bytes?.(3, 2, new Uint8Array(MAX_PAYLOAD_BYTES + 1))).toThrow(
      new RangeError("a binary message carries at most 65536 bytes"),
    );
    expect(post).toHaveBeenCalledTimes(1);
    engine.dispose();
  });
});

describe("WAM GUI engine", () => {
  const fromParent = (parent: Window, origin: string) =>
    window.dispatchEvent(
      new MessageEvent("message", {
        data: { novaWamSink: "batch", args: [new ArrayBuffer(4)] },
        source: parent as never,
        origin,
      }),
    );

  it("disconnect removes its message listener", () => {
    const parent = { postMessage: vi.fn() } as unknown as Window;
    const engine = wamGuiEngine(parent, "https://host.example");
    const batches: ArrayBuffer[] = [];
    engine.connect({ batch: (bytes) => batches.push(bytes), output: () => undefined, message: () => undefined });
    expect(parent.postMessage).toHaveBeenCalledWith({ novaWam: "hello", args: [] }, "https://host.example");
    fromParent(parent, "https://host.example");
    expect(batches).toHaveLength(1);
    engine.disconnect?.();
    fromParent(parent, "https://host.example");
    expect(batches).toHaveLength(1);
  });

  it("posts only to the embedding page's origin", () => {
    const post = vi.fn();
    const parent = { postMessage: post } as unknown as Window;
    // No origin from the browser: only the empty hello goes out until the parent answers.
    const engine = wamGuiEngine(parent, undefined);
    engine.connect({ batch: () => undefined, output: () => undefined, message: () => undefined });
    engine.setParam(1, 0.5);
    expect(post.mock.calls).toEqual([[{ novaWam: "hello", args: [] }, "*"]]);
    fromParent(parent, "https://host.example");
    engine.setParam(1, 0.5);
    expect(post).toHaveBeenLastCalledWith({ novaWam: "setParam", args: [1, 0.5] }, "https://host.example");
    engine.disconnect?.();
  });

  it("throws for a binary message over the limit instead of posting it", () => {
    const post = vi.fn();
    const engine = wamGuiEngine({ postMessage: post } as unknown as Window, "https://host.example");
    expect(() => engine.bytes?.(3, 0, new Uint8Array(MAX_PAYLOAD_BYTES + 1))).toThrow(
      new RangeError("a binary message carries at most 65536 bytes"),
    );
    expect(post).not.toHaveBeenCalled();
  });

  it("drops what the parent posts in the wrong shape", () => {
    const parent = { postMessage: vi.fn() } as unknown as Window;
    const engine = wamGuiEngine(parent, "https://host.example");
    const batches: ArrayBuffer[] = [];
    const outputs: [number, number][] = [];
    engine.connect({
      batch: (bytes) => batches.push(bytes),
      output: (id, value) => outputs.push([id, value]),
      message: () => undefined,
    });
    const post = (data: unknown) =>
      window.dispatchEvent(
        new MessageEvent("message", { data, source: parent as never, origin: "https://host.example" }),
      );
    post({ novaWamSink: "batch", args: ["not bytes"] });
    post({ novaWamSink: "output", args: [1] });
    post({ novaWamSink: "output", args: [1, 0.5] });
    expect(batches).toEqual([]);
    expect(outputs).toEqual([[1, 0.5]]);
    engine.disconnect?.();
  });
});
