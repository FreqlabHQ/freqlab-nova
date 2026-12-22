// The two worklet processors are source text, so they are run here as a worklet would
// run them: with the worklet scope's globals, against a stand-in for the plugin's
// WebAssembly.
import { describe, expect, it } from "vitest";

import { MAX_PAYLOAD_BYTES } from "../src/payload";
import { wamProcessorSource } from "../src/wam-worklet";
import { WORKLET_ABI, WORKLET_MAX_BLOCK, WORKLET_PROCESSOR, WORKLET_SOURCE } from "../src/web-worklet";

type Posted = Record<string, unknown>;
type Port = { postMessage: (message: Posted) => void; onmessage?: (event: { data: unknown }) => void };

/** Runs processor source with `globals` standing in for the worklet scope's. */
function runInWorkletScope(source: string, globals: Record<string, unknown>): void {
  // eslint-disable-next-line @typescript-eslint/no-implied-eval -- evaluating source text is what a worklet does with it
  const run = new Function(...Object.keys(globals), source) as (...values: unknown[]) => void;
  run(...Object.values(globals));
}

const CHANNEL_BYTES = WORKLET_MAX_BLOCK * 4;
const CHANNELS_AT = 4096;
const SCRATCH_AT = 64;
const BUFFER_AT = 1024;
const BATCH_AT = 2048;
const EVENTS_AT = 3072;

const OVERSIZED = `a binary message of ${MAX_PAYLOAD_BYTES + 1} bytes was refused: it carries at most ${MAX_PAYLOAD_BYTES}`;

/**
 * A plugin that halves its input in place and records what it is told. As web.rs does, it
 * gives no buffer (0) for a binary message over the limit, or for anything once
 * `plugin.gone` is set (a handle that is no longer live).
 */
function fakePlugin(options: { abi?: number; channels?: number } = {}) {
  const channels = options.channels ?? 2;
  const memory = { buffer: new ArrayBuffer(CHANNELS_AT + channels * CHANNEL_BYTES) };
  const f32 = () => new Float32Array(memory.buffer);
  const u8 = () => new Uint8Array(memory.buffer);
  const plugin = {
    blocks: [] as number[],
    params: [] as [number, number][],
    midi: [] as number[][],
    messages: [] as [number, number[]][],
    bytes: [] as [number, number, number[]][],
    data: [] as string[],
    batch: [] as number[],
    events: [] as number[],
    destroyed: false,
    gone: false,
  };
  let buffered = 0;
  const buffer = (length: number, limit: number) => {
    if (plugin.gone || length > limit) return 0;
    buffered = length;
    return BUFFER_AT;
  };
  const exports = {
    memory,
    nova_web_abi: () => options.abi ?? WORKLET_ABI,
    nova_web_create: () => 1,
    nova_web_channels: () => channels,
    nova_web_alloc: () => SCRATCH_AT,
    nova_web_destroy: () => void (plugin.destroyed = true),
    nova_web_set_param: (_h: number, id: number, value: number) => void plugin.params.push([id, value]),
    nova_web_midi: (_h: number, ...data: number[]) => void plugin.midi.push(data),
    nova_web_message: (_h: number, tag: number, at: number, length: number) =>
      void plugin.messages.push([tag, [...f32().subarray(at >>> 2, (at >>> 2) + length)]]),
    nova_web_bytes_buffer: (_h: number, length: number) => buffer(length, MAX_PAYLOAD_BYTES),
    nova_web_send_bytes: (_h: number, tag: number, id: number) =>
      void plugin.bytes.push([tag, id, [...u8().subarray(BUFFER_AT, BUFFER_AT + buffered)]]),
    nova_web_data_buffer: (_h: number, length: number) => buffer(length, Infinity),
    nova_web_set_data: () => {
      const text = String.fromCharCode(...u8().subarray(BUFFER_AT, BUFFER_AT + buffered));
      plugin.data.push(text);
      return text.startsWith("{") ? 1 : 0;
    },
    nova_web_channel: (_h: number, channel: number) => CHANNELS_AT + channel * CHANNEL_BYTES,
    nova_web_process: (_h: number, count: number) => {
      plugin.blocks.push(count);
      const samples = f32();
      for (let channel = 0; channel < channels; channel += 1) {
        const at = (CHANNELS_AT + channel * CHANNEL_BYTES) >>> 2;
        for (let index = at; index < at + count; index += 1) samples[index]! *= 0.5;
      }
    },
    nova_web_batch: () => {
      u8().set(plugin.batch, BATCH_AT);
      return plugin.batch.length ? BATCH_AT : 0;
    },
    nova_web_batch_len: () => plugin.batch.length,
    nova_web_events_len: () => plugin.events.length,
    nova_web_events: () => {
      u8().set(plugin.events, EVENTS_AT);
      return EVENTS_AT;
    },
    nova_web_clear_events: () => void (plugin.events = []),
  };
  const webAssembly = {
    Module: class {},
    Instance: class {
      exports = exports;
    },
  };
  return { plugin, webAssembly, memory };
}

