// Signal receiver for nova_signal batches (format v1). The latest frame of each signal
// lives in a stable typed buffer; nothing here touches React state, so scenes can read
// buffers every frame without re-rendering.
import { fnv1a32 } from "./ids";
import { failureReporter } from "./report";

/** How the plugin hands signal batches to the page: frames as JSON number arrays, a binary
 * batch as base64, or a URL to fetch the batch from. */
export type SignalEncoding = "number-array" | "base64" | "fetch";
/** plugin.toml `[[signal]] kind`: a peak or RMS level, a waveform, an FFT spectrum or the
 * notes playing. */
export type SignalKind = "peak" | "rms" | "waveform" | "fft" | "notes";

/** The `kind` byte each signal kind has in a batch's frame header. */
export const SIGNAL_KIND_CODES: Record<SignalKind, number> = {
  peak: 1,
  rms: 2,
  waveform: 3,
  fft: 4,
  notes: 5,
};

/** Values per note in a `notes` frame (Rust's `NOTE_FIELDS`). */
export const NOTE_FIELDS = 4;
/** Notes a `notes` frame has room for, one per MIDI key (Rust's `NOTE_KEYS`). */
export const NOTE_KEYS = 128;

/** How many values one frame of a signal carries (Rust's `SignalKind::values_per_frame`). */
export function signalFrameLength(kind: SignalKind, size: number): number {
  switch (kind) {
    case "peak":
    case "rms":
      return 1;
    case "waveform":
      return size * 2;
    case "fft":
      return size;
    case "notes":
      return NOTE_KEYS * NOTE_FIELDS;
  }
}

/** The latest frame of one signal, updated in place as frames arrive. */
export type SignalBuffer = {
  readonly key: string;
  /** The FNV-1a hash of `key`: the ID its frames carry. */
  readonly id: number;
  /** Latest values. Replaced only when a frame's length changes; read it every frame. */
  data: Float32Array;
  /** 0 until the first frame arrives. */
  sequence: number;
  /** The sample rate of the analysed audio, in Hz (0 until the first frame). */
  sampleRate: number;
  /** Position of the end of the analysed audio, in samples. */
  samplePosition: number;
  /** performance.now() when the latest frame arrived. */
  receivedAt: number;
  /** Frames applied so far, a lifetime total (`reset` keeps it). */
  framesReceived: number;
};

export const BATCH_MAGIC = 0x4253564e; // "NVSB" read as a little-endian u32
export const BATCH_HEADER_BYTES = 8;
export const FRAME_HEADER_BYTES = 32;
export const FORMAT_VERSION = 1;

/** One frame of a signal batch. */
export type DecodedFrame = {
  /** The signal's ID (the FNV-1a hash of its key). */
  id: number;
  /** The signal's kind as its code ({@link SIGNAL_KIND_CODES}). */
  kind: number;
  /** Counts the signal's frames from 1, so a receiver can tell a new one. */
  sequence: number;
  /** The sample rate of the analysed audio, in Hz. */
  sampleRate: number;
  /** Position of the end of the analysed audio, in samples. */
  samplePosition: number;
  data: Float32Array;
};

/** Decodes one batch. Frame data are views into `bytes`, not copies. */
export function decodeBatch(bytes: ArrayBuffer | Uint8Array): DecodedFrame[] {
  const frames: DecodedFrame[] = [];
  forEachFrame(bytes, (id, kind, sequence, sampleRate, samplePosition, data) => {
    frames.push({ id, kind, sequence, sampleRate, samplePosition, data });
  });
  return frames;
}

/** A little-endian u64 as a number (exact below 2^53), from its halves: `getBigUint64`
 * would allocate a BigInt per read. */
function uint64At(view: DataView, offset: number): number {
  return view.getUint32(offset + 4, true) * 2 ** 32 + view.getUint32(offset, true);
}

/**
 * Visits each frame of a batch without building objects (the per-frame path). `data` is
 * a view into `bytes`, valid only during the call.
 */
