// The web build's engine: the plugin's DSP (compiled to WebAssembly) in an AudioWorklet,
// driven by the same editor that runs inside the plugin. `nova web` builds a page that
// uses it; `connectBrowser(bindings, { engine })` wires it to the browser transport.

import { checkPayloadSize } from "./payload";
import type { GeneratedBindings, PluginKind } from "./types";
import { WORKLET_PROCESSOR, WORKLET_SOURCE } from "./web-worklet";

/** A note-on or note-off for the DSP. */
export type WebNote = {
  on: boolean;
  /** The MIDI note number, 0..127. */
  key: number;
  /** 0..1, default 0.8. */
  velocity?: number;
  /** The MIDI channel, 0..15, default 0. */
  channel?: number;
};

/** What the engine reports to the browser transport. */
export type WebEngineSink = {
  /** A signal batch, in the native editor's binary format. */
  batch: (bytes: ArrayBuffer) => void;
  /** A parameter value from the engine's side: a read-only output the DSP set
   * (`Block::set_output`), or (in a WAM) a value the host or another editor changed. */
  output: (id: number, plain: number) => void;
  /** A message the DSP sent to the editor (`Block::send_to_editor`). */
  message: (tag: number, values: number[]) => void;
  /** A binary message from the DSP (`Block::send_bytes_to_editor`), or the answer to the
   * request `id` (0 for the DSP's own). */
  bytes?: (tag: number, id: number, bytes: Uint8Array) => void;
  /** MIDI from the browser's MIDI inputs (`enableMidiInput`), as the DSP gets it. */
  midi?: (data: [number, number, number]) => void;
  /** The plugin data, replaced from the engine's side (a WAM host restoring state). */
  data?: (data: Record<string, unknown>) => void;
};

/** The part of the engine the browser transport uses. */
export type BrowserEngine = {
  /** Sends what the engine reports to `sink`, in place of any sink before it. */
  connect(sink: WebEngineSink): void;
  /** Sets the parameter with host ID `id` to a plain value. */
  setParam(id: number, plain: number): void;
  /** Plays notes into the DSP. */
  notes(notes: WebNote[]): void;
  /** Raw MIDI 1.0 channel message bytes to the DSP. */
  midi(data: number[]): void;
  /** The plugin data (the editor's `setData` object): the DSP's `prepare_data` runs on it. */
  data(data: Record<string, unknown>): void;
  /** A message for `Dsp::message`: its tag and up to 8 numbers (more are dropped). */
  message(tag: number, values: number[]): void;
  /** A binary message for `Dsp::message_bytes`; `id` non-zero makes it a request, answered
   * through the sink's `bytes`. Throws a `RangeError` for more than `MAX_PAYLOAD_BYTES`.
   * Optional: engines without it refuse binary messages. */
  bytes?(tag: number, id: number, bytes: Uint8Array): void;
  /** Stops sending to the sink `connect` gave (listeners removed). Optional: engines that
   * live as long as the page needn't have it. */
  disconnect?(): void;
};

/** What feeds an effect's input in the web build: nothing, the microphone, or a looping
 * audio file or buffer. */
export type WebInput =
  | { kind: "none" }
  | { kind: "microphone" }
  /** A looping audio file (anything the browser decodes). */
  | { kind: "url"; url: string }
  | { kind: "buffer"; buffer: AudioBuffer };

/** What `createWebEngine` runs. */
export type WebEngineOptions = {
  /** The plugin's generated bindings. */
  bindings: GeneratedBindings;
  /** The plugin's WebAssembly: a URL to fetch or the bytes. */
  wasm: string | URL | ArrayBuffer;
  /** Output channels. Default 2. */
  channels?: number;
  /** An existing AudioContext; by default the engine makes one. */
  context?: AudioContext;
};

/** The plugin's DSP running in an AudioWorklet, made by `createWebEngine`. */
export type WebEngine = BrowserEngine & {
  readonly context: AudioContext;
  readonly node: AudioWorkletNode;
  readonly kind: PluginKind;
  /** Starts or resumes audio. Browsers only allow this from a user gesture. */
  start(): Promise<void>;
  /** What feeds an effect's input. Replaces the previous source. */
  setInput(input: WebInput): Promise<void>;
  /** Plays MIDI from connected devices (asks the browser for permission). */
  enableMidiInput(): Promise<boolean>;
  dispose(): void;
};