/** A port that keeps what the processor posts. */
function fakePort() {
  const posted: Posted[] = [];
  const port: Port = { postMessage: (message) => void posted.push(message) };
  return { port, posted };
}

const ramp = (length: number) => Float32Array.from({ length }, (_, index) => index + 1);
const bytesOf = (posted: Posted | undefined) => [...new Uint8Array(posted?.bytes as ArrayBuffer)];

type WebProcessor = {
  process(inputs: Float32Array[][], outputs: Float32Array[][]): boolean;
};

/** The web build's processor, constructed as the engine's node would. */
function webProcessor(options: Parameters<typeof fakePlugin>[0] = {}) {
  const { plugin, webAssembly, memory } = fakePlugin(options);
  const { port, posted } = fakePort();
  const registered = new Map<string, new (options: unknown) => WebProcessor>();
  runInWorkletScope(WORKLET_SOURCE, {
    AudioWorkletProcessor: class {
      port = port;
    },
    registerProcessor: (name: string, processor: new (options: unknown) => WebProcessor) =>
      registered.set(name, processor),
    sampleRate: 48000,
    WebAssembly: webAssembly,
  });
  const Processor = registered.get(WORKLET_PROCESSOR);
  if (!Processor) throw new Error("the worklet source registered no processor");
  const processor = new Processor({ processorOptions: { bytes: new ArrayBuffer(0), channels: 2 } });
  const send = (message: Posted) => port.onmessage?.({ data: message });
  return { plugin, posted, processor, send, memory };
}

