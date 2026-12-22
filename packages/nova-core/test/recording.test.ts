import { describe, expect, it } from "vitest";

import { parseRecording, playRecording } from "../src/recording";
import { bufferToBase64, decodeBatch, encodeBatch } from "../src/signals";

const batch = (sequence: number) =>
  bufferToBase64(encodeBatch([{ id: 1, kind: 1, sequence, sampleRate: 48000, samplePosition: 0, data: [sequence] }]));

describe("recordings", () => {
  it("rejects files that aren't recordings", () => {
    expect(() => parseRecording({ format: "x" })).toThrow();
  });

  it("plays frames and params in time order, then loops", () => {
    const recording = parseRecording({
      format: "nova-recording",
      version: 1,
      plugin: "p",
      sampleRate: 48000,
      signals: [],
      frames: [
        { t: 0, b: batch(1) },
        { t: 20, b: batch(2) },
      ],
      params: [{ t: 10, key: "gain", value: -3 }],
      durationMs: 30,
    });
    let clock = 0;
    let tick: () => void = () => undefined;
    const seen: number[] = [];
    const params: number[] = [];
    let loops = 0;
    playRecording(
      recording,
      {
        onBatch: (bytes) => seen.push(decodeBatch(bytes)[0]!.sequence),
        onParam: (_, v) => params.push(v),
        onLoop: () => (loops += 1),
      },
      { now: () => clock, schedule: (fn) => ((tick = fn), () => undefined) },
    );
    tick();
    expect(seen).toEqual([1]);
    clock = 15;
    tick();
    expect(params).toEqual([-3]);
    clock = 25;
    tick();
    expect(seen).toEqual([1, 2]);
    clock = 31;
    tick();
    expect(loops).toBe(1);
  });

  it("delivers a frame once even when its callback throws, and plays on", () => {
    const recording = parseRecording({
      format: "nova-recording",
      version: 1,
      frames: [
        { t: 0, b: batch(1) },
        { t: 0, b: batch(2) },
        { t: 0, b: batch(3) },
      ],
      durationMs: 10,
    });
    let tick: () => void = () => undefined;
    const seen: number[] = [];
    playRecording(
      recording,
      {
        onBatch: (bytes) => {
          const { sequence } = decodeBatch(bytes)[0]!;
          seen.push(sequence);
          if (sequence === 2) throw new Error("bad frame");
        },
      },
      { now: () => 0, schedule: (fn) => ((tick = fn), () => undefined) },
    );
    expect(tick).toThrow("bad frame");
    expect(seen).toEqual([1, 2]);
    tick();
    tick();
    expect(seen).toEqual([1, 2, 3]);
  });
});
