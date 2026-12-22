/**
 * The web build as a WebAudioModule (WAM 2.0): a plugin's DSP, compiled to WebAssembly,
 * loadable by any WAM host. Import from `@freqlab/nova-core/wam`.
 *
 * The WAM SDK's `WamProcessor` runs it in the audio worklet: the SDK slices each render
 * quantum at event times and keeps the parameter values; Nova's processor applies the
 * changed values, MIDI, plugin data and messages through the same `nova_web_*` ABI the
 * web engine uses (crates/nova_plugin/src/web.rs), and runs each slice.
 *
 * @packageDocumentation
 */

import type { WamNode as HostWamNode } from "@webaudiomodules/api";
import { WamNode, WebAudioModule } from "@webaudiomodules/sdk";

import type { ParamSpec } from "./params";
import { checkPayloadSize } from "./payload";
import { reportFailure } from "./report";
import type { GeneratedBindings } from "./types";
import { decodeEngineCall, type SinkCall } from "./wam-gui";
import { wamProcessorSource } from "./wam-worklet";
import { type BrowserEngine, type WebEngineSink, decodeWebEvents, loadWasm, noteMessage } from "./web";

// For hosts and tests that load Nova WAMs without importing the SDK themselves.
export { initializeWamHost } from "@webaudiomodules/sdk";

/** What `defineNovaWam` builds a WAM from. */
export type NovaWamOptions = {
  /** The plugin's generated bindings. */
  bindings: GeneratedBindings;
  /** The plugin's WebAssembly: a URL to fetch or the bytes. */
  wasm: string | URL | ArrayBuffer;
  /** Output channels (default 2). */
  channels?: number;
  /** Plugin version for the WAM descriptor (default "0.0.0"). */
  version?: string;
  /** The GUI a host mounts (`createGui`). A URL: the plugin's editor page (the `nova web`
   * index.html), shown in an iframe and connected to this WAM (the page runs no DSP of
   * its own). A function: your own element (connect an editor with {@link wamEngine}).
   * Without it the WAM has no GUI. */
  gui?: string | URL | ((wam: WebAudioModule) => Promise<HTMLElement> | HTMLElement);
};

/** A parameter as the processor needs it. */
type WamParam = Pick<
  ParamSpec,
  "id" | "key" | "name" | "kind" | "min" | "max" | "default" | "unit" | "choices" | "bypass"
>;

/** The WAM state: parameter values by key, and the plugin data. */
export type NovaWamState = {
  /** Plain values by parameter key. */
  params: Record<string, number>;
  /** The plugin data (the editor's `setData` object). */
  data: Record<string, unknown>;
};

/** What the Nova processor posts to its node. The SDK's own messages share the port. */
type ProcessorMessage =
  | { nova: "error"; text: string }
  | { nova: "events"; bytes: ArrayBuffer }
  | { nova: "batch"; bytes: ArrayBuffer }
  /** Values that changed: the host's, or (under its token) the ones an editor set. */
  | { nova: "params"; values: [number, number][]; editor?: number }
  /** The plugin data now in force: a restored state's, or (under its token) an editor's. */
  | { nova: "data"; data: Record<string, unknown>; editor?: number }
  | { nova?: undefined };

/**
 * A WebAudioModule class for the plugin `options.bindings` describes: a host loads it with
 * `await Wam.createInstance(groupId, audioContext, state?)`. Parameters are plain values
 * (the plugin's own ranges); outputs (meters) aren't WAM parameters.
 */