describe("the web build's worklet processor", () => {
  it("says it is ready with the plugin's channel count", () => {
    expect(webProcessor().posted).toEqual([{ type: "ready", channels: 2 }]);
  });

  it("reports a plugin built for another ABI and renders nothing", () => {
    const { posted, processor } = webProcessor({ abi: WORKLET_ABI + 1 });
    expect(posted).toEqual([
      { type: "error", message: `plugin.wasm has ABI ${WORKLET_ABI + 1}, the page expects ${WORKLET_ABI}` },
    ]);
    expect(processor.process([[]], [[new Float32Array(128)]])).toBe(false);
  });

  it("renders the input through the plugin, and silence into channels the plugin lacks", () => {
    const { plugin, processor } = webProcessor();
    const output = [new Float32Array(4), new Float32Array(4), new Float32Array(4).fill(9)];
    // No second input channel: the plugin gets silence there.
    expect(processor.process([[ramp(4)]], [output])).toBe(true);
    expect(plugin.blocks).toEqual([4]);
    expect(output.map((channel) => [...channel])).toEqual([
      [0.5, 1, 1.5, 2],
      [0, 0, 0, 0],
      [0, 0, 0, 0],
    ]);
  });

  it("runs a quantum longer than the plugin's buffers in pieces", () => {
    const { plugin, processor } = webProcessor();
    const frames = WORKLET_MAX_BLOCK + 3;
    const output = [new Float32Array(frames), new Float32Array(frames)];
    processor.process([[ramp(frames), ramp(frames)]], [output]);
    expect(plugin.blocks).toEqual([WORKLET_MAX_BLOCK, 3]);
    expect([...output[1]!.subarray(frames - 3)]).toEqual([(frames - 2) / 2, (frames - 1) / 2, frames / 2]);
  });

  it("passes parameters, MIDI, messages, bytes and data to the plugin", () => {
    const { plugin, posted, send } = webProcessor();
    send({ type: "param", id: 7, value: 0.25 });
    send({ type: "midi", data: [0x90, 60, 100] });
    send({ type: "message", tag: 5, values: [1, 2, 3, 4, 5, 6, 7, 8, 9] });
    send({ type: "bytes", tag: 6, id: 2, bytes: Uint8Array.of(1, 2, 3) });
    send({ type: "data", bytes: Uint8Array.from('{"a":1}', (char) => char.charCodeAt(0)) });
    expect(plugin.params).toEqual([[7, 0.25]]);
    expect(plugin.midi).toEqual([[0x90, 60, 100]]);
    // At most eight values reach `Dsp::message`.
    expect(plugin.messages).toEqual([[5, [1, 2, 3, 4, 5, 6, 7, 8]]]);
    expect(plugin.bytes).toEqual([[6, 2, [1, 2, 3]]]);
    expect(plugin.data).toEqual(['{"a":1}']);
    send({ type: "data", bytes: Uint8Array.from("[]", (char) => char.charCodeAt(0)) });
    expect(posted[posted.length - 1]).toEqual({ type: "error", message: "plugin data isn't a JSON object" });
  });

  it("refuses a binary message one byte over the limit and writes none of it", () => {
    const { plugin, posted, send, memory } = webProcessor();
    send({ type: "bytes", tag: 6, id: 2, bytes: new Uint8Array(MAX_PAYLOAD_BYTES + 1).fill(7) });
    expect(posted[posted.length - 1]).toEqual({ type: "error", message: OVERSIZED });
    expect(plugin.bytes).toEqual([]);
    expect(new Uint8Array(memory.buffer).every((byte) => byte === 0)).toBe(true);
  });

  it("writes nothing where the plugin gives no buffer", () => {
    const { plugin, posted, send, memory } = webProcessor();
    plugin.gone = true;
    send({ type: "bytes", tag: 6, id: 0, bytes: Uint8Array.of(1, 2, 3) });
    send({ type: "data", bytes: Uint8Array.from('{"a":1}', (char) => char.charCodeAt(0)) });
    expect(posted.slice(1).map((message) => message.type)).toEqual(["error", "error"]);
    expect([plugin.bytes, plugin.data]).toEqual([[], []]);
    expect(new Uint8Array(memory.buffer).every((byte) => byte === 0)).toBe(true);
  });

  it("posts the batch and the events a render produced, and clears the events", () => {
    const { plugin, posted, processor } = webProcessor();
    plugin.batch = [1, 2, 3, 4];
    plugin.events = [9, 8];
    processor.process([[]], [[new Float32Array(1)]]);
    expect(posted.slice(1).map((message) => message.type)).toEqual(["batch", "events"]);
    expect(bytesOf(posted[1])).toEqual([1, 2, 3, 4]);
    expect(bytesOf(posted[2])).toEqual([9, 8]);
    expect(plugin.events).toEqual([]);
  });

  it("destroys the plugin on dispose and stops rendering", () => {
    const { plugin, processor, send } = webProcessor();
    send({ type: "dispose" });
    expect(plugin.destroyed).toBe(true);
    expect(processor.process([[]], [[new Float32Array(1)]])).toBe(false);
  });
});

type WamProcessor = {
  _parameterState: Record<string, { value: number }>;
  _process(start: number, end: number, inputs: Float32Array[][], outputs: Float32Array[][]): void;
  _onMessage(message: { data: unknown }): Promise<unknown>;
  _onMidi(midi: { bytes: number[] }): void;
  _getState(): unknown;
  _setState(state: unknown): void;
};

