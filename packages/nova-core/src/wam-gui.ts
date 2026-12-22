// The editor side of a Nova WAM's GUI: the editor page, opened with `?wam` in an iframe
// the WAM creates, gets its engine from the WAM in the parent page. Kept apart from
// ./wam.ts so editors don't bundle the WAM SDK.
//
// The two pages talk through `postMessage`, so each side checks what it receives
// (`decodeEngineCall`, `decodeSinkCall`): a message of the wrong shape is dropped, never
// passed on to the engine or the editor.

import { checkPayloadSize, fitsPayload } from "./payload";
import type { BrowserEngine, WebEngineSink, WebNote } from "./web";

/** What the editor page posts to the WAM's page: `hello` once it listens, then engine calls. */
export type EngineCall =
  | { novaWam: "hello"; args: [] }
  | { novaWam: "setParam"; args: [id: number, plain: number] }
  | { novaWam: "notes"; args: [notes: WebNote[]] }
  | { novaWam: "midi"; args: [data: number[]] }
  | { novaWam: "data"; args: [data: Record<string, unknown>] }
  | { novaWam: "message"; args: [tag: number, values: number[]] }
  | { novaWam: "bytes"; args: [tag: number, id: number, bytes: Uint8Array] };

/** What the WAM's page posts to the editor page: what its engine reports. */
export type SinkCall =
  | { novaWamSink: "batch"; args: [bytes: ArrayBuffer] }
  | { novaWamSink: "output"; args: [id: number, plain: number] }
  | { novaWamSink: "message"; args: [tag: number, values: number[]] }
  | { novaWamSink: "data"; args: [data: Record<string, unknown>] }
  | { novaWamSink: "bytes"; args: [tag: number, id: number, bytes: Uint8Array] };

const isNumber = (value: unknown): value is number => typeof value === "number";
const isNumbers = (value: unknown): value is number[] => Array.isArray(value) && value.every(isNumber);
const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);
const isOptionalNumber = (value: unknown) => value === undefined || isNumber(value);
const isNote = (value: unknown): value is WebNote =>
  isRecord(value) &&
  typeof value.on === "boolean" &&
  isNumber(value.key) &&
  isOptionalNumber(value.velocity) &&
  isOptionalNumber(value.channel);

/** The method name under `field` and the arguments of a posted call, whatever they are. */
function callParts(data: unknown, field: "novaWam" | "novaWamSink"): [method: unknown, args: unknown[]] | undefined {
  if (!isRecord(data)) return undefined;
  const args = data.args ?? [];
  return Array.isArray(args) ? [data[field], args as unknown[]] : undefined;
}

/** A message to the WAM's page as an engine call, or `undefined` when it isn't one. */
export function decodeEngineCall(data: unknown): EngineCall | undefined {
  const parts = callParts(data, "novaWam");
  if (!parts) return undefined;
  const [method, [a, b, c]] = parts;
  switch (method) {
    case "hello":
      return { novaWam: method, args: [] };
    case "setParam":
      return isNumber(a) && isNumber(b) ? { novaWam: method, args: [a, b] } : undefined;
    case "notes":
      return Array.isArray(a) && a.every(isNote) ? { novaWam: method, args: [a] } : undefined;
    case "midi":
      return isNumbers(a) ? { novaWam: method, args: [a] } : undefined;
    case "data":
      return isRecord(a) ? { novaWam: method, args: [a] } : undefined;
    case "message":
      return isNumber(a) && isNumbers(b) ? { novaWam: method, args: [a, b] } : undefined;
    case "bytes":
      return isNumber(a) && isNumber(b) && c instanceof Uint8Array && fitsPayload(c)
        ? { novaWam: method, args: [a, b, c] }
        : undefined;
    default:
      return undefined;
  }
}