async function fetchBytes(source: string | URL): Promise<ArrayBuffer> {
  const response = await fetch(source);
  if (!response.ok) throw new Error(`couldn't load ${String(source)}: HTTP ${response.status}`);
  return response.arrayBuffer();
}

/** The plugin's WebAssembly from `WebEngineOptions.wasm`: the bytes, or fetched from the URL. */
export async function loadWasm(source: WebEngineOptions["wasm"]): Promise<ArrayBuffer> {
  return source instanceof ArrayBuffer ? source : fetchBytes(source);
}

/** A note as the MIDI 1.0 message the DSP gets. A note-on's velocity is at least 1 (0
 * would mean note-off). */
export function noteMessage(note: WebNote): [number, number, number] {
  const channel = (note.channel ?? 0) & 0x0f;
  const velocity = Math.max(note.on ? 1 : 0, Math.min(127, Math.round((note.velocity ?? 0.8) * 127)));
  return [(note.on ? 0x90 : 0x80) | channel, note.key & 0x7f, velocity];
}

/** Decodes the engine's event records (crates/nova_plugin/src/web.rs `events`). */
export function decodeWebEvents(bytes: ArrayBuffer, sink: Pick<WebEngineSink, "output" | "message" | "bytes">) {
  const view = new DataView(bytes);
  let at = 0;
  while (at < bytes.byteLength) {
    const kind = view.getUint8(at);
    at += 1;
    if (kind === 0 && at + 8 <= bytes.byteLength) {
      sink.output(view.getUint32(at, true), view.getFloat32(at + 4, true));
      at += 8;
    } else if (kind === 1 && at + 36 <= bytes.byteLength) {
      const tag = view.getUint32(at, true);
      const values: number[] = [];
      for (let index = 0; index < 8; index += 1) values.push(view.getFloat32(at + 4 + index * 4, true));
      sink.message(tag, values);
      at += 36;
    } else if (kind === 2 && at + 12 <= bytes.byteLength) {
      const tag = view.getUint32(at, true);
      const id = view.getUint32(at + 4, true);
      const length = view.getUint32(at + 8, true);
      if (at + 12 + length > bytes.byteLength) return;
      sink.bytes?.(tag, id, new Uint8Array(bytes.slice(at + 12, at + 12 + length)));
      at += 12 + length;
    } else {
      return;
    }
  }
}

/** What the worklet processor posts to the page (./web-worklet.ts). */
type WorkletMessage =
  | { type: "ready"; channels: number }
  | { type: "error"; message: string }
  | { type: "batch"; bytes: ArrayBuffer }
  | { type: "events"; bytes: ArrayBuffer };

/** The worklet node running the plugin in `bytes`, once its processor says it is ready. */
async function startWorklet(
  context: AudioContext,
  kind: PluginKind,
  channels: number,
  bytes: ArrayBuffer,
): Promise<AudioWorkletNode> {
  const workletUrl = URL.createObjectURL(new Blob([WORKLET_SOURCE], { type: "text/javascript" }));
  try {
    await context.audioWorklet.addModule(workletUrl);
  } finally {
    URL.revokeObjectURL(workletUrl);
  }
  const node = new AudioWorkletNode(context, WORKLET_PROCESSOR, {
    numberOfInputs: kind === "effect" ? 1 : 0,
    numberOfOutputs: 1,
    outputChannelCount: [channels],
    channelCount: channels,
    channelCountMode: "explicit",
    channelInterpretation: "speakers",
    processorOptions: { bytes, channels },
  });
  await new Promise<void>((resolve, reject) => {
    node.port.onmessage = (event: MessageEvent<WorkletMessage>) => {
      if (event.data.type === "ready") resolve();
      else if (event.data.type === "error") reject(new Error(event.data.message));
    };
    node.onprocessorerror = () => reject(new Error("the audio worklet failed to start"));
  });
  return node;
}

/** Loads the plugin's WebAssembly into an AudioWorklet connected to the context's output.
 * Rejects when the worklet fails to start, closing the AudioContext if it made it. */