export function forEachFrame(
  input: ArrayBuffer | Uint8Array,
  visit: (
    id: number,
    kind: number,
    sequence: number,
    sampleRate: number,
    samplePosition: number,
    data: Float32Array,
  ) => void,
): void {
  const bytes = input instanceof Uint8Array ? input : new Uint8Array(input);
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  if (bytes.byteLength < BATCH_HEADER_BYTES || view.getUint32(0, true) !== BATCH_MAGIC) {
    throw new Error("not a nova signal batch");
  }
  const version = view.getUint16(4, true);
  if (version !== FORMAT_VERSION) {
    throw new Error(`unsupported signal batch version ${version}`);
  }
  const count = view.getUint16(6, true);
  let offset = BATCH_HEADER_BYTES;
  for (let index = 0; index < count; index += 1) {
    if (offset + FRAME_HEADER_BYTES > bytes.byteLength) throw new Error("truncated batch");
    const id = view.getUint32(offset, true);
    const kind = view.getUint8(offset + 4);
    const length = view.getUint32(offset + 8, true);
    const sampleRate = view.getFloat32(offset + 12, true);
    const sequence = uint64At(view, offset + 16);
    const samplePosition = uint64At(view, offset + 24);
    offset += FRAME_HEADER_BYTES;
    if (offset + length * 4 > bytes.byteLength) throw new Error("truncated batch");
    // Frame data are 4-byte aligned in the batch; a misaligned view (a copy from an odd
    // offset) falls back to copying.
    const start = bytes.byteOffset + offset;
    const data =
      start % 4 === 0
        ? new Float32Array(bytes.buffer, start, length)
        : new Float32Array(bytes.slice(offset, offset + length * 4).buffer);
    visit(id, kind, sequence, sampleRate, samplePosition, data);
    offset += length * 4;
  }
}

/** A frame for `encodeBatch`: a {@link DecodedFrame} whose values may be any array of numbers. */
export type EncodableFrame = Omit<DecodedFrame, "data"> & { data: ArrayLike<number> };

/** Encodes frames into a batch. Used by the browser mode, replay and tests. */
export function encodeBatch(frames: EncodableFrame[]): ArrayBuffer {
  const size =
    BATCH_HEADER_BYTES + frames.reduce((total, frame) => total + FRAME_HEADER_BYTES + frame.data.length * 4, 0);
  const bytes = new ArrayBuffer(size);
  const view = new DataView(bytes);
  view.setUint32(0, BATCH_MAGIC, true);
  view.setUint16(4, FORMAT_VERSION, true);
  view.setUint16(6, frames.length, true);
  let offset = BATCH_HEADER_BYTES;
  for (const frame of frames) {
    view.setUint32(offset, frame.id, true);
    view.setUint8(offset + 4, frame.kind);
    view.setUint32(offset + 8, frame.data.length, true);
    view.setFloat32(offset + 12, frame.sampleRate, true);
    view.setBigUint64(offset + 16, BigInt(frame.sequence), true);
    view.setBigUint64(offset + 24, BigInt(frame.samplePosition), true);
    offset += FRAME_HEADER_BYTES;
    new Float32Array(bytes, offset, frame.data.length).set(frame.data);
    offset += frame.data.length * 4;
  }
  return bytes;
}

let base64Scratch = new Uint8Array(0);

/** `Uint8Array.prototype.setFromBase64`, where the engine has it (newer than Nova's floor). */
type Base64Target = Uint8Array & { setFromBase64?: (text: string) => { written: number } };

/**
 * Decodes base64 into a reused buffer (the native editor sends signal batches as base64
 * up to 60 times a second): no allocation per batch once the buffer has grown. The result
 * is valid until the next call.
 */
export function decodeBase64Scratch(text: string): Uint8Array {
  const capacity = Math.ceil((text.length * 3) / 4);
  if (base64Scratch.length < capacity) base64Scratch = new Uint8Array(Math.max(capacity, base64Scratch.length * 2));
  const scratch: Base64Target = base64Scratch;
  if (typeof scratch.setFromBase64 === "function") {
    return scratch.subarray(0, scratch.setFromBase64(text).written);
  }
  const raw = atob(text);
  for (let i = 0; i < raw.length; i += 1) scratch[i] = raw.charCodeAt(i);
  return scratch.subarray(0, raw.length);
}

/** Decodes base64 into a new buffer. */
export function base64ToBuffer(text: string): ArrayBuffer {
  const raw = atob(text);
  const bytes = new Uint8Array(raw.length);
  for (let i = 0; i < raw.length; i += 1) bytes[i] = raw.charCodeAt(i);
  return bytes.buffer;
}

/** Encodes a buffer as base64. */
export function bufferToBase64(bytes: ArrayBuffer): string {
  const array = new Uint8Array(bytes);
  let raw = "";
  for (let i = 0; i < array.length; i += 0x8000) {
    raw += String.fromCharCode(...array.subarray(i, i + 0x8000));
  }
  return btoa(raw);
}

/** Whether `values` holds anything other than what `data` holds (as 32-bit floats). */
function differs(data: Float32Array, values: ArrayLike<number>): boolean {
  for (let index = 0; index < data.length; index += 1) {
    if (data[index] !== Math.fround(values[index] ?? 0)) return true;
  }
  return false;
}

type NumberArrayFrame = [number, number, number, number, number, number[]];