/** A message to the editor page as a sink call, or `undefined` when it isn't one. */
export function decodeSinkCall(data: unknown): SinkCall | undefined {
  const parts = callParts(data, "novaWamSink");
  if (!parts) return undefined;
  const [method, [a, b, c]] = parts;
  switch (method) {
    case "batch":
      return a instanceof ArrayBuffer ? { novaWamSink: method, args: [a] } : undefined;
    case "output":
      return isNumber(a) && isNumber(b) ? { novaWamSink: method, args: [a, b] } : undefined;
    case "message":
      return isNumber(a) && isNumbers(b) ? { novaWamSink: method, args: [a, b] } : undefined;
    case "data":
      return isRecord(a) ? { novaWamSink: method, args: [a] } : undefined;
    case "bytes":
      return isNumber(a) && isNumber(b) && c instanceof Uint8Array
        ? { novaWamSink: method, args: [a, b, c] }
        : undefined;
    default:
      return undefined;
  }
}

/** Passes a decoded sink call on to `sink`. */
export function deliverSinkCall(sink: WebEngineSink, call: SinkCall): void {
  switch (call.novaWamSink) {
    case "batch":
      return sink.batch(...call.args);
    case "output":
      return sink.output(...call.args);
    case "message":
      return sink.message(...call.args);
    case "data":
      return sink.data?.(...call.args);
    case "bytes":
      return sink.bytes?.(...call.args);
  }
}

/** True when this page is a WAM's GUI: opened with `?wam`, inside a frame. */
export function isWamGui(): boolean {
  return typeof window !== "undefined" && window.parent !== window && new URLSearchParams(location.search).has("wam");
}

/** The embedding page's origin where the browser says it: `ancestorOrigins` (Chromium,
 * WebKit) or the referrer (Firefox, unless a referrer policy hides it). */
function embedderOrigin(): string | undefined {
  const ancestor = location.ancestorOrigins?.[0];
  if (ancestor) return ancestor;
  if (!document.referrer) return undefined;
  try {
    return new URL(document.referrer).origin;
  } catch {
    return undefined;
  }
}

/**
 * The editor page's engine inside a WAM's GUI iframe (`?wam`): engine calls go to the
 * WAM in the parent page, and what the WAM reports comes back. `mountNovaEditor` uses it
 * when the page is opened with `?wam` in a frame.
 *
 * Calls are posted to the embedding page's origin only (`origin`, by default the one the
 * browser reports). Where the browser reports none, the empty `hello` goes to any origin
 * and everything else waits for the parent's first message, whose origin is then used.
 */
export function wamGuiEngine(
  parent: Window = window.parent,
  origin: string | undefined = embedderOrigin(),
): BrowserEngine {
  let target = origin;
  const post = (call: EngineCall) => {
    if (target) parent.postMessage(call, target);
    else if (call.novaWam === "hello") parent.postMessage(call, "*");
  };
  let listener: ((event: MessageEvent<unknown>) => void) | undefined;
  const disconnect = () => {
    if (listener) window.removeEventListener("message", listener);
    listener = undefined;
  };
  return {
    connect(sink) {
      disconnect();
      listener = (event) => {
        if (event.source !== parent) return;
        // An opaque origin ("null": a sandboxed or file page) can't be addressed by name.
        target ??= event.origin && event.origin !== "null" ? event.origin : "*";
        const call = decodeSinkCall(event.data);
        if (call) deliverSinkCall(sink, call);
      };
      window.addEventListener("message", listener);
      post({ novaWam: "hello", args: [] });
    },
    disconnect,
    setParam: (id, plain) => post({ novaWam: "setParam", args: [id, plain] }),
    notes: (notes) => post({ novaWam: "notes", args: [notes] }),
    midi: (data) => post({ novaWam: "midi", args: [data] }),
    data: (data) => post({ novaWam: "data", args: [data] }),
    message: (tag, values) => post({ novaWam: "message", args: [tag, values] }),
    bytes: (tag, id, bytes) => {
      checkPayloadSize(bytes);
      post({ novaWam: "bytes", args: [tag, id, bytes] });
    },
  };
}
