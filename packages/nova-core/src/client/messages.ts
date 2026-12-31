// Everything the editor and the DSP send each other that isn't a parameter: notes, MIDI and
// SysEx, numeric messages, and binary messages with their request/answer pairs.
import type { FrontendRuntime } from "@freqlab/nova-frontend-runtime";

import { fnv1a32 } from "../ids";
import { checkPayloadSize } from "../payload";
import { base64ToBuffer, bufferToBase64 } from "../signals";
import type { PushMessage } from "../types";
import type { PluginCalls } from "./calls";
import type { BytesPayload, NovaClient } from "./types";

const DEFAULT_REQUEST_TIMEOUT_MS = 2000;

type MidiMessage = [number, number, number];
type Note = { on: boolean; key: number; velocity?: number; channel?: number };
type PendingRequest = {
  resolve: (bytes: Uint8Array) => void;
  reject: (error: Error) => void;
  timer: ReturnType<typeof setTimeout>;
};

/** The pushes this module handles. */
export type MessagePush = Extract<PushMessage, { type: "messages" | "midi" | "sysex" | "bytes" | "events" }>;

export type Messaging = {
  readonly api: Pick<
    NovaClient,
    | "playNote"
    | "releaseNote"
    | "sendMidi"
    | "onMidi"
    | "sendSysex"
    | "onSysex"
    | "sendMessage"
    | "onMessage"
    | "sendBytes"
    | "request"
    | "onBytes"
    | "callMain"
    | "onEvent"
  >;
  receive(push: MessagePush): void;
  /** Rejects the requests still waiting for an answer. */
  dispose(): void;
};

function payloadBytes(bytes: BytesPayload): Uint8Array {
  if (bytes instanceof Uint8Array) return bytes;
  if (bytes instanceof ArrayBuffer) return new Uint8Array(bytes);
  return Uint8Array.from(bytes);
}

/** A pushed payload as fresh bytes the listener can keep. */
function receivedBytes(bytes: string | Uint8Array | number[]): Uint8Array {
  if (typeof bytes === "string") return new Uint8Array(base64ToBuffer(bytes));
  return Uint8Array.from(bytes);
}

/** Adds `listener` to the set for `tag`; returns its removal. */
function addTagged<L>(listeners: Map<number, Set<L>>, tag: number, listener: L): () => void {
  let forTag = listeners.get(tag);
  if (!forTag) listeners.set(tag, (forTag = new Set()));
  forTag.add(listener);
  return () => {
    forTag.delete(listener);
  };
}