/** A Nova WAM's processor on a stand-in for the SDK's WamProcessor. */
function wamProcessor(options: Parameters<typeof fakePlugin>[0] = {}) {
  const { plugin, webAssembly } = fakePlugin(options);
  const { port, posted } = fakePort();
  const sdkMessages: unknown[] = [];
  const sdkClass = class {};
  const scope = {
    WamProcessor: class {
      port = port;
      _parameterState: Record<string, { value: number }> = {};
      _setParameterValue(update: { id: string; value: number }) {
        this._parameterState[update.id] = { value: update.value };
      }
      async _onMessage(message: { data: unknown }) {
        sdkMessages.push(message.data);
      }
    },
    WamParameterInfo: sdkClass,
    WamParameter: sdkClass,
    WamParameterInterpolator: sdkClass,
    WamEventRingBuffer: sdkClass,
    RingBuffer: sdkClass,
  };
  const registered = new Map<string, new (options: unknown) => WamProcessor>();
  runInWorkletScope(wamProcessorSource("com.test.fx"), {
    globalThis: { webAudioModules: { getModuleScope: () => scope } },
    registerProcessor: (name: string, processor: new (options: unknown) => WamProcessor) =>
      registered.set(name, processor),
    sampleRate: 48000,
    WebAssembly: webAssembly,
  });
  const Processor = registered.get("com.test.fx");
  if (!Processor) throw new Error("the WAM processor source registered no processor");
  const params = [
    { id: 7, key: "gain", default: -3 },
    { id: 8, key: "mix", default: 50 },
    { id: 9, key: "bypass", default: 0, bypass: true },
  ];
  const processor = new Processor({ processorOptions: { bytes: new ArrayBuffer(0), channels: 2, params } });
  return { plugin, posted, processor, sdkMessages };
}