export async function createWebEngine(options: WebEngineOptions): Promise<WebEngine> {
  const kind = options.bindings.plugin.kind;
  const channels = options.channels ?? 2;
  const context = options.context ?? new AudioContext({ latencyHint: "interactive" });
  let node: AudioWorkletNode;
  try {
    node = await startWorklet(context, kind, channels, await loadWasm(options.wasm));
  } catch (error) {
    // Browsers cap the live contexts of a page: one this call made doesn't outlive it.
    if (!options.context) void context.close();
    throw error;
  }
  node.connect(context.destination);
  // A panic in the DSP traps the WebAssembly and stops the worklet: say so.
  node.onprocessorerror = () => console.error("nova web: the DSP stopped (it panicked or trapped)");

  let sink: WebEngineSink | undefined;
  node.port.onmessage = (event: MessageEvent<WorkletMessage>) => {
    const data = event.data;
    if (data.type === "batch") sink?.batch(data.bytes);
    else if (data.type === "events" && sink) decodeWebEvents(data.bytes, sink);
    else if (data.type === "error") console.error(`nova web: ${data.message}`);
  };

  let input: { node: AudioNode; stop: () => void } | undefined;
  let inputGeneration = 0;
  const midiCleanup: (() => void)[] = [];
  const midi = (data: number[]) => node.port.postMessage({ type: "midi", data });

  return {
    context,
    node,
    kind,
    connect: (next) => {
      sink = next;
    },
    setParam: (id, value) => node.port.postMessage({ type: "param", id, value }),
    notes: (notes) => {
      for (const note of notes) midi(noteMessage(note));
    },
    midi,
    message: (tag, values) => node.port.postMessage({ type: "message", tag, values: values.slice(0, 8) }),
    bytes: (tag, id, bytes) => {
      checkPayloadSize(bytes);
      node.port.postMessage({ type: "bytes", tag, id, bytes });
    },
    data: (data) => node.port.postMessage({ type: "data", bytes: new TextEncoder().encode(JSON.stringify(data)) }),
    start: async () => {
      if (context.state !== "running") await context.resume();
    },
    setInput: async (next) => {
      // Each call supersedes the ones before it: a source that finishes opening (the
      // microphone prompt, a file decoding) after a newer call is stopped, not started.
      const generation = ++inputGeneration;
      input?.stop();
      input = undefined;
      if (kind !== "effect" || next.kind === "none") return;
      if (next.kind === "microphone") {
        const stream = await navigator.mediaDevices.getUserMedia({
          audio: { echoCancellation: false, noiseSuppression: false, autoGainControl: false },
        });
        if (generation !== inputGeneration) {
          for (const track of stream.getTracks()) track.stop();
          return;
        }
        const source = context.createMediaStreamSource(stream);
        source.connect(node);
        input = {
          node: source,
          stop: () => {
            source.disconnect();
            for (const track of stream.getTracks()) track.stop();
          },
        };
        return;
      }
      const buffer = next.kind === "buffer" ? next.buffer : await context.decodeAudioData(await fetchBytes(next.url));
      if (generation !== inputGeneration) return;
      const source = context.createBufferSource();
      source.buffer = buffer;
      source.loop = true;
      source.connect(node);
      source.start();
      input = {
        node: source,
        stop: () => {
          source.stop();
          source.disconnect();
        },
      };
    },
    enableMidiInput: async () => {
      if (!("requestMIDIAccess" in navigator)) return false;
      const access = await navigator.requestMIDIAccess();
      const attach = () => {
        for (const port of access.inputs.values()) {
          port.onmidimessage = (event) => {
            const [status, data1, data2 = 0] = event.data ?? [];
            // Channel messages only; SysEx and clock aren't sent to the DSP here.
            if (status !== undefined && data1 !== undefined && status >= 0x80 && status < 0xf0) {
              const message: [number, number, number] = [status, data1, data2];
              midi(message);
              sink?.midi?.(message);
            }
          };
        }
      };
      attach();
      access.onstatechange = attach;
      midiCleanup.push(() => {
        access.onstatechange = null;
        for (const port of access.inputs.values()) port.onmidimessage = null;
      });
      return true;
    },
    dispose: () => {
      inputGeneration += 1;
      input?.stop();
      for (const cleanup of midiCleanup) cleanup();
      node.port.postMessage({ type: "dispose" });
      node.disconnect();
      if (!options.context) void context.close();
    },
  };
}