export function defineNovaWam(options: NovaWamOptions): typeof WebAudioModule {
  const { plugin } = options.bindings;
  const channels = options.channels ?? 2;
  const params: WamParam[] = Object.values(options.bindings.params)
    .filter((spec) => !spec.readonly && spec.max > spec.min)
    .map(({ id, key, name, kind, min, max, default: value, unit, choices, bypass }) => ({
      id,
      key,
      name,
      kind,
      min,
      max,
      default: value,
      unit,
      choices,
      bypass,
    }));
  // Loaded once for every instance. A failed load isn't kept: the next instance tries again.
  let loading: Promise<ArrayBuffer> | undefined;
  const wasm = () =>
    (loading ??= loadWasm(options.wasm).catch((error: unknown) => {
      loading = undefined;
      throw error;
    }));

  return class NovaWam extends WebAudioModule {
    constructor(groupId: string, audioContext: BaseAudioContext) {
      super(groupId, audioContext);
      const instrument = plugin.kind !== "effect";
      Object.assign(this.descriptor, {
        identifier: plugin.id,
        name: plugin.name,
        vendor: plugin.vendor,
        version: options.version ?? "0.0.0",
        apiVersion: "2.0.0",
        isInstrument: plugin.kind === "instrument",
        hasAudioInput: !instrument,
        hasAudioOutput: true,
        hasAutomationInput: true,
        hasAutomationOutput: false,
        hasMidiInput: true,
        hasMidiOutput: false,
        hasMpeInput: false,
        hasMpeOutput: false,
        hasOscInput: false,
        hasOscOutput: false,
        hasSysexInput: false,
        hasSysexOutput: false,
      });
    }

    async initialize(state?: unknown) {
      // The field, not the getter: the getter warns before initialization.
      if (!(this as unknown as { _audioNode?: WamNode })._audioNode) {
        this.audioNode = await this.createAudioNode(state);
      }
      this.initialized = true;
      return this;
    }

    async createAudioNode(initialState?: unknown) {
      const context = this.audioContext;
      await WamNode.addModules(context, this.moduleId);
      const url = URL.createObjectURL(new Blob([wamProcessorSource(this.moduleId)], { type: "text/javascript" }));
      try {
        await context.audioWorklet.addModule(url);
      } finally {
        URL.revokeObjectURL(url);
      }
      const bytes = await wasm();
      const effect = plugin.kind === "effect";
      const node = new WamNode(this, {
        numberOfInputs: effect ? 1 : 0,
        numberOfOutputs: 1,
        outputChannelCount: [channels],
        channelCount: channels,
        channelCountMode: "explicit",
        channelInterpretation: "speakers",
        processorOptions: { bytes, channels, params },
      });
      // The processor reports a failed start (it can't throw to here); without this the
      // SDK's initialize would wait forever. What it reports once running is logged.
      let starting = true;
      const failed = new Promise<never>((_, reject) => {
        const report = (text: string) => {
          if (starting) reject(new Error(`Nova WAM: ${text}`));
          else reportFailure("the WAM", text);
        };
        node.port.addEventListener("message", (event: MessageEvent<ProcessorMessage>) => {
          if (event.data.nova === "error") report(event.data.text);
        });
        node.onprocessorerror = () =>
          report(starting ? "the audio worklet failed to start" : "the DSP stopped (it panicked or trapped)");
      });
      try {
        await Promise.race([node._initialize(), failed]);
      } catch (error) {
        // Nobody holds a node that didn't start: stop its processor and close its port.
        node.destroy();
        throw error;
      } finally {
        starting = false;
      }
      if (initialState) await node.setState(initialState);
      return node;
    }

    async createGui(): Promise<Element> {
      const gui = options.gui;
      if (typeof gui === "function") return gui(this);
      // Without a GUI, undefined, as the SDK's own WebAudioModule returns (its typing says
      // Element regardless).
      if (!gui) return undefined as unknown as Element;
      return editorFrame(this.audioNode as WamNode, options.bindings, gui);
    }

    /** Removes what `createGui` set up for `gui` (its message listeners); the host removes
     * the element itself. A GUI from `options.gui` as a function is the caller's to clean. */
    destroyGui(gui: Element): void {
      const cleanup = frameCleanups.get(gui);
      frameCleanups.delete(gui);
      cleanup?.();
    }
  } as unknown as typeof WebAudioModule;
}

/**
 * A {@link BrowserEngine} driving a Nova WAM's node, for an editor in the host's page:
 * `connectBrowser(bindings, { engine: wamEngine(wam.audioNode) })`. Parameter changes go
 * to the WAM's parameters (so the host sees them); notes and MIDI are scheduled as WAM
 * MIDI events. The editor follows what the host changes: parameters and restored state.
 */
