import { afterEach, describe, expect, it, vi } from "vitest";

import { fnv1a32 } from "../src/ids";
import {
  SignalRegistry,
  bufferToBase64,
  decodeBase64Scratch,
  decodeBatch,
  encodeBatch,
  signalFrameLength,
  type EncodableFrame,
} from "../src/signals";

function frame(key: string, sequence: number, data: number[]): EncodableFrame {
  return { id: fnv1a32(key), kind: 4, sequence, sampleRate: 48000, samplePosition: 1234567890123, data };
}

describe("signal batches", () => {
  it("round-trips and keeps frame data aligned", () => {
    const bytes = encodeBatch([frame("a", 1, [0.5, 1, 2]), frame("b", 2, [])]);
    const frames = decodeBatch(bytes);
    expect(frames).toHaveLength(2);
    expect(Array.from(frames[0]!.data)).toEqual([0.5, 1, 2]);
    expect(frames[0]!.samplePosition).toBe(1234567890123);
    expect(frames[1]!.sequence).toBe(2);
    expect(frames[0]!.data.byteOffset % 4).toBe(0);
  });

  it("reads 64-bit sequence numbers and sample positions exactly, up to 2^53 - 1", () => {
    const [decoded] = decodeBatch(
      encodeBatch([{ ...frame("a", 2 ** 32 + 5, []), samplePosition: Number.MAX_SAFE_INTEGER }]),
    );
    expect(decoded!.sequence).toBe(4294967301);
    expect(decoded!.samplePosition).toBe(9007199254740991);
  });

  it("rejects bad batches without throwing out of receive()", () => {
    const registry = new SignalRegistry();
    registry.receive("base64", "AAAA");
    expect(registry.rejected).toBe(1);
    expect(() => decodeBatch(new ArrayBuffer(4))).toThrow();
  });

  it("keeps a stable buffer, drops stale frames and ignores unknown signals", () => {
    const registry = new SignalRegistry();
    const spectrum = registry.get("output.spectrum");
    registry.receive("base64", bufferToBase64(encodeBatch([frame("output.spectrum", 5, [1, 2])])));
    expect(Array.from(spectrum.data)).toEqual([1, 2]);
    registry.receive("base64", bufferToBase64(encodeBatch([frame("output.spectrum", 4, [9, 9])])));
    expect(Array.from(spectrum.data)).toEqual([1, 2]);
    expect(spectrum.framesReceived).toBe(1);
    registry.receive("number-array", [[fnv1a32("output.spectrum"), 4, 6, 0, 48000, [3, 4]]]);
    expect(registry.get("output.spectrum")).toBe(spectrum);
    expect(Array.from(spectrum.data)).toEqual([3, 4]);
    registry.receive("number-array", [[fnv1a32("nobody"), 4, 1, 0, 48000, [1]]]);
    expect(registry.keys()).toEqual(["output.spectrum"]);
  });
});

describe("allocation-light decoding", () => {
  const frames: [EncodableFrame, EncodableFrame] = [
    { id: 7, kind: 1, sequence: 3, sampleRate: 48_000, samplePosition: 960, data: [0.25, -0.5] },
    { id: 9, kind: 3, sequence: 4, sampleRate: 48_000, samplePosition: 960, data: [1, 2, 3, 4] },
  ];

  it("decodes base64 through the reused buffer, batch after batch", () => {
    const registry = new SignalRegistry();
    const seven = registry.get("seven");
    // Registered by key; the batch carries the key's ID.
    const id = fnv1a32("seven");
    for (let sequence = 1; sequence <= 3; sequence += 1) {
      const batch = encodeBatch([{ ...frames[0], id, sequence, data: [sequence, sequence * 2] }]);
      registry.receive("base64", bufferToBase64(batch));
      expect(Array.from(seven.data)).toEqual([sequence, sequence * 2]);
    }
    // A short batch after a long one only reads its own bytes.
    expect(decodeBase64Scratch(bufferToBase64(encodeBatch([frames[0]]))).byteLength).toBe(
      encodeBatch([frames[0]]).byteLength,
    );
  });

  it("reads frames from a view at any offset", () => {
    const batch = new Uint8Array(encodeBatch(frames));
    const padded = new Uint8Array(batch.length + 3);
    padded.set(batch, 3);
    const decoded = decodeBatch(padded.subarray(3));
    expect(decoded.map((frame) => Array.from(frame.data))).toEqual([
      [0.25, -0.5],
      [1, 2, 3, 4],
    ]);
  });
});

describe("signalFrameLength", () => {
  it("matches Rust's values_per_frame for every kind", () => {
    expect(signalFrameLength("peak", 64)).toBe(1);
    expect(signalFrameLength("rms", 64)).toBe(1);
    expect(signalFrameLength("waveform", 64)).toBe(128);
    expect(signalFrameLength("fft", 64)).toBe(64);
    expect(signalFrameLength("notes", 0)).toBe(128 * 4);
  });
});

describe("batches from outside the page", () => {
  it("counts a malformed batch instead of throwing, and takes the next one", () => {
    const registry = new SignalRegistry();
    const spectrum = registry.get("output.spectrum");
    const good = encodeBatch([frame("output.spectrum", 1, [1, 2])]);
    registry.receiveBatch(good.slice(0, good.byteLength - 4));
    registry.receiveBatch(new ArrayBuffer(3));
    expect(registry.rejected).toBe(2);
    registry.receiveBatch(good);
    expect(registry.rejected).toBe(2);
    expect(Array.from(spectrum.data)).toEqual([1, 2]);
  });
});

describe("frame listeners", () => {
  afterEach(() => vi.restoreAllMocks());

  it("a listener that throws is reported once, and neither the batch nor the other listeners suffer", () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    const registry = new SignalRegistry();
    registry.get("a");
    registry.get("b");
    const heard: string[] = [];
    registry.onFrame(() => {
      throw new Error("scene bug");
    });
    registry.onFrame((buffer) => heard.push(buffer.key));
    registry.receive("base64", bufferToBase64(encodeBatch([frame("a", 1, [1]), frame("b", 1, [2])])));
    registry.receive("base64", bufferToBase64(encodeBatch([frame("a", 2, [3])])));
    expect(heard).toEqual(["a", "b", "a"]);
    expect(Array.from(registry.get("b").data)).toEqual([2]);
    expect(registry.rejected).toBe(0);
    expect(warn.mock.calls).toEqual([["[nova] a signal frame listener failed: scene bug"]]);
  });

  it("hears a change only when a frame's values differ from the frame before", () => {
    const registry = new SignalRegistry();
    const peak = registry.get("peak");
    const changes: number[] = [];
    registry.onChange((buffer) => changes.push(buffer.sequence));
    registry.apply(peak.id, 1, 0, 48000, [0]);
    // A silent signal: frame after frame of the same values.
    registry.apply(peak.id, 2, 0, 48000, [0]);
    registry.apply(peak.id, 3, 0, 48000, [0]);
    registry.apply(peak.id, 4, 0, 48000, [0.5]);
    registry.apply(peak.id, 5, 0, 48000, [0.5]);
    registry.apply(peak.id, 6, 0, 48000, [0.5, 0.5]);
    expect(changes).toEqual([1, 4, 6]);
    expect(peak.framesReceived).toBe(6);
  });
});