describe("a Nova WAM's worklet processor", () => {
  it("reports a plugin built for another ABI", () => {
    const { posted, processor } = wamProcessor({ abi: 0 });
    expect(posted).toEqual([{ nova: "error", text: `plugin.wasm has ABI 0, the page expects ${WORKLET_ABI}` }]);
    const output = [new Float32Array(2).fill(9)];
    processor._process(0, 2, [[]], [output]);
    expect([...output[0]!]).toEqual([9, 9]);
  });

  it("renders only the slice the SDK asks for", () => {
    const { plugin, processor } = wamProcessor();
    const output = [new Float32Array(4), new Float32Array(4), new Float32Array(4).fill(9)];
    processor._process(1, 3, [[ramp(4), ramp(4)]], [output]);
    expect(plugin.blocks).toEqual([2]);
    expect(output.map((channel) => [...channel])).toEqual([
      [0, 1, 1.5, 0],
      [0, 1, 1.5, 0],
      [9, 0, 0, 9],
    ]);
  });

  it("sends a parameter to the plugin when its value changes, and tells the editor", () => {
    const { plugin, posted, processor } = wamProcessor();
    processor._parameterState.gain = { value: -6 };
    processor._process(0, 1, [[]], [[]]);
    processor._process(0, 1, [[]], [[]]);
    expect(plugin.params).toEqual([[7, -6]]);
    expect(posted).toEqual([{ nova: "params", values: [[7, -6]] }]);
  });

  it("takes Nova's messages itself and leaves the SDK's to the SDK", async () => {
    const { plugin, processor, sdkMessages } = wamProcessor();
    await processor._onMessage({ data: { nova: "message", tag: 5, values: [1, 2] } });
    await processor._onMessage({ data: { nova: "bytes", tag: 6, id: 0, bytes: Uint8Array.of(4, 5) } });
    await processor._onMessage({ data: { request: "get/state" } });
    processor._onMidi({ bytes: [0x80, 60, 0] });
    // System messages aren't channel messages: not for the DSP.
    processor._onMidi({ bytes: [0xf8, 0, 0] });
    expect(plugin.messages).toEqual([[5, [1, 2]]]);
    expect(plugin.bytes).toEqual([[6, 0, [4, 5]]]);
    expect(plugin.midi).toEqual([[0x80, 60, 0]]);
    expect(sdkMessages).toEqual([{ request: "get/state" }]);
  });

  it("refuses a binary message one byte over the limit", async () => {
    const { plugin, posted, processor } = wamProcessor();
    const bytes = new Uint8Array(MAX_PAYLOAD_BYTES + 1);
    await processor._onMessage({ data: { nova: "bytes", tag: 6, id: 0, bytes } });
    expect(posted).toEqual([{ nova: "error", text: OVERSIZED }]);
    expect(plugin.bytes).toEqual([]);
  });

  it("applies a value an editor set at once, and posts it under that editor's token", async () => {
    const { plugin, posted, processor } = wamProcessor();
    await processor._onMessage({ data: { nova: "param", id: 7, value: -9, editor: 0.25 } });
    await processor._onMessage({ data: { nova: "param", id: 99, value: 1, editor: 0.25 } });
    expect(plugin.params).toEqual([[7, -9]]);
    expect(processor._parameterState.gain).toEqual({ value: -9 });
    expect(posted).toEqual([{ nova: "params", values: [[7, -9]], editor: 0.25 }]);
    // The render that follows has nothing new to send or to say.
    processor._process(0, 1, [[]], [[]]);
    expect(plugin.params).toEqual([[7, -9]]);
    expect(posted).toHaveLength(1);
  });

  it("keeps parameters and plugin data in its state", () => {
    const { plugin, processor } = wamProcessor();
    expect(processor._getState()).toEqual({ params: { gain: -3, mix: 50, bypass: 0 }, data: {} });
    processor._setState({ params: { gain: -12, unknown: 1 }, data: { mode: "wide" } });
    expect(processor._getState()).toEqual({ params: { gain: -12, mix: 50, bypass: 0 }, data: { mode: "wide" } });
    expect(plugin.data).toEqual(['{"mode":"wide"}']);
  });

  it("loads a state as the plugin does: what it lacks goes to its default, bypass stays", () => {
    const { plugin, posted, processor } = wamProcessor();
    processor._setState({ params: { gain: -12, mix: 20, bypass: 1 }, data: { mode: "wide" } });
    processor._parameterState.bypass = { value: 1 };
    processor._setState({ params: { gain: -6, bypass: 0 } });
    expect(processor._getState()).toEqual({ params: { gain: -6, mix: 50, bypass: 1 }, data: {} });
    expect(plugin.data).toEqual(['{"mode":"wide"}', "{}"]);
    // An open editor is told the data of each; the next render tells it the parameters.
    expect(posted).toEqual([
      { nova: "data", data: { mode: "wide" } },
      { nova: "data", data: {} },
    ]);
    // Data that isn't an object is none, as the editor page's own check has it.
    processor._setState({ params: { gain: -6, bypass: 0 }, data: [1] });
    expect((processor._getState() as { data: unknown }).data).toEqual({});
    expect(posted.pop()).toEqual({ nova: "data", data: {} });
    processor._process(0, 1, [[]], [[]]);
    expect(posted[2]).toEqual({
      nova: "params",
      values: [
        [7, -6],
        [8, 50],
        [9, 1],
      ],
    });
  });

  it("gives the plugin an editor's data as UTF-8 JSON, and posts it under that editor's token", async () => {
    const { plugin, posted, processor } = wamProcessor();
    await processor._onMessage({ data: { nova: "data", data: { name: "Café" }, editor: 0.25 } });
    const utf8 = Uint8Array.from(plugin.data[0]!, (char) => char.charCodeAt(0));
    expect(new TextDecoder().decode(utf8)).toBe('{"name":"Café"}');
    expect(processor._getState()).toMatchObject({ data: { name: "Café" } });
    expect(posted).toEqual([{ nova: "data", data: { name: "Café" }, editor: 0.25 }]);
  });

  it("keeps the data it had when the plugin refuses an editor's, and says so", async () => {
    const { posted, processor } = wamProcessor();
    await processor._onMessage({ data: { nova: "data", data: { mode: "wide" }, editor: 0.25 } });
    posted.length = 0;
    await processor._onMessage({ data: { nova: "data", data: [1], editor: 0.25 } });
    expect(posted).toEqual([{ nova: "error", text: "plugin data isn't a JSON object" }]);
    expect(processor._getState()).toMatchObject({ data: { mode: "wide" } });
  });

  it("posts the events and the batch a render produced", () => {
    const { plugin, posted, processor } = wamProcessor();
    plugin.batch = [1, 2];
    plugin.events = [3];
    processor._process(0, 1, [[]], [[]]);
    expect(posted.map((message) => message.nova)).toEqual(["events", "batch"]);
    expect(bytesOf(posted[0])).toEqual([3]);
    expect(bytesOf(posted[1])).toEqual([1, 2]);
  });
});
