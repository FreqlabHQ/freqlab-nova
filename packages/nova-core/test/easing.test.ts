import { describe, expect, it } from "vitest";

import { easing, lerp, powCurve, type EasingName } from "../src/easing";

const names = Object.keys(easing) as EasingName[];
const steps = Array.from({ length: 101 }, (_, index) => index / 100);

describe("easing", () => {
  it("has thirty-one curves, each from 0 to 1", () => {
    expect(names).toHaveLength(31);
    for (const name of names) {
      expect(easing[name](0), `${name}(0)`).toBeCloseTo(0, 9);
      expect(easing[name](1), `${name}(1)`).toBeCloseTo(1, 9);
      for (const t of steps) expect(Number.isFinite(easing[name](t)), `${name}(${t})`).toBe(true);
    }
  });

  it("starts slow for In, ends slow for Out, and InOut is symmetric about the middle", () => {
    for (const family of ["quadratic", "cubic", "quartic", "quintic", "sine", "circular", "exponential"] as const) {
      const [easeIn, easeOut, easeInOut] = [easing[`${family}In`], easing[`${family}Out`], easing[`${family}InOut`]];
      expect(easeIn(0.25), `${family}In`).toBeLessThan(0.25);
      expect(easeOut(0.25), `${family}Out`).toBeGreaterThan(0.25);
      expect(easeInOut(0.5), `${family}InOut`).toBeCloseTo(0.5, 9);
      for (const t of steps) {
        // Out is In run backwards; InOut mirrors about its middle; all three only rise.
        expect(easeOut(t)).toBeCloseTo(1 - easeIn(1 - t), 9);
        expect(easeInOut(t) + easeInOut(1 - t)).toBeCloseTo(1, 9);
        if (t > 0) {
          for (const ease of [easeIn, easeOut, easeInOut])
            expect(ease(t)).toBeGreaterThanOrEqual(ease(t - 0.01) - 1e-12);
        }
      }
    }
  });

  it("matches the textbook values", () => {
    expect(easing.linear(0.3)).toBe(0.3);
    expect(easing.quadraticIn(0.5)).toBeCloseTo(0.25, 12);
    expect(easing.cubicOut(0.5)).toBeCloseTo(0.875, 12);
    expect(easing.quinticInOut(0.25)).toBeCloseTo(16 * 0.25 ** 5, 12);
    expect(easing.sineIn(0.5)).toBeCloseTo(1 - Math.SQRT1_2, 12);
    expect(easing.circularIn(0.6)).toBeCloseTo(0.2, 12);
    expect(easing.exponentialIn(0.5)).toBeCloseTo(2 ** -5, 12);
    expect(easing.bounceOut(0.5)).toBeCloseTo(0.765625, 12);
  });

  it("back, elastic and bounce leave the straight path the way their names say", () => {
    const lowest = (name: EasingName) => Math.min(...steps.map(easing[name]));
    const highest = (name: EasingName) => Math.max(...steps.map(easing[name]));
    // Back pulls below 0 by about 10% going in and overshoots 1 by as much coming out.
    expect(lowest("backIn")).toBeCloseTo(-0.1, 2);
    expect(highest("backOut")).toBeCloseTo(1.1, 2);
    expect(lowest("backInOut")).toBeLessThan(0);
    expect(highest("backInOut")).toBeGreaterThan(1);
    // Elastic rings on both sides of its resting value.
    expect(lowest("elasticIn")).toBeLessThan(-0.3);
    expect(highest("elasticIn")).toBe(1);
    expect(highest("elasticOut")).toBeGreaterThan(1.3);
    // Bounce stays inside 0..1 and touches the floor between bounces.
    expect(lowest("bounceOut")).toBe(0);
    expect(highest("bounceOut")).toBeLessThanOrEqual(1);
    expect(easing.bounceOut(1 / 2.75)).toBeCloseTo(1, 9);
    expect(easing.bounceOut(0.5)).toBeLessThan(0.8);
  });

  it("powCurve clamps progress and lerp mixes", () => {
    expect(powCurve(0.5, 2)).toBe(0.25);
    expect(powCurve(0.25, 0.5)).toBe(0.5);
    expect(powCurve(-1, 2)).toBe(0);
    expect(powCurve(3, 2)).toBe(1);
    expect(lerp(10, 20, 0.25)).toBe(12.5);
    expect(lerp(-1, 1, easing.cubicInOut(0.5))).toBeCloseTo(0, 12);
  });
});
