// Text and input checks for the settings page.

/** `frames` at `sampleRate` in milliseconds, e.g. "5.3 ms". */
export function latencyText(frames: number, sampleRate: number): string {
  if (!(sampleRate > 0)) return "";
  const ms = (frames / sampleRate) * 1000;
  return `${ms < 10 ? ms.toFixed(1) : Math.round(ms)} ms`;
}

/** A device-reported latency: frames and milliseconds, or "unknown" for 0. */
export function reportedLatencyText(frames: number, sampleRate: number): string {
  return frames > 0 ? `${frames} frames (${latencyText(frames, sampleRate)})` : "unknown";
}

export function rateText(rate: number): string {
  return `${rate.toLocaleString("en-US")} Hz`;
}

export const TEMPO_RANGE = { min: 1, max: 999 } as const;
export const NUMERATOR_RANGE = { min: 1, max: 64 } as const;
export const DENOMINATORS = [1, 2, 4, 8, 16, 32, 64] as const;

export type Parsed = { ok: true; value: number } | { ok: false; error: string };

/** A tempo typed into the field: beats per minute from 1 to 999, fractions allowed. */
export function parseTempo(text: string): Parsed {
  const value = Number(text.trim());
  if (text.trim() === "" || !Number.isFinite(value)) return { ok: false, error: "Enter a tempo in BPM." };
  if (value < TEMPO_RANGE.min || value > TEMPO_RANGE.max) {
    return { ok: false, error: `Tempo must be from ${TEMPO_RANGE.min} to ${TEMPO_RANGE.max} BPM.` };
  }
  return { ok: true, value };
}

/** A time signature's beats per bar: a whole number from 1 to 64. */
export function parseNumerator(text: string): Parsed {
  const value = Number(text.trim());
  if (text.trim() === "" || !Number.isInteger(value) || value < NUMERATOR_RANGE.min || value > NUMERATOR_RANGE.max) {
    return {
      ok: false,
      error: `Beats per bar must be a whole number from ${NUMERATOR_RANGE.min} to ${NUMERATOR_RANGE.max}.`,
    };
  }
  return { ok: true, value };
}

/** A time signature's note value: a power of two up to 64. */
export function isDenominator(value: number): boolean {
  return (DENOMINATORS as readonly number[]).includes(value);
}
