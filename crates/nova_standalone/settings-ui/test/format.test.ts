import { describe, expect, it } from "vitest";

import { isDenominator, latencyText, parseNumerator, parseTempo, rateText, reportedLatencyText } from "../src/format";

describe("format", () => {
  it("shows a buffer's latency in milliseconds", () => {
    expect(latencyText(256, 48000)).toBe("5.3 ms");
    expect(latencyText(64, 44100)).toBe("1.5 ms");
    expect(latencyText(1024, 48000)).toBe("21 ms");
    expect(latencyText(256, 0)).toBe("");
  });

  it("shows a reported latency in frames and milliseconds, or unknown for 0", () => {
    expect(reportedLatencyText(480, 48000)).toBe("480 frames (10 ms)");
    expect(reportedLatencyText(0, 48000)).toBe("unknown");
  });

  it("groups the digits of a sample rate", () => {
    expect(rateText(44100)).toBe("44,100 Hz");
  });

  it("accepts tempos from 1 to 999 BPM, fractions included", () => {
    expect(parseTempo("120")).toEqual({ ok: true, value: 120 });
    expect(parseTempo(" 98.5 ")).toEqual({ ok: true, value: 98.5 });
    expect(parseTempo("1")).toEqual({ ok: true, value: 1 });
    expect(parseTempo("999")).toEqual({ ok: true, value: 999 });
    for (const text of ["0", "1000", "-5", "", "fast", "Infinity"]) expect(parseTempo(text).ok).toBe(false);
  });

  it("accepts whole beats per bar from 1 to 64", () => {
    expect(parseNumerator("7")).toEqual({ ok: true, value: 7 });
    expect(parseNumerator("64")).toEqual({ ok: true, value: 64 });
    for (const text of ["0", "65", "3.5", "", "four"]) expect(parseNumerator(text).ok).toBe(false);
  });

  it("accepts powers of two up to 64 as note values", () => {
    for (const value of [1, 2, 4, 8, 16, 32, 64]) expect(isDenominator(value)).toBe(true);
    for (const value of [0, 3, 6, 128]) expect(isDenominator(value)).toBe(false);
  });
});