export function wamEngine(node: HostWamNode): BrowserEngine {
  // A host holds the node by the WAM API's type; a Nova WAM's is an AudioWorkletNode, whose
  // port carries the DSP's signals and messages.
  if (!(node instanceof AudioWorkletNode)) throw new Error("wamEngine needs a Nova WAM's audio node");
  // This engine's name on the port. The processor posts an editor's change under its token
  // and every other engine follows it, so an editor never hears its own change back (which
  // would pull a dragged knob to an older value). Random, since separately bundled copies
  // of this module can share a node.
  const token = Math.random();
  const midi = ([status = 0, data1 = 0, data2 = 0]: number[]) =>
    node.scheduleEvents({
      type: "wam-midi",
      time: node.context.currentTime,
      data: { bytes: [status, data1, data2] },
    });
  let listener: ((event: MessageEvent<ProcessorMessage>) => void) | undefined;
  const disconnect = () => {
    if (listener) node.port.removeEventListener("message", listener);
    listener = undefined;
  };
  return {
    connect(sink: WebEngineSink) {
      // One sink at a time: connecting again replaces the previous one.
      disconnect();
      listener = (event) => {
        const data = event.data;
        if (data.nova === "events") decodeWebEvents(data.bytes, sink);
        else if (data.nova === "batch") sink.batch(data.bytes);
        else if (data.nova === "data" && data.editor !== token) sink.data?.(data.data);
        else if (data.nova === "params" && data.editor !== token) {
          for (const [id, value] of data.values) sink.output(id, value);
        }
      };
      node.port.addEventListener("message", listener);
    },
    disconnect,
    setParam(id, plain) {
      node.port.postMessage({ nova: "param", id, value: plain, editor: token });
    },
    notes(notes) {
      for (const note of notes) midi(noteMessage(note));
    },
    midi,
    data(data) {
      node.port.postMessage({ nova: "data", data, editor: token });
    },
    message(tag, values) {
      node.port.postMessage({ nova: "message", tag, values: values.slice(0, 8) });
    },
    bytes(tag, id, bytes) {
      checkPayloadSize(bytes);
      node.port.postMessage({ nova: "bytes", tag, id, bytes });
    },
  };
}

/** What each editor frame set up, removed by `destroyGui`. */
const frameCleanups = new WeakMap<Element, () => void>();

/** The editor page in an iframe, relayed to `node` (see {@link wamGuiEngine}). */
function editorFrame(node: WamNode, bindings: GeneratedBindings, page: string | URL): HTMLIFrameElement {
  const frame = document.createElement("iframe");
  const url = new URL(page, location.href);
  url.searchParams.set("wam", "1");
  frame.src = url.href;
  const [width, height] = bindings.plugin.ui.size;
  Object.assign(frame.style, { width: `${width}px`, height: `${height}px`, border: "0", display: "block" });
  const engine = wamEngine(node);
  const send = (call: SinkCall) => frame.contentWindow?.postMessage(call, url.origin);
  let connected = false;
  const hello = () => {
    if (!connected) {
      connected = true;
      engine.connect({
        batch: (bytes) => send({ novaWamSink: "batch", args: [bytes] }),
        output: (id, value) => send({ novaWamSink: "output", args: [id, value] }),
        message: (tag, values) => send({ novaWamSink: "message", args: [tag, values] }),
        bytes: (tag, id, bytes) => send({ novaWamSink: "bytes", args: [tag, id, bytes] }),
        data: (data) => send({ novaWamSink: "data", args: [data] }),
      });
    }
    // The editor starts at the defaults: show it the WAM's current values and data.
    void (node.getState() as Promise<NovaWamState>).then((state) => {
      for (const spec of Object.values(bindings.params)) {
        const value = state?.params?.[spec.key];
        if (typeof value === "number") send({ novaWamSink: "output", args: [spec.id, value] });
      }
      send({ novaWamSink: "data", args: [state?.data ?? {}] });
    });
  };
  const onMessage = (event: MessageEvent<unknown>) => {
    // Only the editor page this frame was given: a page it navigated to since is another
    // origin, and doesn't get to drive the WAM.
    const editor = frame.contentWindow;
    if (!editor || event.source !== editor || event.origin !== url.origin) return;
    const call = decodeEngineCall(event.data);
    switch (call?.novaWam) {
      case "hello":
        return hello();
      case "setParam":
        return engine.setParam(...call.args);
      case "notes":
        return engine.notes(...call.args);
      case "midi":
        return engine.midi(...call.args);
      case "data":
        return engine.data(...call.args);
      case "message":
        return engine.message(...call.args);
      case "bytes":
        return engine.bytes?.(...call.args);
    }
  };
  window.addEventListener("message", onMessage);
  frameCleanups.set(frame, () => {
    window.removeEventListener("message", onMessage);
    engine.disconnect?.();
  });
  return frame;
}