/** Holds the latest frame per signal and applies incoming batches. */
export class SignalRegistry {
  private readonly buffers = new Map<number, SignalBuffer>();
  private readonly listeners = new Set<(buffer: SignalBuffer) => void>();
  private readonly changeListeners = new Set<(buffer: SignalBuffer) => void>();
  private readonly reportThrow = failureReporter("a signal frame listener");
  /** Batches dropped as malformed. */
  rejected = 0;

  /** Stable reference to a signal's buffer. Creating it doesn't subscribe. */
  get(key: string): SignalBuffer {
    const id = fnv1a32(key);
    let buffer = this.buffers.get(id);
    if (!buffer) {
      buffer = {
        key,
        id,
        data: new Float32Array(0),
        sequence: 0,
        sampleRate: 0,
        samplePosition: 0,
        receivedAt: 0,
        framesReceived: 0,
      };
      this.buffers.set(id, buffer);
    }
    return buffer;
  }

  /** The keys of every buffer made so far (by `get`). */
  keys(): string[] {
    return [...this.buffers.values()].map((buffer) => buffer.key);
  }

  /** Called for every applied frame. Prefer reading buffers in a render loop. */
  onFrame(listener: (buffer: SignalBuffer) => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  /** Called for every applied frame whose values differ from the frame before it: what a
   * sleeping frame loop wakes for. A silent signal's identical frames don't call it. */
  onChange(listener: (buffer: SignalBuffer) => void): () => void {
    this.changeListeners.add(listener);
    return () => this.changeListeners.delete(listener);
  }

  /** Applies one frame to the signal `id`'s buffer and calls the listeners. Returns false,
   * changing nothing, for a signal without a buffer or a frame no newer than the buffer's. */
  apply(id: number, sequence: number, samplePosition: number, sampleRate: number, values: ArrayLike<number>): boolean {
    const buffer = this.buffers.get(id);
    if (!buffer || sequence <= buffer.sequence) return false;
    const changed = buffer.data.length !== values.length || differs(buffer.data, values);
    if (buffer.data.length !== values.length) buffer.data = new Float32Array(values.length);
    buffer.data.set(values);
    buffer.sequence = sequence;
    buffer.samplePosition = samplePosition;
    buffer.sampleRate = sampleRate;
    buffer.receivedAt = typeof performance === "undefined" ? Date.now() : performance.now();
    buffer.framesReceived += 1;
    // A listener that throws is its own failure: the frame is applied, and the rest of its
    // batch still is.
    for (const listener of this.listeners) {
      try {
        listener(buffer);
      } catch (error) {
        this.reportThrow(listener, error);
      }
    }
    if (changed) {
      for (const listener of this.changeListeners) {
        try {
          listener(buffer);
        } catch (error) {
          this.reportThrow(listener, error);
        }
      }
    }
    return true;
  }

  /** Applies every frame of a batch. Throws on a malformed one (see `receiveBatch`). */
  applyBatch(bytes: ArrayBuffer | Uint8Array): void {
    forEachFrame(bytes, (id, _kind, sequence, sampleRate, samplePosition, data) => {
      this.apply(id, sequence, samplePosition, sampleRate, data);
    });
  }

  /** Applies a batch from outside the page (a recording, an engine, another frame): a
   * malformed one is counted in `rejected`, not thrown. */
  receiveBatch(bytes: ArrayBuffer | Uint8Array): void {
    try {
      this.applyBatch(bytes);
    } catch {
      this.rejected += 1;
    }
  }

  /** Entry point for `window.__novaSignals(encoding, payload)`. */
  receive(encoding: SignalEncoding, payload: unknown): void {
    try {
      if (encoding === "base64") {
        this.applyBatch(decodeBase64Scratch(payload as string));
      } else if (encoding === "number-array") {
        for (const [id, , sequence, position, rate, values] of payload as NumberArrayFrame[]) {
          this.apply(id, sequence, position, rate, values);
        }
      } else if (encoding === "fetch") {
        void fetch(payload as string)
          .then((response) => response.arrayBuffer())
          .then(
            (bytes) => this.receiveBatch(bytes),
            () => {
              this.rejected += 1;
            },
          );
      }
    } catch {
      this.rejected += 1;
    }
  }

  /** Empties every buffer's data, as before its first frame, after the stream paused: what
   * a buffer held is from before the pause, and a meter would show that level until the
   * next frame. Sequences are kept, so a frame from before the pause is still dropped. */
  forget(): void {
    for (const buffer of this.buffers.values()) {
      if (buffer.data.length > 0) buffer.data = new Float32Array(0);
    }
  }

  /** Clears sequences so a new session (or a replay restart) is accepted. The frame
   * counters keep counting: they are lifetime totals. */
  reset(): void {
    for (const buffer of this.buffers.values()) {
      buffer.sequence = 0;
    }
  }
}
