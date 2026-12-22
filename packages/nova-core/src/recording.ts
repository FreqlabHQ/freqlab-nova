// Signal recordings: captured from a running plugin (`nova record`) or rendered offline
// (`nova render`), played back in the browser mode (`nova replay`, `nova dev`).
import { base64ToBuffer } from "./signals";

/** A signal recording (the file `nova record` and `nova render` write). */
export type Recording = {
  format: "nova-recording";
  version: 1;
  /** The recorded plugin's ID; empty when the file has none. */
  plugin: string;
  /** The sample rate of the recorded audio, in Hz (48000 when the file has none). */
  sampleRate: number;
  /** Signal declarations at recording time. */
  signals: { key: string; id: number; kind: string; size: number }[];
  /** Batches in time order. `t` is milliseconds from the start; `b` is a base64 batch. */
  frames: { t: number; b: string }[];
  /** Parameter changes during the recording. */
  params: { t: number; key: string; value: number }[];
  /** The length in milliseconds; the last batch's time when the file has none. */
  durationMs: number;
};

/** Checks parsed JSON is a recording (format and version) and fills in the fields it may
 * leave out. Throws for anything else. */
export function parseRecording(json: unknown): Recording {
  const value = json as Partial<Recording>;
  if (value?.format !== "nova-recording" || value.version !== 1 || !Array.isArray(value.frames)) {
    throw new Error("not a nova recording (format nova-recording, version 1)");
  }
  return {
    format: "nova-recording",
    version: 1,
    plugin: String(value.plugin ?? ""),
    sampleRate: Number(value.sampleRate ?? 48000),
    signals: value.signals ?? [],
    frames: value.frames,
    params: value.params ?? [],
    durationMs: value.durationMs ?? value.frames[value.frames.length - 1]?.t ?? 0,
  };
}

/** What `playRecording` calls as it plays. */
export type PlayerCallbacks = {
  /** Each signal batch, when its time comes. */
  onBatch: (bytes: ArrayBuffer) => void;
  /** Each recorded parameter change, when its time comes. */
  onParam?: (key: string, value: number) => void;
  /** When the recording starts again from the beginning. */
  onLoop?: () => void;
};

/** Plays a recording against the wall clock, looping. Call `stop()` to end. */
export function playRecording(
  recording: Recording,
  callbacks: PlayerCallbacks,
  options: { loop?: boolean; now?: () => number; schedule?: (fn: () => void) => () => void } = {},
): { stop: () => void } {
  const now = options.now ?? (() => performance.now());
  const schedule =
    options.schedule ??
    ((fn: () => void) => {
      const timer = setInterval(fn, 8);
      return () => clearInterval(timer);
    });
  const loop = options.loop ?? true;
  const decoded = recording.frames.map((frame) => ({ t: frame.t, bytes: base64ToBuffer(frame.b) }));
  const { params } = recording;
  let start = now();
  let frameIndex = 0;
  let paramIndex = 0;
  const cancel = schedule(() => {
    const elapsed = now() - start;
    // Each index moves on before its callback runs: one that throws is not delivered again.
    for (let frame = decoded[frameIndex]; frame && frame.t <= elapsed; frame = decoded[frameIndex]) {
      frameIndex += 1;
      callbacks.onBatch(frame.bytes);
    }
    for (let change = params[paramIndex]; change && change.t <= elapsed; change = params[paramIndex]) {
      paramIndex += 1;
      callbacks.onParam?.(change.key, change.value);
    }
    if (frameIndex >= decoded.length && elapsed >= recording.durationMs) {
      if (!loop) {
        cancel();
        return;
      }
      start = now();
      frameIndex = 0;
      paramIndex = 0;
      callbacks.onLoop?.();
    }
  });
  return { stop: cancel };
}