export function createMessaging(runtime: FrontendRuntime, calls: PluginCalls): Messaging {
  const messageListeners = new Map<number, Set<(values: number[]) => void>>();
  const bytesListeners = new Map<number, Set<(bytes: Uint8Array) => void>>();
  const midiListeners = new Set<(message: MidiMessage) => void>();
  const sysexListeners = new Set<(bytes: number[]) => void>();
  const eventListeners = new Map<string, Set<(value: unknown) => void>>();
  // Requests waiting for the DSP's answer, by id (never 0: that marks unsolicited messages).
  const pendingRequests = new Map<number, PendingRequest>();
  let nextRequestId = 0;

  const sendNotes = (notes: Note[]) => void calls.notify("nova.notes.send", { notes });
  const invokeBytes = async (tag: number, id: number, bytes: Uint8Array) => {
    checkPayloadSize(bytes);
    // A copy with its own buffer: the bytes may be a view into a larger one.
    return runtime.invoke("nova.message.sendBytes", { tag, id, bytes: bufferToBase64(new Uint8Array(bytes).buffer) });
  };

  // The host's MIDI and SysEx are only queued for the editor while someone listens.
  const listening = () => midiListeners.size + sysexListeners.size > 0;
  const listen = <L>(listeners: Set<L>, listener: L) => {
    if (!listening()) void calls.notify("nova.midi.listen", { on: true });
    listeners.add(listener);
    return () => {
      if (listeners.delete(listener) && !listening()) void calls.notify("nova.midi.listen", { on: false });
    };
  };

  const answer = (id: number, payload: string | Uint8Array | number[]) => {
    const pending = pendingRequests.get(id);
    // An answer nobody waits for any more (it timed out) is dropped.
    if (!pending) return;
    pendingRequests.delete(id);
    clearTimeout(pending.timer);
    pending.resolve(receivedBytes(payload));
  };

  const api: Messaging["api"] = {
    playNote(key, velocity = 0.8, channel = 0) {
      sendNotes([{ on: true, key, velocity, channel }]);
    },
    releaseNote(key, channel = 0) {
      sendNotes([{ on: false, key, channel }]);
    },
    sendMidi(messages) {
      void calls.notify("nova.midi.send", { messages: messages.map((m) => [m[0], m[1], m[2]]) });
    },
    onMidi: (listener) => listen(midiListeners, listener),
    async sendSysex(bytes) {
      try {
        await runtime.invoke("nova.midi.sysex", { bytes: Array.from(bytes) });
        return true;
      } catch {
        return false;
      }
    },
    onSysex: (listener) => listen(sysexListeners, listener),
    sendMessage(name, values = []) {
      void calls.notify("nova.message.send", { tag: fnv1a32(name), values: values.slice(0, 8) });
    },
    onMessage: (name, listener) => addTagged(messageListeners, fnv1a32(name), listener),
    async sendBytes(name, bytes) {
      try {
        await invokeBytes(fnv1a32(name), 0, payloadBytes(bytes));
        return true;
      } catch {
        return false;
      }
    },
    request(name, bytes = [], options = {}) {
      nextRequestId = (nextRequestId % 0xffff_fffe) + 1;
      const id = nextRequestId;
      const timeoutMs = options.timeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS;
      return new Promise<Uint8Array>((resolve, reject) => {
        const timer = setTimeout(() => {
          pendingRequests.delete(id);
          reject(new Error(`no answer to ${name} within ${timeoutMs} ms`));
        }, timeoutMs);
        pendingRequests.set(id, { resolve, reject, timer });
        invokeBytes(fnv1a32(name), id, payloadBytes(bytes)).catch((error: unknown) => {
          clearTimeout(timer);
          pendingRequests.delete(id);
          reject(error instanceof Error ? error : new Error(String(error)));
        });
      });
    },
    onBytes: (name, listener) => addTagged(bytesListeners, fnv1a32(name), listener),
    async callMain<T>(name: string, args?: unknown) {
      const answer = await runtime.invoke<{ result: T }>("nova.main.call", { name, args: args ?? null });
      return answer.result;
    },
    onEvent<T>(name: string, listener: (value: T) => void) {
      let forName = eventListeners.get(name);
      if (!forName) eventListeners.set(name, (forName = new Set()));
      const untyped = listener as (value: unknown) => void;
      forName.add(untyped);
      return () => {
        forName.delete(untyped);
      };
    },
  };

  return {
    api,
    receive(push) {
      switch (push.type) {
        case "messages":
          for (const [tag, values] of push.messages) {
            for (const listener of [...(messageListeners.get(tag) ?? [])]) listener([...values]);
          }
          break;
        case "midi":
          for (const data of push.messages) {
            for (const listener of [...midiListeners]) listener([...data]);
          }
          break;
        case "sysex":
          for (const bytes of push.messages) {
            for (const listener of [...sysexListeners]) listener([...bytes]);
          }
          break;
        case "bytes":
          for (const [tag, id, payload] of push.messages) {
            if (id !== 0) {
              answer(id, payload);
              continue;
            }
            for (const listener of [...(bytesListeners.get(tag) ?? [])]) listener(receivedBytes(payload));
          }
          break;
        case "events":
          for (const [name, value] of push.events) {
            for (const listener of [...(eventListeners.get(name) ?? [])]) listener(value);
          }
          break;
      }
    },
    dispose() {
      for (const pending of pendingRequests.values()) {
        clearTimeout(pending.timer);
        pending.reject(new Error("the editor was closed"));
      }
      pendingRequests.clear();
    },
  };
}
